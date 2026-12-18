//! [`LocalModel`] backed by llama.cpp, loading a GGUF file
//! (e.g. Gemma 3 4B or Qwen3 4B, Q4_K_M).

use std::num::NonZeroU32;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;

use crate::planner::LocalModel;

/// llama.cpp can be initialized once per process, so every model shares
/// one backend. This lets a planner and a stranger model (or several tests)
/// run in the same process.
fn backend() -> Result<&'static LlamaBackend, String> {
    static BACKEND: OnceLock<LlamaBackend> = OnceLock::new();
    static INIT: Mutex<()> = Mutex::new(());
    if let Some(b) = BACKEND.get() {
        return Ok(b);
    }
    let _guard = INIT.lock().map_err(|e| e.to_string())?;
    if let Some(b) = BACKEND.get() {
        return Ok(b);
    }
    let mut b = LlamaBackend::init().map_err(|e| e.to_string())?;
    b.void_logs();
    Ok(BACKEND.get_or_init(|| b))
}

pub struct LlamaLocalModel {
    backend: &'static LlamaBackend,
    model: LlamaModel,
    n_ctx: u32,
}

impl LlamaLocalModel {
    pub fn load(path: impl AsRef<Path>, n_ctx: u32) -> Result<Self, String> {
        let backend = backend()?;
        let model = LlamaModel::load_from_file(backend, path, &LlamaModelParams::default())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            backend,
            model,
            n_ctx,
        })
    }

    /// Render a chat with this model's own template, with the generation
    /// prompt, as an OpenAI-compatible server would.
    fn render_chat(&self, messages: &[deduce_protocol::ChatMessage]) -> Result<String, String> {
        let tmpl = self.model.chat_template(None).map_err(|e| e.to_string())?;
        let msgs = messages
            .iter()
            .map(|m| {
                let role = match m.role {
                    deduce_protocol::Role::System => "system",
                    deduce_protocol::Role::User => "user",
                    deduce_protocol::Role::Assistant => "assistant",
                };
                LlamaChatMessage::new(role.into(), m.content.clone()).map_err(|e| e.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.model.apply_chat_template(&tmpl, &msgs, true).map_err(|e| e.to_string())
    }

    /// Prompt tokens for a chat request, counted with this model's own
    /// tokenizer after applying its chat template (with the generation
    /// prompt), the way an OpenAI-compatible server bills `prompt_tokens`.
    pub fn count_chat_tokens(&self, messages: &[deduce_protocol::ChatMessage]) -> Result<usize, String> {
        Ok(self.prompt_tokens(&self.render_chat(messages)?).len())
    }

    /// Answer a chat, as a model server would: returns the reply and its
    /// usage (prompt tokens as billed, completion tokens generated).
    pub fn chat(
        &self,
        messages: &[deduce_protocol::ChatMessage],
        max_tokens: u32,
    ) -> Result<(String, deduce_protocol::Usage), String> {
        let tokens = self.prompt_tokens(&self.render_chat(messages)?);
        let (text, generated) = self.generate_tokens(&tokens, max_tokens, None)?;
        Ok((text, deduce_protocol::Usage { input_tokens: tokens.len() as u64, output_tokens: generated as u64 }))
    }

    /// Tokenize a templated prompt the way llama.cpp's own server does:
    /// add BOS if the model wants one and the template did not already put
    /// it there. llama.cpp's built-in templates (used by
    /// `apply_chat_template`) leave BOS to the tokenizer, so without this a
    /// Gemma prompt is one token short and runs without its BOS.
    fn prompt_tokens(&self, text: &str) -> Vec<llama_cpp_2::token::LlamaToken> {
        let vocab = self.model.vocab();
        let mut tokens = vocab.tokenize(text.as_bytes(), true, true);
        let bos = vocab.bos();
        if tokens.len() >= 2 && tokens[0] == bos && tokens[1] == bos {
            tokens.remove(0);
        }
        tokens
    }

    /// Tokens in plain text (no template, no BOS), e.g. a completion.
    pub fn count_tokens(&self, text: &str) -> usize {
        self.model.vocab().tokenize(text.as_bytes(), false, false).len()
    }

    /// Wrap a user prompt in the model's own chat template.
    fn templated(&self, prompt: &str) -> Result<String, String> {
        let tmpl = self.model.chat_template(None).map_err(|e| e.to_string())?;
        let msg = LlamaChatMessage::new("user".into(), prompt.into()).map_err(|e| e.to_string())?;
        self.model
            .apply_chat_template(&tmpl, &[msg], true)
            .map_err(|e| e.to_string())
    }
}

impl LocalModel for LlamaLocalModel {
    fn complete(&self, prompt: &str, max_tokens: u32) -> Result<String, String> {
        self.generate(prompt, max_tokens, None)
    }

    fn complete_with_grammar(
        &self,
        prompt: &str,
        max_tokens: u32,
        grammar: &str,
    ) -> Result<String, String> {
        self.generate(prompt, max_tokens, Some(grammar))
    }
}

impl LlamaLocalModel {
    fn generate(
        &self,
        prompt: &str,
        max_tokens: u32,
        grammar: Option<&str>,
    ) -> Result<String, String> {
        let tokens = self.prompt_tokens(&self.templated(prompt)?);
        Ok(self.generate_tokens(&tokens, max_tokens, grammar)?.0)
    }

    /// Generate from prompt tokens. Returns the text and how many tokens
    /// were generated (end-of-generation not counted).
    fn generate_tokens(
        &self,
        tokens: &[llama_cpp_2::token::LlamaToken],
        max_tokens: u32,
        grammar: Option<&str>,
    ) -> Result<(String, usize), String> {
        let params = LlamaContextParams::default().with_n_ctx(NonZeroU32::new(self.n_ctx));
        let mut ctx = self
            .model
            .new_context(self.backend, params)
            .map_err(|e| e.to_string())?;
        let vocab = self.model.vocab();

        if tokens.len() + max_tokens as usize > self.n_ctx as usize {
            return Err(format!(
                "prompt of {} tokens plus {max_tokens} output exceeds context",
                tokens.len()
            ));
        }
        let mut batch = LlamaBatch::new(self.n_ctx as usize, 1);
        batch
            .add_sequence(tokens, 0, false)
            .map_err(|e| e.to_string())?;
        ctx.decode(&mut batch).map_err(|e| e.to_string())?;

        // Greedy keeps JSON plans deterministic.
        let mut sampler = match grammar {
            Some(g) => LlamaSampler::chain_simple([
                LlamaSampler::grammar(&self.model, g, "root").map_err(|e| e.to_string())?,
                LlamaSampler::greedy(),
            ]),
            None => LlamaSampler::greedy(),
        };
        let mut out = Vec::new();
        let mut pos = tokens.len() as i32;
        for _ in 0..max_tokens {
            // `sample` also accepts the token into the sampler state.
            let tok = sampler.sample(&ctx, batch.n_tokens() - 1);
            if vocab.is_eog(tok) {
                break;
            }
            out.push(tok);
            batch.clear();
            batch.add(tok, pos, &[0], true).map_err(|e| e.to_string())?;
            pos += 1;
            ctx.decode(&mut batch).map_err(|e| e.to_string())?;
        }
        let text = String::from_utf8(vocab.detokenize(&out, true, false)).map_err(|e| e.to_string())?;
        Ok((text, out.len()))
    }
}
