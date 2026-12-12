use std::net::SocketAddr;

use deduce_protocol::{MintInfo, ModelId, ModelOffer, TokenizerRef, UnitTerms};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct MintConfig {
    pub listen: SocketAddr,
    pub name: String,
    pub operator: Option<String>,
    pub jurisdiction: Option<String>,
    pub upstream: UpstreamConfig,
    pub models: Vec<ModelConfig>,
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

impl MintConfig {
    pub fn info(&self) -> MintInfo {
        MintInfo {
            name: self.name.clone(),
            operator: self.operator.clone(),
            jurisdiction: self.jurisdiction.clone(),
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
        assert_eq!(info.offers[0].output.price_msat, 30);
    }
}
