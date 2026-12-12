//! The model provider the mint proxies to, from the mint's own account.

use async_trait::async_trait;
use deduce_protocol::{ChatMessage, Usage};
use serde::Deserialize;
use serde_json::json;

#[async_trait]
pub trait Upstream: Send + Sync {
    async fn chat(&self, model: &str, messages: &[ChatMessage], max_tokens: u32) -> Result<(String, Usage), String>;
}

/// Any OpenAI-compatible `/chat/completions` endpoint.
pub struct OpenAiCompatible {
    pub client: reqwest::Client,
    pub base_url: String,
    pub api_key: String,
}

#[derive(Deserialize)]
struct Resp {
    choices: Vec<Choice>,
    usage: RespUsage,
}
#[derive(Deserialize)]
struct Choice {
    message: Msg,
}
#[derive(Deserialize)]
struct Msg {
    content: Option<String>,
}
#[derive(Deserialize)]
struct RespUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
}

#[async_trait]
impl Upstream for OpenAiCompatible {
    async fn chat(&self, model: &str, messages: &[ChatMessage], max_tokens: u32) -> Result<(String, Usage), String> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let resp: Resp = self
            .client
            .post(url)
            .bearer_auth(&self.api_key)
            .json(&json!({ "model": model, "messages": messages, "max_tokens": max_tokens }))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        let content = resp.choices.into_iter().next().and_then(|c| c.message.content).unwrap_or_default();
        Ok((content, Usage { input_tokens: resp.usage.prompt_tokens, output_tokens: resp.usage.completion_tokens }))
    }
}
