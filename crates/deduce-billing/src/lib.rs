//! The bill for one deduce request, computed the same way on both sides.
//!
//! The mint bills by its published [`CacheRules`], not by what its upstream
//! actually had cached, and absorbs early evictions. The wallet runs the
//! same code over its own history with that mint, so it can predict a
//! request's cost before sending it and check the change it gets back.
//!
//! The steps, for a model with a public tokenizer:
//!
//! 1. Render the messages with the chat template the mint publishes and
//!    tokenize them ([`prompt::PromptCounter`]).
//! 2. Cut the tokens into blocks and hash each growing prefix
//!    ([`prefix::block_hashes`]).
//! 3. Look the hashes up in a log of prefixes sent to this mint and model
//!    within the TTL ([`prefix::PrefixLog`]): the longest live one is cached.
//! 4. Bill uncached tokens at one input unit each and cached tokens at the
//!    cached rate ([`deduce_protocol::accounting::input_units`]); output at
//!    one output unit per generated token.
//! 5. After a request is served, log the prompt's prefixes and those of the
//!    prompt plus its reply, rendered as a finished conversation, so the
//!    next turn's resent history counts as cached. Generated tokens are
//!    always billed at the full output rate.
//!
//! The mint's log covers every user, the wallet's only its own requests, so
//! the wallet's cached count is a lower bound: the mint may bill more tokens
//! as cached (someone else sent the same prefix), never fewer. A bill with
//! fewer cached tokens than the wallet's bound, or arithmetic that does not
//! follow the rule, is an overcharge, and [`check`] reports it.

pub mod compaction;
pub mod prefix;
pub mod prompt;

use std::sync::Arc;

use deduce_protocol::accounting::input_units;
use deduce_protocol::{Bill, CacheRules, ChatMessage, CountedBy, ModelOffer, Role, msat_for_units};

pub use prefix::{BlockHash, PrefixLog, block_hashes};
pub use prompt::{PromptCounter, PromptError};

/// How far the wallet's clock may be from the mint's when it predicts
/// cache hits near the end of the TTL.
pub const CLOCK_SLACK_SECS: u64 = 10;

/// Counts and bills prompts for one model at one mint.
#[derive(Clone)]
pub struct Biller {
    counter: Arc<PromptCounter>,
    rules: Option<CacheRules>,
}

/// A prompt counted and hashed, ready to be billed.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub prompt_tokens: u64,
    hashes: Vec<BlockHash>,
}

impl Biller {
    pub fn new(counter: Arc<PromptCounter>, rules: Option<CacheRules>) -> Self {
        Self { counter, rules }
    }

    pub fn rules(&self) -> Option<&CacheRules> {
        self.rules.as_ref()
    }

    pub fn counter(&self) -> &PromptCounter {
        &self.counter
    }

    /// Count `messages` and hash their prefixes.
    pub fn prepare(&self, messages: &[ChatMessage]) -> Result<Prepared, PromptError> {
        let tokens = self.counter.tokens(messages, true)?;
        let hashes = match &self.rules {
            Some(r) => block_hashes(&tokens, r.block_tokens),
            None => Vec::new(),
        };
        Ok(Prepared { prompt_tokens: tokens.len() as u64, hashes })
    }

    /// Cached tokens for a prepared prompt; see [`PrefixLog::cached_tokens`].
    pub fn cached(&self, log: &PrefixLog, p: &Prepared, now: u64, slack_secs: u64) -> u64 {
        match &self.rules {
            Some(r) => log.cached_tokens(&p.hashes, r, now, slack_secs).min(p.prompt_tokens),
            None => 0,
        }
    }

    /// The bill for a prompt with `cached` cached tokens and `output_units`
    /// generated tokens.
    pub fn bill(&self, p: &Prepared, cached: u64, output_units: u64) -> Bill {
        Bill {
            prompt_tokens: p.prompt_tokens,
            cached_tokens: cached,
            input_units: input_units(p.prompt_tokens, cached, self.rules.as_ref()),
            output_units,
            counted_by: CountedBy::Tokenizer,
        }
    }

    /// Prefix hashes to log once a request is served: the prompt's, and
    /// those of the prompt plus `reply` as a finished conversation. If the
    /// template cannot render the finished conversation, only the prompt's.
    pub fn served(&self, messages: &[ChatMessage], p: &Prepared, reply: &str) -> Vec<BlockHash> {
        let Some(r) = &self.rules else {
            return Vec::new();
        };
        let mut out = p.hashes.clone();
        let mut convo = messages.to_vec();
        convo.push(ChatMessage { role: Role::Assistant, content: reply.to_string() });
        if let Ok(tokens) = self.counter.tokens(&convo, false) {
            out.extend(block_hashes(&tokens, r.block_tokens));
        }
        out
    }
}

/// What the request cost at the offer's prices, in msat.
pub fn cost_msat(bill: &Bill, offer: &ModelOffer) -> u64 {
    msat_for_units(bill.input_units, offer.input.msat_per_mtok) + msat_for_units(bill.output_units, offer.output.msat_per_mtok)
}

/// What the wallet knew when it sent a request.
#[derive(Debug, Clone)]
pub struct Expected {
    /// The wallet's own prompt count, when it had the tokenizer.
    pub prompt_tokens: Option<u64>,
    /// Cached tokens the mint must at least grant (from the wallet's log).
    pub min_cached: u64,
    pub input_paid: u64,
    pub output_paid: u64,
    pub max_tokens: u32,
}

/// Check a bill and the change that came with it against the published
/// rule. Returns one line per problem; empty means the bill is right.
pub fn check(exp: &Expected, rules: Option<&CacheRules>, bill: &Bill, input_change: u64, output_change: u64) -> Vec<String> {
    let mut bad = Vec::new();
    if let Some(n) = exp.prompt_tokens.filter(|&n| bill.counted_by == CountedBy::Tokenizer && n != bill.prompt_tokens) {
        bad.push(format!("mint counted {} prompt tokens, wallet counted {n}", bill.prompt_tokens));
    }
    match rules {
        Some(r) => {
            let block = u64::from(r.block_tokens.max(1));
            if bill.cached_tokens > bill.prompt_tokens
                || !bill.cached_tokens.is_multiple_of(block)
                || (bill.cached_tokens > 0 && bill.cached_tokens < u64::from(r.min_prefix_tokens))
            {
                bad.push(format!("{} cached tokens is not a whole-block prefix under the mint's rule", bill.cached_tokens));
            }
            if bill.cached_tokens < exp.min_cached {
                bad.push(format!(
                    "billed {} tokens as cached, but this wallet sent the first {} within the cache TTL",
                    bill.cached_tokens, exp.min_cached
                ));
            }
        }
        None if bill.cached_tokens > 0 => bad.push("mint publishes no cache rule but billed cached tokens".into()),
        None => {}
    }
    let want_in = input_units(bill.prompt_tokens, bill.cached_tokens, rules);
    if bill.input_units != want_in {
        bad.push(format!("billed {} input units; the rule gives {want_in}", bill.input_units));
    }
    if exp.input_paid.checked_sub(bill.input_units) != Some(input_change) {
        bad.push(format!("paid {} input, billed {}, but got {input_change} back", exp.input_paid, bill.input_units));
    }
    if bill.output_units > u64::from(exp.max_tokens) {
        bad.push(format!("billed {} output units, above the cap of {}", bill.output_units, exp.max_tokens));
    }
    if exp.output_paid.checked_sub(bill.output_units) != Some(output_change) {
        bad.push(format!("paid {} output, billed {}, but got {output_change} back", exp.output_paid, bill.output_units));
    }
    bad
}

/// A word-level tokenizer and template for tests, in the files a Hugging
/// Face repo would hold. Words outside the vocabulary are `<unk>`.
#[doc(hidden)]
pub mod testing {
    use super::*;

    pub const TOKENIZER_JSON: &str = r#"{
      "version": "1.0",
      "added_tokens": [{"id": 0, "content": "<s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}],
      "normalizer": null,
      "pre_tokenizer": {"type": "Whitespace"},
      "post_processor": null,
      "decoder": null,
      "model": {"type": "WordLevel", "vocab": {"<s>": 0, "<unk>": 1, "user": 2, "assistant": 3, "system": 4, ":": 5,
        "a": 6, "b": 7, "c": 8, "d": 9, "e": 10, "f": 11, "g": 12, "h": 13, "end": 14, "42": 15}, "unk_token": "<unk>"}
    }"#;

    pub const CONFIG_JSON: &str = r#"{
      "bos_token": "<s>",
      "chat_template": "{{ bos_token }}{% for m in messages %}{{ m['role'] }} : {{ m['content'] }} end {% endfor %}{% if add_generation_prompt %}assistant :{% endif %}"
    }"#;

    pub fn counter() -> PromptCounter {
        PromptCounter::from_bytes(TOKENIZER_JSON.as_bytes(), Some(CONFIG_JSON.as_bytes()), None).unwrap()
    }

    /// Write the files to `dir`, as [`PromptCounter::load`] expects.
    pub fn write_files(dir: &std::path::Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("tokenizer.json"), TOKENIZER_JSON)?;
        std::fs::write(dir.join("tokenizer_config.json"), CONFIG_JSON)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(s: &str) -> ChatMessage {
        ChatMessage { role: Role::User, content: s.into() }
    }

    fn biller() -> Biller {
        let rules = CacheRules { cached_input_ppm: 100_000, ttl_secs: 300, block_tokens: 4, min_prefix_tokens: 4 };
        Biller::new(Arc::new(testing::counter()), Some(rules))
    }

    #[test]
    fn second_turn_reuses_first_turn_and_reply() {
        let b = biller();
        let mut log = PrefixLog::default();
        let turn1 = vec![ChatMessage { role: Role::System, content: "a b c d e f".into() }, user("g h")];
        let p1 = b.prepare(&turn1).unwrap();
        // <s> system : a b c d e f end user : g h end assistant :
        assert_eq!(p1.prompt_tokens, 17);
        assert_eq!(b.cached(&log, &p1, 1000, 0), 0);
        log.record(&b.served(&turn1, &p1, "42 42"), 1000);

        // Resend the history plus the reply and a new question.
        let mut turn2 = turn1.clone();
        turn2.push(ChatMessage { role: Role::Assistant, content: "42 42".into() });
        turn2.push(user("a"));
        let p2 = b.prepare(&turn2).unwrap();
        // The finished first turn is 20 tokens: 5 whole blocks, all cached.
        assert_eq!(b.cached(&log, &p2, 1010, 0), 20);
        let bill = b.bill(&p2, 20, 7);
        assert_eq!(bill.input_units, p2.prompt_tokens - 20 + 2);
    }

    #[test]
    fn check_accepts_honest_and_flags_overcharge() {
        let rules = CacheRules { cached_input_ppm: 100_000, ttl_secs: 300, block_tokens: 16, min_prefix_tokens: 0 };
        let exp = Expected { prompt_tokens: Some(100), min_cached: 64, input_paid: 100, output_paid: 512, max_tokens: 512 };
        let honest = Bill { prompt_tokens: 100, cached_tokens: 64, input_units: 36 + 7, output_units: 30, counted_by: CountedBy::Tokenizer };
        assert!(check(&exp, Some(&rules), &honest, 57, 482).is_empty());

        // More cached than the wallet knew of (another user's prefix): fine.
        let generous = Bill { cached_tokens: 96, input_units: 4 + 10, ..honest };
        assert!(check(&exp, Some(&rules), &generous, 86, 482).is_empty());

        // Fewer cached than the wallet sent within the TTL: overcharge.
        let stingy = Bill { cached_tokens: 48, input_units: 52 + 5, ..honest };
        let bad = check(&exp, Some(&rules), &stingy, 43, 482);
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert!(bad[0].contains("within the cache TTL"));

        // Short change.
        assert_eq!(check(&exp, Some(&rules), &honest, 50, 482).len(), 1);
        // Prompt count disagrees.
        let miscounted = Bill { prompt_tokens: 101, input_units: 37 + 7, ..honest };
        assert_eq!(check(&exp, Some(&rules), &miscounted, 56, 482).len(), 1);
    }
}
