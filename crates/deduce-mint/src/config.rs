use std::net::SocketAddr;

use deduce_protocol::{AcceptedMint, MintInfo, ModelId, ModelOffer, TokenizerRef, UnitTerms};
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
}

impl ModelConfig {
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
        assert_eq!(info.offers[0].output.msat_per_mtok, 300_000);
    }
}
