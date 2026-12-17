use std::net::SocketAddr;

use deduce_billing::compaction::{self, Assumptions};
use deduce_protocol::{AcceptedMint, CacheRules, CompactionHints, MintInfo, ModelId, ModelOffer, TokenizerRef, UnitTerms};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct MintConfig {
    pub listen: SocketAddr,
    pub name: String,
    pub operator: Option<String>,
    pub jurisdiction: Option<String>,
    /// SQLite file for the mint's keysets, quotes, and spent proofs.
    #[serde(default = "default_db")]
    pub db_path: String,
    /// 64-byte seed the mint's keys derive from; created if missing.
    #[serde(default = "default_seed")]
    pub seed_path: String,
    /// SQLite file for the wallet holding ecash received from accepted mints.
    #[serde(default = "default_treasury")]
    pub treasury_db_path: String,
    /// Mints whose ecash buys inference units here.
    #[serde(default)]
    pub accepted_mints: Vec<AcceptedMint>,
    pub upstream: UpstreamConfig,
    pub models: Vec<ModelConfig>,
    /// Where tokenizers fetched from the Hugging Face hub are kept.
    #[serde(default = "default_tokenizer_cache")]
    pub tokenizer_cache: String,
}

fn default_tokenizer_cache() -> String {
    "deduce-tokenizers".into()
}

fn default_treasury() -> String {
    "deduce-treasury.sqlite".into()
}

fn default_db() -> String {
    "deduce-mint.sqlite".into()
}

fn default_seed() -> String {
    "deduce-mint.seed".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpstreamConfig {
    pub base_url: String,
    /// Name of the environment variable holding the upstream API key.
    pub api_key_env: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelConfig {
    pub model: ModelId,
    pub upstream_model: String,
    pub max_output_tokens: u32,
    pub tokenizer: TokenizerRef,
    pub input: UnitTerms,
    pub output: UnitTerms,
    /// Count prompts with the tokenizer files in this directory
    /// (`tokenizer.json`, `tokenizer_config.json`, optional
    /// `chat_template.jinja`) instead of fetching them from the hub.
    #[serde(default)]
    pub tokenizer_dir: Option<String>,
    /// Chat template to count with, if not the tokenizer's own. Published
    /// in the offer either way.
    #[serde(default)]
    pub chat_template: Option<String>,
    /// Cache discount rule. Needs a public tokenizer: the mint counts and
    /// hashes every prompt itself, and the wallet repeats the computation.
    #[serde(default)]
    pub cache: Option<CacheRules>,
    /// Compaction advice published in the offer, derived from the prices
    /// above unless set outright.
    #[serde(default)]
    pub compaction: CompactionConfig,
}

/// How the mint derives the compaction hints it advertises. Every field is
/// optional; the defaults are deduce_billing's [`Assumptions`].
#[derive(Debug, Clone, Deserialize)]
pub struct CompactionConfig {
    /// `false`: advertise no hints for this model.
    #[serde(default = "yes")]
    pub advertise: bool,
    /// Assumed summary size per million tokens summarized (default 100_000).
    pub summary_ratio_ppm: Option<u32>,
    /// Assumed tokens added per turn (default 2048).
    pub turn_tokens: Option<u64>,
    /// The model's context window; the trigger is kept inside it.
    pub context_tokens: Option<u64>,
    /// Assume the summary call misses the cache (default: it hits).
    #[serde(default)]
    pub summary_cold: bool,
    /// Publish these instead of the derived values.
    pub trigger_tokens: Option<u64>,
    pub log2_switch_tokens: Option<u64>,
    pub summary_block_log2: Option<u8>,
}

fn yes() -> bool {
    true
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            advertise: true,
            summary_ratio_ppm: None,
            turn_tokens: None,
            context_tokens: None,
            summary_cold: false,
            trigger_tokens: None,
            log2_switch_tokens: None,
            summary_block_log2: None,
        }
    }
}

impl ModelConfig {
    /// The compaction hints for this model's offer.
    pub fn compaction_hints(&self) -> Option<CompactionHints> {
        let c = &self.compaction;
        if !c.advertise {
            return None;
        }
        let d = Assumptions::default();
        let a = Assumptions {
            summary_ratio: c.summary_ratio_ppm.map_or(d.summary_ratio, |p| f64::from(p) / 1e6),
            turn_tokens: c.turn_tokens.unwrap_or(d.turn_tokens),
            summary_reads_cache: !c.summary_cold,
            context_tokens: c.context_tokens,
            ..d
        };
        let offer = ModelOffer {
            model: self.model.clone(),
            tokenizer: self.tokenizer.clone(),
            input: self.input.clone(),
            output: self.output.clone(),
            max_output_tokens: self.max_output_tokens,
            chat_template: None,
            cache: self.cache.clone(),
            compaction: None,
        };
        let mut h = compaction::derive(&offer, &a)?;
        if let Some(t) = c.trigger_tokens {
            h.trigger_tokens = t;
        }
        if let Some(t) = c.log2_switch_tokens {
            h.log2_switch_tokens = Some(t);
        }
        if let Some(k) = c.summary_block_log2 {
            h.summary_block_log2 = k;
        }
        Some(h)
    }

    /// Whether the mint counts prompts itself (else it bills the
    /// upstream's usage report).
    pub fn counts_locally(&self) -> bool {
        self.tokenizer_dir.is_some() || self.cache.is_some()
    }

    pub fn terms(&self, dir: deduce_protocol::Direction) -> &UnitTerms {
        match dir {
            deduce_protocol::Direction::Input => &self.input,
            deduce_protocol::Direction::Output => &self.output,
        }
    }
}

impl MintConfig {
    pub fn info(&self) -> MintInfo {
        MintInfo {
            name: self.name.clone(),
            operator: self.operator.clone(),
            jurisdiction: self.jurisdiction.clone(),
            accepted_mints: self.accepted_mints.clone(),
            offers: self
                .models
                .iter()
                .map(|m| ModelOffer {
                    model: m.model.clone(),
                    tokenizer: m.tokenizer.clone(),
                    input: m.input.clone(),
                    output: m.output.clone(),
                    max_output_tokens: m.max_output_tokens,
                    chat_template: m.chat_template.clone(),
                    cache: m.cache.clone(),
                    compaction: m.compaction_hints(),
                })
                .collect(),
        }
    }

    pub fn model(&self, id: &ModelId) -> Option<&ModelConfig> {
        self.models.iter().find(|m| &m.model == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses() {
        let cfg: MintConfig = toml::from_str(include_str!("../mint.example.toml")).unwrap();
        let info = cfg.info();
        assert_eq!(info.offers.len(), 1);
        assert_eq!(info.offers[0].output.msat_per_mtok, 700_000);
        let cache = info.offers[0].cache.as_ref().unwrap();
        assert_eq!((cache.cached_input_ppm, cache.ttl_secs, cache.block_tokens), (100_000, 300, 16));
        let h = info.offers[0].compaction.as_ref().unwrap();
        assert!(h.trigger_tokens.is_power_of_two() && h.trigger_tokens <= 32_768);
    }

    #[test]
    fn compaction_can_be_turned_off_or_overridden() {
        let mut cfg: MintConfig = toml::from_str(include_str!("../mint.example.toml")).unwrap();
        cfg.models[0].compaction.trigger_tokens = Some(4096);
        assert_eq!(cfg.info().offers[0].compaction.as_ref().unwrap().trigger_tokens, 4096);
        cfg.models[0].compaction.advertise = false;
        assert!(cfg.info().offers[0].compaction.is_none());
    }
}
