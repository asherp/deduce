//! Kotlin bindings (UniFFI) for the deduce wallet core.
//!
//! The Android app holds one [`DeduceWallet`] per mint URL. Every call that
//! touches the network is `suspend` on the Kotlin side and runs on a Tokio
//! runtime owned by UniFFI.

use std::sync::Arc;

use deduce_billing::compaction::{Advice, advise};
use deduce_client::deduce_protocol::{Direction as PDirection, ModelId, TokenizerRef};
use deduce_client::{Client, ClientError};

mod phone;
mod split;
pub use phone::*;
pub use split::*;

uniffi::setup_scaffolding!();

/// Every failure reaches Kotlin as `DeduceException.Failed` whose `message`
/// is the error text.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum DeduceError {
    #[error("{0}")]
    Failed(String),
}

impl From<ClientError> for DeduceError {
    fn from(e: ClientError) -> Self {
        DeduceError::Failed(e.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Direction {
    Input,
    Output,
}

impl From<Direction> for PDirection {
    fn from(d: Direction) -> Self {
        match d {
            Direction::Input => PDirection::Input,
            Direction::Output => PDirection::Output,
        }
    }
}

/// The mint's published cache rule for a model.
#[derive(Debug, Clone, uniffi::Record)]
pub struct CacheTerms {
    /// Input units per million cached tokens (100000 = a tenth).
    pub cached_input_ppm: u32,
    pub ttl_secs: u64,
    pub block_tokens: u32,
    pub min_prefix_tokens: u32,
}

/// The mint's advice on when to compact a conversation with a model.
#[derive(Debug, Clone, uniffi::Record)]
pub struct CompactionTerms {
    /// Turns after which a summary has paid for itself.
    pub breakeven_turns: u32,
    /// Prompt size at which to summarize once.
    pub trigger_tokens: u64,
    /// Conversation size past which to switch to log2 compaction.
    pub log2_switch_tokens: Option<u64>,
    /// Log2 summary blocks are this many tokens (a power of two).
    pub summary_block_tokens: u64,
    /// Extra cost of log2 over summarizing at the trigger, per million.
    pub log2_premium_ppm: Option<u32>,
}

/// What to do with a conversation of this size, by the mint's hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CompactionAdvice {
    /// No hints, or below the trigger.
    Keep,
    CompactNow,
    Log2,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ModelPrice {
    pub model: String,
    /// msat per million tokens.
    pub input_msat_per_mtok: u64,
    pub output_msat_per_mtok: u64,
    pub max_output_tokens: u32,
    /// Where the wallet gets the tokenizer, for display.
    pub tokenizer: String,
    /// None: no cache discount.
    pub cache: Option<CacheTerms>,
    /// None: the mint gives no compaction advice.
    pub compaction: Option<CompactionTerms>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct MintSummary {
    pub url: String,
    pub name: String,
    pub operator: Option<String>,
    pub jurisdiction: Option<String>,
    pub models: Vec<ModelPrice>,
    pub accepted_mints: Vec<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ModelBalance {
    pub model: String,
    pub input: u64,
    pub output: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PromptCount {
    /// Input units paid up front (the whole prompt).
    pub tokens: u64,
    pub exact: bool,
    pub note: Option<String>,
    /// Tokens the mint must bill as cached, by this wallet's own history.
    pub cached: u64,
    /// Input units the bill comes to at most; the rest comes back.
    pub input_units: u64,
    /// Whether this prompt is past the mint's compaction thresholds.
    pub advice: CompactionAdvice,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ChatReply {
    pub content: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub input_paid: u64,
    pub output_paid: u64,
    /// Output units returned.
    pub change: u64,
    /// Input units returned (cache discount, overcount).
    pub input_change: u64,
    /// The mint's bill: prompt tokens, how many at the cached rate, and the
    /// units it kept.
    pub billed_prompt_tokens: u64,
    pub cached_tokens: u64,
    pub billed_input: u64,
    pub billed_output: u64,
    pub count_exact: bool,
    /// What the request cost at the mint's listed prices, in msat.
    pub cost_msat: u64,
    /// Where the bill broke the mint's published rule; empty if it checks out.
    pub problems: Vec<String>,
}

fn chat_reply(r: deduce_client::Reply, cost_msat: u64) -> ChatReply {
    ChatReply {
        content: r.content,
        input_tokens: r.input_tokens,
        output_tokens: r.output_tokens,
        input_paid: r.input_paid,
        output_paid: r.output_paid,
        change: r.change,
        input_change: r.input_change,
        billed_prompt_tokens: r.bill.prompt_tokens,
        cached_tokens: r.bill.cached_tokens,
        billed_input: r.bill.input_units,
        billed_output: r.bill.output_units,
        count_exact: r.count.exact,
        cost_msat,
        problems: r.problems,
    }
}

/// A bill that broke a mint's published rule.
#[derive(Debug, Clone, uniffi::Record)]
pub struct BillingFlag {
    pub mint_url: String,
    pub model: String,
    /// Unix seconds.
    pub at: u64,
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Received {
    pub model: String,
    pub direction: Direction,
    pub units: u64,
}

/// Default output cap the wallet prepays per request.
#[uniffi::export]
pub fn default_max_tokens() -> u32 {
    deduce_client::DEFAULT_MAX_TOKENS
}

#[derive(uniffi::Object)]
pub struct DeduceWallet {
    pub(crate) inner: Client,
}

#[uniffi::export(async_runtime = "tokio")]
impl DeduceWallet {
    /// Open (or create) the wallet in `data_dir` for the mint at `mint_url`.
    #[uniffi::constructor]
    pub async fn open(data_dir: String, mint_url: String) -> Result<Arc<Self>, DeduceError> {
        Ok(Arc::new(Self { inner: Client::open(data_dir, &mint_url).await? }))
    }

    pub fn mint_url(&self) -> String {
        self.inner.mint_url().to_string()
    }

    pub async fn info(&self, refresh: bool) -> Result<MintSummary, DeduceError> {
        let i = if refresh { self.inner.refresh().await? } else { self.inner.info().await? };
        Ok(MintSummary {
            url: self.inner.mint_url().to_string(),
            name: i.name,
            operator: i.operator,
            jurisdiction: i.jurisdiction,
            models: i
                .offers
                .into_iter()
                .map(|o| ModelPrice {
                    model: o.model.to_string(),
                    input_msat_per_mtok: o.input.msat_per_mtok,
                    output_msat_per_mtok: o.output.msat_per_mtok,
                    max_output_tokens: o.max_output_tokens,
                    tokenizer: match o.tokenizer {
                        TokenizerRef::HuggingFace { repo, .. } => repo,
                        TokenizerRef::Tiktoken { encoding } => format!("tiktoken {encoding}"),
                        TokenizerRef::UpstreamReported => "reported by upstream".into(),
                    },
                    cache: o.cache.map(|c| CacheTerms {
                        cached_input_ppm: c.cached_input_ppm,
                        ttl_secs: c.ttl_secs,
                        block_tokens: c.block_tokens,
                        min_prefix_tokens: c.min_prefix_tokens,
                    }),
                    compaction: o.compaction.map(|h| CompactionTerms {
                        breakeven_turns: h.breakeven_turns,
                        trigger_tokens: h.trigger_tokens,
                        log2_switch_tokens: h.log2_switch_tokens,
                        summary_block_tokens: 1u64 << h.summary_block_log2.min(63),
                        log2_premium_ppm: h.log2_premium_ppm,
                    }),
                })
                .collect(),
            accepted_mints: i.accepted_mints.into_iter().map(|m| m.url).collect(),
        })
    }

    pub async fn balances(&self) -> Result<Vec<ModelBalance>, DeduceError> {
        Ok(self
            .inner
            .balances()
            .await?
            .into_iter()
            .map(|b| ModelBalance { model: b.model.to_string(), input: b.input, output: b.output })
            .collect())
    }

    /// Buy units with sat ecash (`cashuA...`/`cashuB...`) from an accepted mint.
    pub async fn buy(&self, model: String, direction: Direction, token: String) -> Result<u64, DeduceError> {
        Ok(self.inner.buy(&ModelId::new(model), direction.into(), &token).await?)
    }

    pub async fn count_prompt(&self, model: String, system: Option<String>, prompt: String) -> Result<PromptCount, DeduceError> {
        let model = ModelId::new(model);
        let c = self.inner.count_prompt(&model, &Client::messages(system.as_deref(), &prompt)).await?;
        // One prompt is the whole conversation the wallet sends for now.
        let info = self.inner.info().await?;
        let advice = match info.offer(&model).and_then(|o| o.compaction.as_ref()).map(|h| advise(h, c.tokens, c.tokens)) {
            Some(Advice::CompactNow) => CompactionAdvice::CompactNow,
            Some(Advice::Log2 { .. }) => CompactionAdvice::Log2,
            _ => CompactionAdvice::Keep,
        };
        Ok(PromptCount { tokens: c.tokens, exact: c.exact, note: c.note, cached: c.cached, input_units: c.input_units, advice })
    }

    /// Pay for and send one prompt. `max_tokens` of None uses the default cap.
    pub async fn ask(
        &self,
        model: String,
        system: Option<String>,
        prompt: String,
        max_tokens: Option<u32>,
    ) -> Result<ChatReply, DeduceError> {
        let model = ModelId::new(model);
        let r = self.inner.ask(&model, Client::messages(system.as_deref(), &prompt), max_tokens, None).await?;
        let info = self.inner.info().await?;
        let cost_msat = info.offer(&model).map(|o| deduce_billing::cost_msat(&r.bill, o)).unwrap_or(0);
        Ok(chat_reply(r, cost_msat))
    }

    /// Bills that broke a mint's published rule: this mint's, or every
    /// mint's if `all_mints`.
    pub async fn billing_flags(&self, all_mints: bool) -> Vec<BillingFlag> {
        self.inner
            .billing_flags(all_mints)
            .await
            .into_iter()
            .map(|f| BillingFlag { mint_url: f.mint_url, model: f.model.to_string(), at: f.at, problems: f.problems })
            .collect()
    }

    /// Take units out as a token, to move them to another wallet.
    pub async fn send_units(&self, model: String, direction: Direction, amount: u64) -> Result<String, DeduceError> {
        Ok(self.inner.send_units(&ModelId::new(model), direction.into(), amount).await?)
    }

    pub async fn receive_units(&self, token: String) -> Result<Received, DeduceError> {
        let (model, dir, units) = self.inner.receive_units(&token).await?;
        let direction = match dir {
            PDirection::Input => Direction::Input,
            PDirection::Output => Direction::Output,
        };
        Ok(Received { model: model.to_string(), direction, units })
    }
}
