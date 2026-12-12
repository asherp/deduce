//! Provider node for deduce.
//!
//! A node is a Cashu mint for its own inference tokens. It sells input and
//! output units per model, redeems them for one chat request, proxies that
//! request upstream from its own account, and returns unused output as
//! blinded change. There is no settlement with other mints.

pub mod config;
pub mod ledger;
pub mod node;
pub mod pricing;
pub mod treasury;
pub mod upstream;

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use deduce_protocol::accounting::{self, AccountingError};
use deduce_protocol::{
    API_PREFIX, BuyRequest, BuyResponse, Direction, MintInfo, RedeemRequest, RedeemResponse, units_for_msat,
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
    #[error("upstream error: {0}")]
    Upstream(String),
    #[error(transparent)]
    Treasury(#[from] TreasuryError),
    #[error("payment worth {paid_msat} msat buys no units at {price_msat} msat per unit")]
    TooSmall { paid_msat: u64, price_msat: u64 },
}

impl RedeemError {
    fn status(&self) -> StatusCode {
        match self {
            RedeemError::UnknownModel => StatusCode::NOT_FOUND,
            RedeemError::MaxTokens(..) => StatusCode::BAD_REQUEST,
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
    Json(s.config.info())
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
    let price_msat = m.terms(req.direction).price_msat;
    let unit = req.direction.unit_for(&m.model);

    let max_msat = s.treasury.quote_msat(&req.payment_token)?;
    let max_units = units_for_msat(max_msat, price_msat);
    if max_units == 0 {
        return Err(RedeemError::TooSmall { paid_msat: max_msat, price_msat });
    }
    s.ledger.check_outputs(&unit, max_units, &req.outputs)?;

    let paid_msat = s.treasury.receive(&req.payment_token).await?;
    let units = units_for_msat(paid_msat, price_msat);
    let signatures = s.ledger.sign_change(&unit, units, &req.outputs).await?;
    tracing::info!(model = %m.model, ?req.direction, units, paid_msat, "sold inference units");
    Ok(BuyResponse { units, paid_msat, signatures })
}

/// Pay, proxy, settle. Input is checked against the upstream usage report
/// (the mint's accounting is trusted, per the design); a pre-call count with
/// the model's tokenizer can be added where one is public.
pub async fn redeem(s: &AppState, req: RedeemRequest) -> Result<RedeemResponse, RedeemError> {
    let m = s.config.model(&req.model).ok_or(RedeemError::UnknownModel)?;
    if req.max_tokens > m.max_output_tokens {
        return Err(RedeemError::MaxTokens(req.max_tokens, m.max_output_tokens));
    }
    let in_unit = Direction::Input.unit_for(&m.model);
    let out_unit = Direction::Output.unit_for(&m.model);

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

    // Output cap must be paid in full before calling upstream.
    let needed = accounting::units_for(u64::from(req.max_tokens), m.output.tokens_per_unit)?;
    if output.value < needed {
        release_both().await?;
        return Err(AccountingError::OutputUnderpaid { max_tokens: req.max_tokens, needed, paid: output.value }.into());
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
    accounting::check_payment(
        usage.input_tokens,
        input.value,
        m.input.tokens_per_unit,
        req.max_tokens,
        output.value,
        m.output.tokens_per_unit,
    )?;
    let settled = accounting::settle_output(output.value, m.output.tokens_per_unit, usage.output_tokens, req.max_tokens)?;
    let change = if settled.change > 0 {
        s.ledger.sign_change(&out_unit, settled.change, &req.change_outputs).await?
    } else {
        Vec::new()
    };
    Ok(RedeemResponse { content, usage, change_amount: settled.change, change })
}

