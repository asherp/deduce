//! The mint's ecash side: checking and spending tokens, signing change.
//!
//! The production ledger wraps `cdk::mint::Mint` with two keysets per
//! model (one per unit). It is not written yet; `UnverifiedDevLedger` lets
//! the proxy path run end to end in development and must never be exposed.

use std::str::FromStr;

use async_trait::async_trait;
use deduce_protocol::cashu::nuts::Token;
use deduce_protocol::{BlindSignature, BlindedMessage, CurrencyUnit};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LedgerError {
    #[error("token could not be decoded: {0}")]
    Decode(String),
    #[error("token unit {got:?} does not match expected {expected}")]
    WrongUnit { got: Option<String>, expected: String },
    #[error("token already spent or invalid")]
    Rejected,
    #[error("not enough blinded outputs for {0} units of change")]
    NotEnoughOutputs(u64),
}

/// Proofs held pending for one request.
#[derive(Debug, Clone)]
pub struct Reservation {
    pub value: u64,
    /// Ledger-specific handle, e.g. the proofs' Y values.
    pub handle: String,
}

#[async_trait]
pub trait Ledger: Send + Sync {
    /// Verify a token and mark its proofs pending so it cannot be spent
    /// twice while the upstream call runs. Returns the value in `unit`.
    async fn reserve(&self, token: &str, unit: &CurrencyUnit) -> Result<Reservation, LedgerError>;

    /// Mark reserved proofs spent.
    async fn commit(&self, r: &Reservation) -> Result<(), LedgerError>;

    /// Return reserved proofs to unspent (e.g. the upstream call failed).
    async fn release(&self, r: &Reservation) -> Result<(), LedgerError>;

    /// Sign `amount` units of change in `unit` using the client's outputs.
    async fn sign_change(
        &self,
        unit: &CurrencyUnit,
        amount: u64,
        outputs: &[BlindedMessage],
    ) -> Result<Vec<BlindSignature>, LedgerError>;
}

/// Decodes tokens and checks units but does NOT verify signatures or track
/// spent proofs, and returns no change signatures. Development only.
pub struct UnverifiedDevLedger;

#[async_trait]
impl Ledger for UnverifiedDevLedger {
    async fn reserve(&self, token: &str, unit: &CurrencyUnit) -> Result<Reservation, LedgerError> {
        let t = Token::from_str(token).map_err(|e| LedgerError::Decode(e.to_string()))?;
        let got = t.unit();
        if got.as_ref() != Some(unit) {
            return Err(LedgerError::WrongUnit { got: got.map(|u| u.to_string()), expected: unit.to_string() });
        }
        let value = t.value().map(u64::from).map_err(|e| LedgerError::Decode(e.to_string()))?;
        Ok(Reservation { value, handle: String::new() })
    }

    async fn commit(&self, _r: &Reservation) -> Result<(), LedgerError> {
        Ok(())
    }

    async fn release(&self, _r: &Reservation) -> Result<(), LedgerError> {
        Ok(())
    }

    async fn sign_change(
        &self,
        _unit: &CurrencyUnit,
        _amount: u64,
        _outputs: &[BlindedMessage],
    ) -> Result<Vec<BlindSignature>, LedgerError> {
        Ok(Vec::new())
    }
}
