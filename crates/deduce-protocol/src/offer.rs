//! What a mint sells: models, units, and prices.

use std::fmt;

use cashu::nuts::CurrencyUnit;
use serde::{Deserialize, Serialize};

/// A model name as the mint advertises it, e.g. `qwen3-32b`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelId(pub String);

impl ModelId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether a unit pays for prompt tokens or for generated tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Input,
    Output,
}

impl Direction {
    fn suffix(self) -> &'static str {
        match self {
            Direction::Input => "in",
            Direction::Output => "out",
        }
    }

    /// The Cashu unit for this model and direction, e.g. `qwen3-32b:in`.
    /// Cashu lowercases custom units, so model ids should be lowercase.
    pub fn unit_for(self, model: &ModelId) -> CurrencyUnit {
        CurrencyUnit::custom(format!("{}:{}", model.as_str(), self.suffix()))
    }
}

/// How token counts are measured for a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TokenizerRef {
    /// A Hugging Face `tokenizer.json`, so the client can count before paying.
    HuggingFace { repo: String, revision: Option<String> },
    /// A tiktoken encoding name, e.g. `o200k_base`.
    Tiktoken { encoding: String },
    /// Closed model with no public tokenizer: the upstream usage report is
    /// the count, and the client trusts the mint's accounting.
    UpstreamReported,
}

/// Terms for one unit (one keyset) of a model. One unit is one model
/// token; Cashu's power-of-two denominations cover any count exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitTerms {
    /// The mint's price per million tokens, in millisatoshis. Each mint
    /// sets its own markup. Per million so cheap models can be priced
    /// below 1 msat per token.
    pub msat_per_mtok: u64,
    /// Active Cashu keyset ids for this unit (hex), if already created.
    #[serde(default)]
    pub keyset_ids: Vec<String>,
}

/// One model a mint serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOffer {
    pub model: ModelId,
    pub tokenizer: TokenizerRef,
    pub input: UnitTerms,
    pub output: UnitTerms,
    /// Largest `max_tokens` the mint will accept in one request.
    pub max_output_tokens: u32,
}

impl ModelOffer {
    pub fn terms(&self, dir: Direction) -> &UnitTerms {
        match dir {
            Direction::Input => &self.input,
            Direction::Output => &self.output,
        }
    }

    pub fn unit(&self, dir: Direction) -> CurrencyUnit {
        dir.unit_for(&self.model)
    }
}

/// What `GET /v1/deduce/info` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MintInfo {
    pub name: String,
    /// Stable operator identity (e.g. a Nostr npub). Clients use it to keep
    /// fragments of one query on different operators. Self-reported, so it
    /// does not by itself defend against one party running many mints.
    pub operator: Option<String>,
    /// Self-reported jurisdiction, ISO 3166 code.
    pub jurisdiction: Option<String>,
    pub offers: Vec<ModelOffer>,
    /// Other Cashu mints whose ecash this mint takes as payment for
    /// inference units (e.g. the sat mints Routstr providers accept).
    #[serde(default)]
    pub accepted_mints: Vec<AcceptedMint>,
}

/// A mint whose ecash buys inference units here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedMint {
    pub url: String,
    /// Unit of that mint's ecash. Only `sat` is supported for now.
    #[serde(default = "sat")]
    pub unit: String,
}

fn sat() -> String {
    "sat".into()
}

/// Units (tokens) bought for `paid_msat`, rounding down. The remainder is
/// the mint's.
pub fn units_for_msat(paid_msat: u64, msat_per_mtok: u64) -> u64 {
    let units = (u128::from(paid_msat) * 1_000_000).checked_div(u128::from(msat_per_mtok)).unwrap_or(0);
    u64::try_from(units).unwrap_or(u64::MAX)
}

/// Price of `units` tokens in msat, rounding up.
pub fn msat_for_units(units: u64, msat_per_mtok: u64) -> u64 {
    let msat = (u128::from(units) * u128::from(msat_per_mtok)).div_ceil(1_000_000);
    u64::try_from(msat).unwrap_or(u64::MAX)
}

impl MintInfo {
    pub fn offer(&self, model: &ModelId) -> Option<&ModelOffer> {
        self.offers.iter().find(|o| &o.model == model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_per_model_and_direction() {
        let m = ModelId::new("qwen3-32b");
        assert_eq!(Direction::Input.unit_for(&m).to_string(), "qwen3-32b:in");
        assert_eq!(Direction::Output.unit_for(&m).to_string(), "qwen3-32b:out");
        assert_ne!(Direction::Input.unit_for(&m), Direction::Output.unit_for(&m));
    }
}
