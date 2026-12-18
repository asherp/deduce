//! Local inference: a model on the phone splits each question into
//! fragments, the wallet pays for and sends them, and the model stitches
//! the answers (see `deduce_client::split`).
//!
//! The records are always built so the app's screens can show them; the
//! model itself ([`LocalEngine`]) needs the `local` feature (llama.cpp).

#[derive(Debug, Clone, uniffi::Record)]
pub struct SentFragment {
    /// As the planner wrote it, scrubbed: what the mint saw, if it was sent.
    pub text: String,
    /// `bland`, `specific` or `local_only`.
    pub sensitivity: String,
    /// Answered by the model on the phone; never sent.
    pub on_phone: bool,
    pub answer: Option<String>,
    /// The mint's reply and bill, for fragments sent to it.
    pub reply: Option<crate::ChatReply>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct SplitReply {
    /// The answer the phone's model wrote, with real names put back.
    pub content: String,
    /// In send order.
    pub fragments: Vec<SentFragment>,
    pub plan_ms: u64,
    pub stitch_ms: u64,
    /// Totals over the fragments sent to the mint.
    pub billed_input: u64,
    pub billed_output: u64,
    pub cost_msat: u64,
    pub problems: Vec<String>,
}

/// Is the library built with a model runtime? False means the app must not
/// offer local inference.
#[uniffi::export]
pub fn local_inference_available() -> bool {
    cfg!(feature = "local")
}

#[cfg(feature = "local")]
pub use engine::LocalEngine;
#[cfg(feature = "local")]
pub(crate) use engine::Serial;

#[cfg(feature = "local")]
mod engine {
    use std::sync::{Arc, Mutex};

    use deduce_client::deduce_protocol::ModelId;
    use deduce_client::SplitOptions;
    use deduce_core::LocalModel;
    use deduce_core::llama::LlamaLocalModel;

    use super::{SentFragment, SplitReply};
    use crate::{DeduceError, DeduceWallet, chat_reply};

    /// One request at a time: a phone has room for one model's working memory.
    pub(crate) struct Serial(Mutex<LlamaLocalModel>);

    impl Serial {
        pub(crate) fn with<T>(&self, f: impl FnOnce(&LlamaLocalModel) -> T) -> Result<T, String> {
            let m = self.0.lock().map_err(|_| "local model poisoned".to_string())?;
            Ok(f(&m))
        }
    }

    impl LocalModel for Serial {
        fn complete(&self, prompt: &str, max_tokens: u32) -> Result<String, String> {
            self.with(|m| m.complete(prompt, max_tokens))?
        }
        fn complete_with_grammar(&self, prompt: &str, max_tokens: u32, grammar: &str) -> Result<String, String> {
            self.with(|m| m.complete_with_grammar(prompt, max_tokens, grammar))?
        }
    }

    /// A GGUF model loaded on the phone. Loading maps the file and takes a
    /// few seconds; keep one and reuse it. `close()` frees it.
    #[derive(uniffi::Object)]
    pub struct LocalEngine {
        pub(crate) model: Arc<Serial>,
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl LocalEngine {
        /// Load the model at `path` with a context of `n_ctx` tokens.
        #[uniffi::constructor]
        pub async fn load(path: String, n_ctx: u32) -> Result<Arc<Self>, DeduceError> {
            let m = tokio::task::spawn_blocking(move || LlamaLocalModel::load(&path, n_ctx))
                .await
                .map_err(|e| DeduceError::Failed(e.to_string()))?
                .map_err(|e| DeduceError::Failed(format!("loading the local model: {e}")))?;
            Ok(Arc::new(Self { model: Arc::new(Serial(Mutex::new(m))) }))
        }
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl DeduceWallet {
        /// Split `prompt` with `engine`, pay for and send the fragments to
        /// `model` at this mint, and stitch the answers on the phone.
        /// `trust_specific` sends fragments the planner marks specific to
        /// the mint; otherwise the phone answers them.
        pub async fn ask_split(
            &self,
            engine: Arc<LocalEngine>,
            model: String,
            prompt: String,
            max_tokens: Option<u32>,
            trust_specific: bool,
        ) -> Result<SplitReply, DeduceError> {
            let model = ModelId::new(model);
            let opts = SplitOptions { max_tokens, trust_specific, ..Default::default() };
            let r = self.inner.ask_split(engine.model.clone(), &model, &prompt, opts).await?;
            let info = self.inner.info().await?;
            let offer = info.offer(&model);
            let (mut billed_input, mut billed_output, mut cost_msat, mut problems) = (0, 0, 0, Vec::new());
            let fragments = r
                .fragments
                .into_iter()
                .map(|f| {
                    let reply = f.reply.map(|rep| {
                        let cost = offer.map(|o| deduce_billing::cost_msat(&rep.bill, o)).unwrap_or(0);
                        billed_input += rep.bill.input_units;
                        billed_output += rep.bill.output_units;
                        cost_msat += cost;
                        problems.extend(rep.problems.iter().cloned());
                        chat_reply(rep, cost)
                    });
                    SentFragment {
                        text: f.text,
                        sensitivity: match f.sensitivity {
                            deduce_core::Sensitivity::Bland => "bland",
                            deduce_core::Sensitivity::Specific => "specific",
                            deduce_core::Sensitivity::LocalOnly => "local_only",
                        }
                        .into(),
                        on_phone: f.on_phone,
                        answer: f.answer,
                        reply,
                        error: f.error,
                    }
                })
                .collect();
            Ok(SplitReply {
                content: r.content,
                fragments,
                plan_ms: r.plan_ms,
                stitch_ms: r.stitch_ms,
                billed_input,
                billed_output,
                cost_msat,
                problems,
            })
        }
    }
}
