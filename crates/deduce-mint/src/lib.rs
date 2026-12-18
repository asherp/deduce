//! Provider node for deduce.
//!
//! A node is a Cashu mint for its own inference tokens. It sells input and
//! output units per model, redeems them for one chat request, proxies that
//! request upstream from its own account, and returns unused output as
//! blinded change. There is no settlement with other mints.

pub mod config;
pub mod ledger;
pub mod node;
pub mod offline;
pub mod phone;
pub mod pricing;
pub mod treasury;
pub mod upstream;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use deduce_billing::{Biller, PrefixLog};
use deduce_protocol::accounting::{self, AccountingError};
use deduce_protocol::{
    API_PREFIX, Bill, BuyRequest, BuyResponse, CountedBy, Direction, MintInfo, ModelId, RedeemRequest, RedeemResponse,
    units_for_msat,
};
use thiserror::Error;

use crate::config::MintConfig;
use crate::ledger::{Ledger, LedgerError};
use crate::treasury::{Treasury, TreasuryError};
use crate::upstream::Upstream;

pub struct AppState {
    pub config: MintConfig,
    pub ledger: Arc<dyn Ledger>,
    pub upstream: Arc<dyn Upstream>,
    pub treasury: Arc<dyn Treasury>,
    /// Prompt counters for models the mint counts itself.
    pub billers: HashMap<ModelId, Biller>,
    /// Prefixes served per model, for the cache rule. Shared by all users.
    pub prefix_logs: Mutex<HashMap<ModelId, PrefixLog>>,
}

impl AppState {
    pub fn new(
        config: MintConfig,
        ledger: Arc<dyn Ledger>,
        upstream: Arc<dyn Upstream>,
        treasury: Arc<dyn Treasury>,
        billers: HashMap<ModelId, Biller>,
    ) -> Self {
        Self { config, ledger, upstream, treasury, billers, prefix_logs: Mutex::default() }
    }

    /// The info document, with the chat template each counted model is
    /// rendered with, so wallets count the same way.
    pub fn info(&self) -> MintInfo {
        let mut info = self.config.info();
        for o in &mut info.offers {
            if let Some(b) = self.billers.get(&o.model) {
                o.chat_template = b.counter().template().map(str::to_string);
            }
        }
        info
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Debug, Error)]
pub enum RedeemError {
    #[error("model not offered")]
    UnknownModel,
    #[error("max_tokens {0} above this mint's limit {1}")]
    MaxTokens(u32, u32),
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    #[error(transparent)]
    Accounting(#[from] AccountingError),
    #[error("cannot count prompt: {0}")]
    Prompt(String),
    #[error("upstream error: {0}")]
    Upstream(String),
    #[error(transparent)]
    Treasury(#[from] TreasuryError),
    #[error("payment worth {paid_msat} msat buys no tokens at {msat_per_mtok} msat per million")]
    TooSmall { paid_msat: u64, msat_per_mtok: u64 },
}

impl RedeemError {
    fn status(&self) -> StatusCode {
        match self {
            RedeemError::UnknownModel => StatusCode::NOT_FOUND,
            RedeemError::MaxTokens(..) | RedeemError::Prompt(_) => StatusCode::BAD_REQUEST,
            RedeemError::Ledger(_) | RedeemError::Accounting(_) => StatusCode::PAYMENT_REQUIRED,
            RedeemError::Upstream(_) | RedeemError::Treasury(TreasuryError::Redeem(_)) => StatusCode::BAD_GATEWAY,
            RedeemError::Treasury(_) | RedeemError::TooSmall { .. } => StatusCode::PAYMENT_REQUIRED,
        }
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route(&format!("{API_PREFIX}/info"), get(info))
        .route(&format!("{API_PREFIX}/chat"), post(chat))
        .route(&format!("{API_PREFIX}/buy"), post(buy_handler))
        .with_state(state)
}

async fn info(State(s): State<Arc<AppState>>) -> Json<MintInfo> {
    Json(s.info())
}

async fn chat(
    State(s): State<Arc<AppState>>,
    Json(req): Json<RedeemRequest>,
) -> Result<Json<RedeemResponse>, (StatusCode, String)> {
    redeem(&s, req).await.map(Json).map_err(|e| (e.status(), e.to_string()))
}

async fn buy_handler(
    State(s): State<Arc<AppState>>,
    Json(req): Json<BuyRequest>,
) -> Result<Json<BuyResponse>, (StatusCode, String)> {
    buy(&s, req).await.map(Json).map_err(|e| (e.status(), e.to_string()))
}

/// Sell inference units for ecash from an accepted mint. Everything that
/// can be checked is checked before the payment is redeemed, so a bad
/// request does not cost the buyer.
pub async fn buy(s: &AppState, req: BuyRequest) -> Result<BuyResponse, RedeemError> {
    let m = s.config.model(&req.model).ok_or(RedeemError::UnknownModel)?;
    let price = m.terms(req.direction).msat_per_mtok;
    let unit = req.direction.unit_for(&m.model);

    let max_msat = s.treasury.quote_msat(&req.payment_token)?;
    let max_units = units_for_msat(max_msat, price);
    if max_units == 0 {
        return Err(RedeemError::TooSmall { paid_msat: max_msat, msat_per_mtok: price });
    }
    s.ledger.check_outputs(&unit, max_units, &req.outputs)?;

    let paid_msat = s.treasury.receive(&req.payment_token).await?;
    let units = units_for_msat(paid_msat, price);
    let signatures = s.ledger.sign_change(&unit, units, &req.outputs).await?;
    tracing::info!(model = %m.model, ?req.direction, units, paid_msat, "sold inference units");
    Ok(BuyResponse { units, paid_msat, signatures })
}

/// Pay, proxy, settle.
///
/// Where the mint counts prompts itself (a public tokenizer), the bill is
/// fixed before the upstream call by the shared rule in `deduce-billing`:
/// the prompt's tokens, minus the cached prefix at the published rate. An
/// underpaid prompt is refused before anything is spent. Otherwise input is
/// billed from the upstream's usage report (the mint's accounting is
/// trusted, per the design). Either way, unused input and output come back
/// as change.
pub async fn redeem(s: &AppState, req: RedeemRequest) -> Result<RedeemResponse, RedeemError> {
    let m = s.config.model(&req.model).ok_or(RedeemError::UnknownModel)?;
    if req.max_tokens > m.max_output_tokens {
        return Err(RedeemError::MaxTokens(req.max_tokens, m.max_output_tokens));
    }
    let in_unit = Direction::Input.unit_for(&m.model);
    let out_unit = Direction::Output.unit_for(&m.model);

    // The request's time for the cache rule is when it arrived.
    let now = unix_now();
    let biller = s.billers.get(&m.model);
    let prepared = match biller {
        Some(b) => Some(b.prepare(&req.messages).map_err(|e| RedeemError::Prompt(e.to_string()))?),
        None => None,
    };
    let cached = match (biller, &prepared) {
        (Some(b), Some(p)) => {
            let logs = s.prefix_logs.lock().expect("prefix log lock");
            logs.get(&m.model).map_or(0, |log| b.cached(log, p, now, 0))
        }
        _ => 0,
    };

    let input = s.ledger.reserve(&req.input_token, &in_unit).await?;
    let output = match s.ledger.reserve(&req.output_token, &out_unit).await {
        Ok(r) => r,
        Err(e) => {
            s.ledger.release(&input).await?;
            return Err(e.into());
        }
    };
    let release_both = async || -> Result<(), LedgerError> {
        s.ledger.release(&input).await?;
        s.ledger.release(&output).await
    };

    // Output cap, and input where it is known up front, must be paid in
    // full before calling upstream.
    let upfront = accounting::check_output_cap(req.max_tokens, output.value).and_then(|()| match (biller, &prepared) {
        (Some(b), Some(p)) => accounting::settle_input(input.value, b.bill(p, cached, 0).input_units).map(|_| ()),
        _ => Ok(()),
    });
    if let Err(e) = upfront {
        release_both().await?;
        return Err(e.into());
    }

    let (content, usage) = match s.upstream.chat(&m.upstream_model, &req.messages, req.max_tokens).await {
        Ok(r) => r,
        Err(e) => {
            release_both().await?;
            return Err(RedeemError::Upstream(e));
        }
    };

    // The upstream call is already paid for, so tokens are kept even if the
    // client underpaid input; the answer is withheld.
    s.ledger.commit(&input).await?;
    s.ledger.commit(&output).await?;
    let out = accounting::settle_output(output.value, usage.output_tokens, req.max_tokens)?;
    let bill = match (biller, &prepared) {
        (Some(b), Some(p)) => {
            if usage.input_tokens != p.prompt_tokens {
                tracing::warn!(model = %m.model, ours = p.prompt_tokens, upstream = usage.input_tokens, "prompt count differs from upstream; billing ours");
            }
            let served = b.served(&req.messages, p, &content);
            if let Some(rules) = b.rules() {
                let mut logs = s.prefix_logs.lock().expect("prefix log lock");
                let log = logs.entry(m.model.clone()).or_default();
                log.record(&served, now);
                if log.len() > 100_000 {
                    log.prune(now, rules.ttl_secs);
                }
            }
            b.bill(p, cached, out.spent)
        }
        _ => Bill {
            prompt_tokens: usage.input_tokens,
            cached_tokens: 0,
            input_units: usage.input_tokens,
            output_units: out.spent,
            counted_by: CountedBy::Upstream,
        },
    };
    let inp = accounting::settle_input(input.value, bill.input_units)?;

    // A client that sends no blank input outputs forgoes input change.
    let (inp_change, input_change) = if req.input_change_outputs.is_empty() {
        (0, Vec::new())
    } else {
        (inp.change, s.ledger.sign_change(&in_unit, inp.change, &req.input_change_outputs).await?)
    };
    let change = s.ledger.sign_change(&out_unit, out.change, &req.change_outputs).await?;
    Ok(RedeemResponse {
        content,
        usage,
        bill,
        change_amount: out.change,
        change,
        input_change_amount: inp_change,
        input_change,
    })
}
