//! When compacting a conversation pays off at a mint's prices.
//!
//! A wallet that resends a growing conversation pays for every old token
//! again on every turn, at the cached rate if it is still in the cache.
//! Replacing the history by a summary costs one summary call (read the
//! history, write the summary at the output price) and one cache miss on the
//! summary, and saves the cached reread of everything the summary dropped on
//! every later turn. Since both sides grow with the context size C, C
//! cancels and the break-even is a number of turns:
//!
//! ```text
//! n* = (s + r * out/in + r * (1 + w)) / ((1 - r) * c)
//! ```
//!
//! where `r` is the summary ratio, `c` the cached price as a share of the
//! input price, `w` the cache-write surcharge (0 at deduce mints), and `s`
//! the price share at which the summary call reads the history: `c` if the
//! wallet asks for the summary within the cache TTL (the history is then a
//! cached prefix under the mint's rule), 1 if it does not.
//!
//! [`derive`] turns that into the [`CompactionHints`] a mint advertises, and
//! [`simulate`] is the same turn-by-turn model as the break-even dashboard,
//! used to price log2 compaction against compacting at the trigger.
//! These are advice: nothing here affects a bill. See docs/compaction.md.

use deduce_protocol::{CompactionHints, ModelOffer};

/// Prices per token, in any one currency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Prices {
    pub input: f64,
    pub output: f64,
    /// Cached input as a share of the input price. 1.0 without a cache rule.
    pub cached_share: f64,
    /// Extra share of the input price paid for writing uncached tokens.
    pub write_surcharge: f64,
}

impl Prices {
    /// The prices in an offer. Deduce mints bill uncached input at the plain
    /// input price, so there is no write surcharge.
    pub fn from_offer(offer: &ModelOffer) -> Self {
        Self {
            input: offer.input.msat_per_mtok as f64,
            output: offer.output.msat_per_mtok as f64,
            cached_share: offer.cache.as_ref().map_or(1.0, |c| f64::from(c.cached_input_ppm) / 1e6),
            write_surcharge: 0.0,
        }
    }
}

/// What the mint assumes about a typical conversation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Assumptions {
    /// Summary size as a share of what it summarizes.
    pub summary_ratio: f64,
    /// Tokens added per turn, prompt plus reply.
    pub turn_tokens: u64,
    /// Whether the summary call reads the history from the cache.
    pub summary_reads_cache: bool,
    /// The model's context window, if the trigger must fit inside it.
    pub context_tokens: Option<u64>,
    /// Turns simulated when looking for the log2 switch.
    pub horizon_turns: u32,
}

impl Default for Assumptions {
    fn default() -> Self {
        Self { summary_ratio: 0.1, turn_tokens: 2048, summary_reads_cache: true, context_tokens: None, horizon_turns: 2000 }
    }
}

/// Turns after which compacting once has paid for itself. `None` if it
/// never does (cached tokens are free, or the summary is no smaller).
pub fn breakeven_turns(p: &Prices, a: &Assumptions) -> Option<f64> {
    let r = a.summary_ratio;
    let read = if a.summary_reads_cache { p.cached_share } else { 1.0 };
    let cost = read + r * p.output / p.input + r * (1.0 + p.write_surcharge);
    let saved = (1.0 - r) * p.cached_share;
    (saved > 0.0 && p.input > 0.0).then(|| cost / saved)
}

fn pow2_ceil(x: f64) -> u64 {
    (x.max(1.0).ceil() as u64).next_power_of_two()
}

fn log2_round(x: f64) -> u8 {
    x.max(1.0).log2().round() as u8
}

/// The hints a mint advertises for `offer`, or `None` if compaction never
/// pays off at its prices.
pub fn derive(offer: &ModelOffer, a: &Assumptions) -> Option<CompactionHints> {
    let block = offer.cache.as_ref().map_or(1, |c| u64::from(c.block_tokens.max(1)));
    derive_from_prices(&Prices::from_offer(offer), block, a)
}

/// Verbatim turns per log2 leaf: a quarter of the trigger.
pub fn turns_per_leaf(trigger: u64, a: &Assumptions) -> u32 {
    ((trigger as f64 / 4.0) / a.turn_tokens.max(1) as f64).round().max(1.0) as u32
}

/// [`derive`] from bare prices, with cache blocks of `block_min` tokens.
pub fn derive_from_prices(p: &Prices, block_min: u64, a: &Assumptions) -> Option<CompactionHints> {
    let p = *p;
    let n = breakeven_turns(&p, a)?;
    let r = a.summary_ratio;
    let turn = a.turn_tokens.max(1) as f64;

    // Compacting at T leaves r*T, so the next compaction comes (1-r)*T/turn
    // turns later. Make that at least the break-even, so every compaction
    // has time to pay back before the next one.
    let mut trigger = pow2_ceil(n * turn / (1.0 - r));
    if let Some(ctx) = a.context_tokens.filter(|&c| c >= 2) {
        // Leave room for the reply: at most the largest power of two at or
        // below three quarters of the window.
        let cap = 1u64 << ((ctx * 3 / 4).max(1)).ilog2();
        trigger = trigger.min(cap);
    }

    // A log2 leaf summarizes a quarter of the trigger (so the verbatim tail
    // stays under half of it) into one block of 2^k tokens, at least one
    // cache block.
    let block_min = block_min.max(1);
    let mut k = log2_round(r * trigger as f64 / 4.0);
    while (1u64 << k) < block_min || !(1u64 << k).is_multiple_of(block_min) {
        k += 1;
        if k >= 40 {
            break;
        }
    }

    // Compacting at the trigger again and again summarizes summaries, so
    // the earliest turns fade by r at every fold. Log2 keeps old turns at
    // one summary per level instead, so switch to it where the second fold
    // would come: after T, then (1 - r) * T more tokens.
    let switch = pow2_ceil((2.0 - r) * trigger as f64);
    let plan = Plan { trigger, block_log2: k, turns_per_leaf: turns_per_leaf(trigger, a) };
    let premium = log2_premium(&p, a, &plan);

    Some(CompactionHints {
        breakeven_turns: n.ceil() as u32,
        trigger_tokens: trigger,
        log2_switch_tokens: Some(switch),
        log2_premium_ppm: premium.map(|x| (x * 1e6).round().min(f64::from(u32::MAX)) as u32),
        summary_block_log2: k,
        summary_ratio_ppm: (r * 1e6).round() as u32,
        turn_tokens: a.turn_tokens.min(u64::from(u32::MAX)) as u32,
    })
}

/// How a wallet compacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Never: resend everything.
    None,
    /// Summarize everything once the prompt reaches the trigger.
    AtTrigger,
    /// Log2 (binary counter) blocks, with the trigger as a fallback.
    Log2,
}

/// The knobs of a compaction schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub trigger: u64,
    /// Summary blocks are 2^k tokens.
    pub block_log2: u8,
    /// Verbatim turns folded into each leaf summary.
    pub turns_per_leaf: u32,
}

/// Cost and prompt size after each turn of a simulated conversation.
#[derive(Debug, Clone, Default)]
pub struct Run {
    /// Cumulative cost after turn t (index 0 is before the first turn).
    pub cum: Vec<f64>,
    /// Prompt tokens sent at turn t.
    pub prompt: Vec<f64>,
}

#[derive(Clone, Copy, PartialEq)]
enum Seg {
    Turn(u32),
    Block(u32),
    Summary(u32),
}

/// Simulate `turns` turns of `a.turn_tokens` each, starting from an empty
/// conversation, with the cache warm throughout. Tokens matching the last
/// request's prefix are billed at the cached rate, the rest at the input
/// price plus surcharge; summary calls read at the input or cached price
/// and write at the output price. Output of ordinary turns is the same
/// under every strategy and left out. The dashboard's model, in Rust.
pub fn simulate(p: &Prices, a: &Assumptions, plan: &Plan, strategy: Strategy, turns: u32) -> Run {
    let (rd, wr, o) = (p.input * p.cached_share, p.input * (1.0 + p.write_surcharge), p.output);
    let si = if a.summary_reads_cache { rd } else { p.input };
    let turn = a.turn_tokens as f64;
    let block = (1u64 << plan.block_log2) as f64;
    let r = a.summary_ratio;
    // Log2 keeps everything above, so it falls back to a full fold only at
    // twice the trigger.
    let fold_at = match strategy {
        Strategy::Log2 => 2.0 * plan.trigger as f64,
        _ => plan.trigger as f64,
    };

    let mut uid = 0u32;
    let mut next = || {
        uid += 1;
        uid
    };
    let mut size = std::collections::HashMap::<u32, f64>::new();
    let mut head: Vec<Seg> = Vec::new();
    let mut blocks: Vec<(u32, u32)> = Vec::new(); // (level, id), highest level first
    let mut tail: Vec<Seg> = Vec::new();
    let mut prev: Vec<Seg> = Vec::new();
    let mut run = Run { cum: vec![0.0], prompt: vec![0.0] };
    let len = |s: &Seg, size: &std::collections::HashMap<u32, f64>| match s {
        Seg::Turn(_) => turn,
        Seg::Block(i) | Seg::Summary(i) => size[i],
    };

    for t in 1..=turns {
        let mut extra = 0.0;
        tail.push(Seg::Turn(t));
        if strategy == Strategy::Log2 && tail.len() as u32 >= 2 * plan.turns_per_leaf {
            let take = plan.turns_per_leaf as usize;
            tail.drain(..take);
            extra += take as f64 * turn * si + block * o;
            let mut level = 0u32;
            // Two blocks of one level merge into one of the next; carries
            // cascade like binary addition. Each merge reads two blocks and
            // writes one of the same size.
            while let Some(j) = blocks.iter().position(|&(l, _)| l == level) {
                blocks.remove(j);
                extra += 2.0 * block * si + block * o;
                level += 1;
            }
            let id = next();
            size.insert(id, block);
            blocks.push((level, id));
            blocks.sort_by_key(|b| std::cmp::Reverse(b.0));
        }
        let mut prompt: Vec<Seg> =
            head.iter().copied().chain(blocks.iter().map(|&(_, i)| Seg::Block(i))).chain(tail.iter().copied()).collect();
        if strategy != Strategy::None {
            let total: f64 = prompt.iter().map(|s| len(s, &size)).sum();
            if total >= fold_at {
                let id = next();
                size.insert(id, r * total);
                extra += total * si + r * total * o;
                head = vec![Seg::Summary(id)];
                blocks.clear();
                tail.clear();
                prompt = head.clone();
            }
        }
        let mut cached = 0.0;
        for (x, y) in prompt.iter().zip(&prev) {
            if x != y {
                break;
            }
            cached += len(x, &size);
        }
        let total: f64 = prompt.iter().map(|s| len(s, &size)).sum();
        let cost = extra + cached * rd + (total - cached) * wr;
        run.cum.push(run.cum.last().unwrap() + cost);
        run.prompt.push(total);
        prev = prompt;
    }
    run
}

/// How much more log2 costs than compacting at the trigger over the
/// horizon, as a share (0.5 = half again). `None` if it costs less.
pub fn log2_premium(p: &Prices, a: &Assumptions, plan: &Plan) -> Option<f64> {
    let n = a.horizon_turns as usize;
    let once = simulate(p, a, plan, Strategy::AtTrigger, a.horizon_turns).cum[n];
    let log = simulate(p, a, plan, Strategy::Log2, a.horizon_turns).cum[n];
    (log > once && once > 0.0).then(|| log / once - 1.0)
}

/// What a wallet should do with a conversation of `conversation_tokens`
/// sent verbatim so far, whose current prompt is `prompt_tokens`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advice {
    /// Below the trigger: keep everything verbatim.
    Keep,
    /// Summarize the whole prompt now.
    CompactNow,
    /// Past the switch: keep log2 summary blocks of 2^k tokens.
    Log2 { block_log2: u8 },
}

pub fn advise(h: &CompactionHints, prompt_tokens: u64, conversation_tokens: u64) -> Advice {
    if h.log2_switch_tokens.is_some_and(|s| conversation_tokens >= s) {
        Advice::Log2 { block_log2: h.summary_block_log2 }
    } else if prompt_tokens >= h.trigger_tokens {
        Advice::CompactNow
    } else {
        Advice::Keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deduce_protocol::{CacheRules, ModelId, TokenizerRef, UnitTerms};

    fn offer(input: u64, output: u64, cached_ppm: u32) -> ModelOffer {
        ModelOffer {
            model: ModelId::new("m"),
            tokenizer: TokenizerRef::UpstreamReported,
            input: UnitTerms { msat_per_mtok: input, keyset_ids: vec![] },
            output: UnitTerms { msat_per_mtok: output, keyset_ids: vec![] },
            max_output_tokens: 512,
            chat_template: None,
            cache: Some(CacheRules { cached_input_ppm: cached_ppm, ttl_secs: 300, block_tokens: 16, min_prefix_tokens: 0 }),
            compaction: None,
        }
    }

    #[test]
    fn breakeven_matches_the_dashboard() {
        let cold = Assumptions { summary_reads_cache: false, ..Default::default() };
        // Sonnet-like: $3 in, $15 out, cache read 10%, write +25%.
        let sonnet = Prices { input: 3.0, output: 15.0, cached_share: 0.1, write_surcharge: 0.25 };
        assert_eq!(breakeven_turns(&sonnet, &cold).unwrap().ceil(), 19.0); // 18.06
        // DeepSeek-like: $0.15 in, $0.60 out, cache hit 2%.
        let ds = Prices { input: 0.15, output: 0.6, cached_share: 0.02, write_surcharge: 0.0 };
        assert_eq!(breakeven_turns(&ds, &cold).unwrap().round(), 83.0); // 83.3
        // Reading the history from cache for the summary call helps a lot.
        let warm = Assumptions::default();
        assert!(breakeven_turns(&sonnet, &warm).unwrap() < 9.0); // 8.06
        // Free cached tokens: compaction never pays.
        let free = Prices { cached_share: 0.0, ..ds };
        assert!(breakeven_turns(&free, &warm).is_none());
    }

    #[test]
    fn hints_are_powers_of_two_and_cache_aligned() {
        let h = derive(&offer(200_000, 700_000, 100_000), &Assumptions::default()).unwrap();
        assert!(h.trigger_tokens.is_power_of_two());
        assert!((1u64 << h.summary_block_log2).is_multiple_of(16));
        assert!(h.log2_switch_tokens.unwrap().is_power_of_two());
        assert_eq!(h.log2_switch_tokens.unwrap(), 2 * h.trigger_tokens);
        // On cost alone, log2 loses to folding at the trigger; it buys
        // retention of old turns, and the premium says what that costs.
        let prem = h.log2_premium_ppm.unwrap();
        assert!(prem > 100_000 && prem < 1_000_000, "{prem}");
        // Cheaper cache reads mean compaction pays later.
        let cheap = derive(&offer(200_000, 700_000, 20_000), &Assumptions::default()).unwrap();
        assert!(cheap.breakeven_turns > h.breakeven_turns);
        assert!(cheap.trigger_tokens > h.trigger_tokens);
    }

    #[test]
    fn trigger_fits_the_context_window() {
        let a = Assumptions { context_tokens: Some(32_768), ..Default::default() };
        let h = derive(&offer(200_000, 700_000, 20_000), &a).unwrap();
        assert_eq!(h.trigger_tokens, 16_384);
    }

    #[test]
    fn log2_prompt_stays_small() {
        let o = offer(200_000, 700_000, 100_000);
        let a = Assumptions::default();
        let h = derive(&o, &a).unwrap();
        let plan = Plan { trigger: h.trigger_tokens, block_log2: h.summary_block_log2, turns_per_leaf: 4 };
        let p = Prices::from_offer(&o);
        let none = simulate(&p, &a, &plan, Strategy::None, 1000);
        let log = simulate(&p, &a, &plan, Strategy::Log2, 1000);
        assert!(log.cum[1000] < none.cum[1000] / 5.0);
        // Never folds everything: about log2(leaves) blocks plus the tail.
        assert!(log.prompt.iter().all(|&x| x < 2.0 * h.trigger_tokens as f64));
    }

    #[test]
    fn advice_follows_the_thresholds() {
        let h = CompactionHints {
            breakeven_turns: 8,
            trigger_tokens: 16_384,
            log2_switch_tokens: Some(65_536),
            summary_block_log2: 10,
            summary_ratio_ppm: 100_000,
            turn_tokens: 2048,
            log2_premium_ppm: None,
        };
        assert_eq!(advise(&h, 4_000, 4_000), Advice::Keep);
        assert_eq!(advise(&h, 20_000, 30_000), Advice::CompactNow);
        assert_eq!(advise(&h, 9_000, 70_000), Advice::Log2 { block_log2: 10 });
    }
}
