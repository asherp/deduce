//! Counting a prompt in the model's own tokens.
//!
//! Mint and wallet both count the prompt the way the model server will:
//! render the model's chat template (with the generation prompt) and
//! tokenize the result with the model's `tokenizer.json`. Special tokens in
//! the rendered text, such as `<bos>` from `{{ bos_token }}`, count once,
//! which matches a llama.cpp server that renders without BOS and adds it
//! while tokenizing.
//!
//! When the mint's offer names no public tokenizer, or it cannot be fetched,
//! [`estimate`] gives a deliberately high count instead: whatever the bill
//! does not use comes back as input change.

use std::path::{Path, PathBuf};

use deduce_protocol::{ChatMessage, Role, TokenizerRef};
use minijinja::{Environment, Error as JinjaError, ErrorKind, Value, context};
use serde_json::Value as Json;
use tokenizers::Tokenizer;

#[derive(Debug, thiserror::Error)]
pub enum PromptError {
    #[error("download {url}: {msg}")]
    Fetch { url: String, msg: String },
    #[error("tokenizer: {0}")]
    Tokenizer(String),
    #[error("chat template: {0}")]
    Template(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// A model's tokenizer plus its chat template.
#[derive(Clone)]
pub struct PromptCounter {
    tokenizer: Tokenizer,
    template: Option<String>,
    bos_token: String,
    eos_token: String,
}

/// Where a counter's files come from on the Hugging Face hub.
pub fn hub_files(repo: &str, revision: Option<&str>) -> (String, [&'static str; 3]) {
    let rev = revision.unwrap_or("main");
    (format!("https://huggingface.co/{repo}/resolve/{rev}"), ["tokenizer.json", "tokenizer_config.json", "chat_template.jinja"])
}

impl PromptCounter {
    /// Build from the contents of `tokenizer.json`, `tokenizer_config.json`
    /// and, for repos that keep the template separately, `chat_template.jinja`.
    pub fn from_bytes(tokenizer_json: &[u8], config_json: Option<&[u8]>, template_file: Option<&str>) -> Result<Self, PromptError> {
        let tokenizer = Tokenizer::from_bytes(tokenizer_json).map_err(|e| PromptError::Tokenizer(e.to_string()))?;
        let config: Json = match config_json {
            Some(b) => serde_json::from_slice(b).map_err(|e| PromptError::Tokenizer(format!("tokenizer_config.json: {e}")))?,
            None => Json::Null,
        };
        let template = config_template(&config).or_else(|| template_file.map(str::to_string));
        Ok(Self {
            tokenizer,
            template,
            bos_token: special(&config, "bos_token"),
            eos_token: special(&config, "eos_token"),
        })
    }

    /// Load from `dir`, downloading missing files from the hub first.
    pub async fn fetch(http: &reqwest::Client, repo: &str, revision: Option<&str>, cache: &Path) -> Result<Self, PromptError> {
        let dir = cache_dir(cache, repo, revision);
        tokio::fs::create_dir_all(&dir).await?;
        let (base, files) = hub_files(repo, revision);
        for (i, name) in files.iter().enumerate() {
            let path = dir.join(name);
            let missing = dir.join(format!("{name}.missing"));
            if path.exists() || missing.exists() {
                continue;
            }
            let url = format!("{base}/{name}");
            let fetch_err = |msg: String| PromptError::Fetch { url: url.clone(), msg };
            let r = http.get(&url).send().await.map_err(|e| fetch_err(e.to_string()))?;
            if r.status() == reqwest::StatusCode::NOT_FOUND && i > 0 {
                // Optional file: remember it is absent so we do not ask again.
                tokio::fs::write(&missing, b"").await?;
                continue;
            }
            if !r.status().is_success() {
                let hint = if matches!(r.status().as_u16(), 401 | 403) { " (gated repo; the mint should list an ungated copy)" } else { "" };
                return Err(fetch_err(format!("HTTP {}{hint}", r.status())));
            }
            let body = r.bytes().await.map_err(|e| fetch_err(e.to_string()))?;
            let tmp = dir.join(format!("{name}.part"));
            tokio::fs::write(&tmp, &body).await?;
            tokio::fs::rename(&tmp, &path).await?;
        }
        Self::load(&dir)
    }

    /// Load from a directory holding the files [`hub_files`] names.
    pub fn load(dir: &Path) -> Result<Self, PromptError> {
        let tok = std::fs::read(dir.join("tokenizer.json"))?;
        let cfg = std::fs::read(dir.join("tokenizer_config.json")).ok();
        let tmpl = std::fs::read_to_string(dir.join("chat_template.jinja")).ok();
        Self::from_bytes(&tok, cfg.as_deref(), tmpl.as_deref())
    }

    /// Use `template` instead of the one that ships with the tokenizer, e.g.
    /// the one a mint publishes in its offer.
    pub fn with_template(mut self, template: Option<String>) -> Self {
        if template.is_some() {
            self.template = template;
        }
        self
    }

    /// The chat template in use, if any.
    pub fn template(&self) -> Option<&str> {
        self.template.as_deref()
    }

    /// The prompt as the model will see it.
    pub fn render(&self, messages: &[ChatMessage]) -> Result<String, PromptError> {
        self.render_with(messages, true)
    }

    /// Render `messages`; `add_generation_prompt` false renders a finished
    /// conversation (e.g. a prompt plus the reply to it).
    pub fn render_with(&self, messages: &[ChatMessage], add_generation_prompt: bool) -> Result<String, PromptError> {
        let Some(template) = &self.template else {
            return Err(PromptError::Template("model has no chat template".into()));
        };
        let mut env = Environment::new();
        env.set_trim_blocks(true);
        env.set_lstrip_blocks(true);
        env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
        env.add_function("raise_exception", |msg: String| -> Result<Value, JinjaError> {
            Err(JinjaError::new(ErrorKind::InvalidOperation, msg))
        });
        env.add_function("strftime_now", |_fmt: String| -> String { String::new() });
        env.add_template("chat", template).map_err(|e| PromptError::Template(e.to_string()))?;
        let msgs: Vec<Value> = messages
            .iter()
            .map(|m| context! { role => role_name(m.role), content => m.content.clone() })
            .collect();
        env.get_template("chat")
            .and_then(|t| {
                t.render(context! {
                    messages => msgs,
                    add_generation_prompt => add_generation_prompt,
                    bos_token => self.bos_token.clone(),
                    eos_token => self.eos_token.clone(),
                })
            })
            .map_err(|e| PromptError::Template(e.to_string()))
    }

    /// Prompt tokens the server will count for `messages`.
    pub fn count(&self, messages: &[ChatMessage]) -> Result<u64, PromptError> {
        Ok(self.tokens(messages, true)?.len() as u64)
    }

    /// Token ids of `messages` rendered with the chat template.
    pub fn tokens(&self, messages: &[ChatMessage], add_generation_prompt: bool) -> Result<Vec<u32>, PromptError> {
        let text = self.render_with(messages, add_generation_prompt)?;
        let enc = self.tokenizer.encode(text, false).map_err(|e| PromptError::Tokenizer(e.to_string()))?;
        Ok(enc.get_ids().to_vec())
    }

    /// Tokens in plain text, without template or special tokens.
    pub fn count_text(&self, text: &str) -> Result<u64, PromptError> {
        let enc = self.tokenizer.encode(text, false).map_err(|e| PromptError::Tokenizer(e.to_string()))?;
        Ok(enc.len() as u64)
    }
}

/// A high count for when the tokenizer is unknown: half a token per byte of
/// content (real tokenizers average 3 to 5 bytes per token on prose; CJK is
/// about 3 bytes per character and token), plus room for each message's role
/// markers and the generation prompt.
pub fn estimate(messages: &[ChatMessage]) -> u64 {
    let bytes: usize = messages.iter().map(|m| m.content.len()).sum();
    (bytes as u64).div_ceil(2) + 8 * messages.len() as u64 + 16
}

/// The hub repo for an offer's tokenizer, if it has one.
pub fn hub_repo(t: &TokenizerRef) -> Option<(&str, Option<&str>)> {
    match t {
        TokenizerRef::HuggingFace { repo, revision } => Some((repo.as_str(), revision.as_deref())),
        _ => None,
    }
}

fn cache_dir(cache: &Path, repo: &str, revision: Option<&str>) -> PathBuf {
    let safe: String = repo.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect();
    cache.join(format!("{safe}@{}", revision.unwrap_or("main")))
}

fn role_name(r: Role) -> &'static str {
    match r {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

/// `chat_template` may be a string or a list of named templates.
fn config_template(config: &Json) -> Option<String> {
    match config.get("chat_template")? {
        Json::String(s) => Some(s.clone()),
        Json::Array(list) => list
            .iter()
            .find(|t| t.get("name").and_then(Json::as_str) == Some("default"))
            .or_else(|| list.first())
            .and_then(|t| t.get("template")?.as_str().map(str::to_string)),
        _ => None,
    }
}

/// Special tokens are either strings or `{ "content": ... }` objects.
fn special(config: &Json, key: &str) -> String {
    match config.get(key) {
        Some(Json::String(s)) => s.clone(),
        Some(Json::Object(o)) => o.get("content").and_then(Json::as_str).unwrap_or_default().to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny word-level tokenizer with `<s>` as a special token.
    const TOKENIZER: &str = r#"{
      "version": "1.0",
      "added_tokens": [{"id": 0, "content": "<s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}],
      "normalizer": null,
      "pre_tokenizer": {"type": "Whitespace"},
      "post_processor": null,
      "decoder": null,
      "model": {"type": "WordLevel", "vocab": {"<s>": 0, "<unk>": 1, "user": 2, "assistant": 3, ":": 4, "hi": 5, "there": 6}, "unk_token": "<unk>"}
    }"#;

    const CONFIG: &str = r#"{
      "bos_token": {"content": "<s>"},
      "eos_token": "</s>",
      "chat_template": "{{ bos_token }}{% for m in messages %}{{ m['role'] }}: {{ m['content'] | trim }}\n{% endfor %}{% if add_generation_prompt %}assistant:{% endif %}"
    }"#;

    fn msgs(text: &str) -> Vec<ChatMessage> {
        vec![ChatMessage { role: Role::User, content: text.into() }]
    }

    #[test]
    fn renders_template_and_counts_bos_once() {
        let c = PromptCounter::from_bytes(TOKENIZER.as_bytes(), Some(CONFIG.as_bytes()), None).unwrap();
        assert_eq!(c.render(&msgs(" hi there ")).unwrap(), "<s>user: hi there\nassistant:");
        // <s> user : hi there assistant :
        assert_eq!(c.count(&msgs("hi there")).unwrap(), 7);
    }

    #[test]
    fn template_can_come_from_its_own_file() {
        let cfg = r#"{"bos_token": "<s>"}"#;
        let c = PromptCounter::from_bytes(TOKENIZER.as_bytes(), Some(cfg.as_bytes()), Some("{{ bos_token }}{{ messages[0].content }}")).unwrap();
        assert_eq!(c.count(&msgs("hi")).unwrap(), 2);
    }

    #[test]
    fn raise_exception_is_an_error() {
        let cfg = r#"{"chat_template": "{{ raise_exception('no system role') }}"}"#;
        let c = PromptCounter::from_bytes(TOKENIZER.as_bytes(), Some(cfg.as_bytes()), None).unwrap();
        assert!(c.count(&msgs("hi")).unwrap_err().to_string().contains("no system role"));
    }

    #[test]
    fn estimate_is_generous() {
        // 40 bytes of prose is ~10 real tokens; the estimate pays for 44.
        assert_eq!(estimate(&msgs("What does a Cashu mint do with my token?")), 20 + 8 + 16);
    }
}
