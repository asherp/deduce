//! Asking through a model on the phone: split, send, stitch.
//!
//! [`Client::ask_split`] runs the design doc's pipeline with one mint:
//!
//! 1. The local model splits the question into fragments and the scrubber
//!    swaps names and specifics for placeholders (`deduce_core::planner`).
//!    The placeholder map never leaves the phone.
//! 2. Fragments the planner marks `local_only`, and `specific` ones unless
//!    the user trusts the mint with them, are answered by the local model.
//! 3. The rest are routed (`deduce_core::route`: shuffled order, random
//!    delay before each) and each is paid for and sent as its own request,
//!    with its own blinded units, so the mint sees unrelated questions.
//! 4. The local model maps placeholders back and writes the answer.
//!
//! With one mint every fragment reaches the same operator, who can still
//! line them up by timing; `route` already spreads fragments over
//! operators once the wallet knows more than one mint.

use std::sync::Arc;
use std::time::{Duration, Instant};

use deduce_core::route::{Assignment, KnownMint, RoutePolicy, route};
use deduce_core::{Fragment, LocalModel, Plan, Planner, Sensitivity};
use deduce_protocol::{Direction, ModelId};

use crate::{Client, ClientError, Reply, Result};

/// How a split request is sent.
#[derive(Debug, Clone)]
pub struct SplitOptions {
    /// Output cap per fragment. The planner's own cap is used if lower.
    pub max_tokens: Option<u32>,
    /// Send `specific` fragments (scrubbed, but still carrying something
    /// real) to the mint. If false they are answered on the phone.
    pub trust_specific: bool,
    /// Upper bound on the random wait before each fragment is sent.
    pub max_jitter: Duration,
}

impl Default for SplitOptions {
    fn default() -> Self {
        Self { max_tokens: None, trust_specific: false, max_jitter: Duration::from_secs(2) }
    }
}

/// What happened to one fragment.
#[derive(Debug, Clone)]
pub struct SentFragment {
    pub index: usize,
    /// The text as it left the planner: scrubbed, with placeholders.
    pub text: String,
    pub sensitivity: Sensitivity,
    /// Answered by the local model; never sent.
    pub on_phone: bool,
    /// The answer, with placeholders still in it if it came from the mint.
    pub answer: Option<String>,
    /// The mint's reply and bill, for fragments sent to it.
    pub reply: Option<Reply>,
    /// Why this fragment got no answer (the rest still count).
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SplitReply {
    /// The local model's final answer, with real names restored.
    pub content: String,
    /// In send order, which is unrelated to fragment order.
    pub fragments: Vec<SentFragment>,
    pub plan_ms: u64,
    pub stitch_ms: u64,
}

fn local_err(what: &str, e: impl std::fmt::Display) -> ClientError {
    ClientError::Local(format!("{what}: {e}"))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| local_err("local model task", e))
}

impl Client {
    /// Split `query` on the phone with `local`, pay for and send each
    /// fragment to this mint's `model` as its own request, and stitch the
    /// answers on the phone. Checks the balance for every fragment before
    /// sending any. A fragment that fails is reported and left out of the
    /// answer; if none was answered, the whole request fails.
    pub async fn ask_split<M>(&self, local: Arc<M>, model: &ModelId, query: &str, opts: SplitOptions) -> Result<SplitReply>
    where
        M: LocalModel + Send + Sync + 'static,
    {
        let info = self.info().await?;
        let offer = info.offer(model).cloned().ok_or_else(|| ClientError::NoOffer(model.to_string()))?;
        let cap_limit = opts.max_tokens.unwrap_or(crate::DEFAULT_MAX_TOKENS).min(offer.max_output_tokens);

        // 1. Plan and scrub.
        let started = Instant::now();
        let planner = Arc::new(Planner::new(local.clone()));
        let (planner, plan) = {
            let q = query.to_owned();
            let p = planner.clone();
            let plan = blocking(move || p.plan(&q)).await?.map_err(|e| local_err("local planner", e))?;
            (planner, plan)
        };
        let plan_ms = started.elapsed().as_millis() as u64;

        let on_phone = |f: &Fragment| match f.sensitivity {
            Sensitivity::LocalOnly => true,
            Sensitivity::Specific => !opts.trust_specific,
            Sensitivity::Bland => false,
        };
        let remote: Vec<Fragment> = plan
            .fragments
            .iter()
            .filter(|f| !on_phone(f))
            .map(|f| Fragment { max_tokens: f.max_tokens.min(cap_limit).max(1), ..f.clone() })
            .collect();

        // 2. Check the whole bill before spending anything.
        let mut need_in = 0u64;
        let mut need_out = 0u64;
        for f in &remote {
            need_in += self.count_prompt(model, &Client::messages(None, &f.text)).await?.tokens;
            need_out += u64::from(f.max_tokens);
        }
        if !remote.is_empty() {
            let acct = self.account(model).await?;
            let (have_in, have_out) = (acct.balance(Direction::Input).await?, acct.balance(Direction::Output).await?);
            if have_in < need_in || have_out < need_out {
                return Err(ClientError::Invalid(format!(
                    "split into {} fragments for the mint: needs {need_in} {model} input and {need_out} output units, wallet has {have_in} and {have_out}",
                    remote.len()
                )));
            }
        }

        // 3. Route (shuffled, jittered) and send.
        let mint = KnownMint { url: self.mint_url.clone(), info: info.clone(), trusted: true };
        let policy = RoutePolicy { model: model.clone(), max_jitter: opts.max_jitter, allow_operator_reuse: true };
        let routed = route(&remote, std::slice::from_ref(&mint), &policy, &mut rand::rng()).map_err(|e| ClientError::Invalid(e.to_string()))?;

        let mut sent = Vec::with_capacity(plan.fragments.len());
        for r in routed {
            let f = remote.iter().find(|f| f.index == r.fragment_index).expect("routed fragment");
            let Assignment::Remote { delay, .. } = r.assignment else { continue };
            tokio::time::sleep(delay).await;
            let (reply, error) = match self.ask(model, Client::messages(None, &f.text), Some(f.max_tokens), None).await {
                Ok(r) => (Some(r), None),
                Err(e) => (None, Some(e.to_string())),
            };
            let answer = reply.as_ref().map(|r| r.content.clone());
            sent.push(SentFragment { index: f.index, text: f.text.clone(), sensitivity: f.sensitivity, on_phone: false, answer, reply, error });
        }

        // Fragments that stay here are answered with the real text restored.
        for f in plan.fragments.iter().filter(|f| on_phone(f)) {
            let text = plan.map.restore(&f.text);
            let cap = f.max_tokens.min(cap_limit).max(1);
            let m = local.clone();
            let out = blocking(move || m.complete(&text, cap)).await?;
            let (error, answer) = match out {
                Ok(a) => (None, Some(a)),
                Err(e) => (Some(format!("local model: {e}")), None),
            };
            sent.push(SentFragment {
                index: f.index,
                text: f.text.clone(),
                sensitivity: f.sensitivity,
                on_phone: true,
                answer: answer.map(|a| deduce_core::planner::strip_think(&a).trim().to_owned()),
                reply: None,
                error,
            });
        }

        let answers: Vec<(usize, String)> =
            sent.iter().filter_map(|s| s.answer.as_ref().map(|a| (s.index, a.clone()))).collect();
        if answers.is_empty() {
            let why: Vec<String> = sent.iter().filter_map(|s| s.error.clone()).collect();
            return Err(ClientError::Invalid(format!("no fragment was answered: {}", why.join("; "))));
        }

        // 4. Stitch on the phone.
        let started = Instant::now();
        let q = query.to_owned();
        let content = blocking(move || {
            let plan: Plan = plan;
            planner.stitch(&q, &plan, &answers)
        })
        .await?
        .map_err(|e| local_err("local stitcher", e))?;
        Ok(SplitReply { content, fragments: sent, plan_ms, stitch_ms: started.elapsed().as_millis() as u64 })
    }
}
