//! The mint's ecash side: checking and spending tokens, signing change.
//!
//! [`CdkLedger`] uses a `cdk::Mint` directly. A redemption is like a swap
//! with no fixed outputs: inputs are held pending while the upstream call
//! runs, then marked spent, and change is signed onto the client's blank
//! (NUT-08 style) outputs, with denominations chosen by the mint.

use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use cdk::Mint;
use cdk_common::State;
use cdk_common::database::Error as DbError;
use cdk_common::mint::Operation;
use deduce_protocol::cashu::Amount;
use deduce_protocol::cashu::amount::FeeAndAmounts;
use deduce_protocol::cashu::nuts::{ProofsMethods, PublicKey, Token};
use deduce_protocol::{BlindSignature, BlindedMessage, CurrencyUnit};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LedgerError {
    #[error("token could not be decoded: {0}")]
    Decode(String),
    #[error("token unit {got} does not match expected {expected}")]
    WrongUnit { got: String, expected: String },
    #[error("token already spent")]
    AlreadySpent,
    #[error("token is pending in another request")]
    Pending,
    #[error("{have} blank outputs cannot hold {amount} units of change")]
    NotEnoughOutputs { amount: u64, have: usize },
    #[error("mint error: {0}")]
    Mint(String),
}

impl From<cdk::Error> for LedgerError {
    fn from(e: cdk::Error) -> Self {
        match e {
            cdk::Error::TokenAlreadySpent => LedgerError::AlreadySpent,
            cdk::Error::TokenPending => LedgerError::Pending,
            e => LedgerError::Mint(e.to_string()),
        }
    }
}

impl From<DbError> for LedgerError {
    fn from(e: DbError) -> Self {
        match e {
            DbError::Duplicate => LedgerError::Pending,
            DbError::AttemptUpdateSpentProof | DbError::AttemptRemoveSpentProof => LedgerError::AlreadySpent,
            e => LedgerError::Mint(e.to_string()),
        }
    }
}

/// Proofs held pending for one request.
#[derive(Debug, Clone)]
pub struct Reservation {
    pub value: u64,
    pub ys: Vec<PublicKey>,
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

    /// Check that blank outputs are unique, in `unit`, and enough to carry
    /// any amount up to `max_amount`.
    fn check_outputs(&self, unit: &CurrencyUnit, max_amount: u64, outputs: &[BlindedMessage]) -> Result<(), LedgerError>;

    /// Sign `amount` units in `unit` onto the client's blank outputs, with
    /// denominations chosen by the mint. Used for change and for purchases.
    async fn sign_change(
        &self,
        unit: &CurrencyUnit,
        amount: u64,
        outputs: &[BlindedMessage],
    ) -> Result<Vec<BlindSignature>, LedgerError>;
}

pub struct CdkLedger {
    pub mint: Arc<Mint>,
}

impl CdkLedger {
    fn denominations(&self, unit: &CurrencyUnit) -> Result<FeeAndAmounts, LedgerError> {
        let info = self
            .mint
            .keysets()
            .keysets
            .into_iter()
            .find(|k| &k.unit == unit && k.active)
            .ok_or_else(|| LedgerError::Mint(format!("no active keyset for {unit}")))?;
        let ks = self.mint.keyset(&info.id).ok_or_else(|| LedgerError::Mint("active keyset missing".into()))?;
        let amounts = ks.keys.iter().map(|(a, _)| u64::from(*a)).collect();
        Ok((info.input_fee_ppk, amounts).into())
    }
}

#[async_trait]
impl Ledger for CdkLedger {
    fn check_outputs(&self, unit: &CurrencyUnit, max_amount: u64, outputs: &[BlindedMessage]) -> Result<(), LedgerError> {
        Mint::check_outputs_unique(outputs)?;
        let out_unit = self.mint.verify_outputs_keyset(outputs)?;
        if &out_unit != unit {
            return Err(LedgerError::WrongUnit { got: out_unit.to_string(), expected: unit.to_string() });
        }
        // Powers of two: any amount up to max needs at most bit-length outputs.
        let needed = (u64::BITS - max_amount.leading_zeros()) as usize;
        if outputs.len() < needed {
            return Err(LedgerError::NotEnoughOutputs { amount: max_amount, have: outputs.len() });
        }
        Ok(())
    }

    async fn reserve(&self, token: &str, unit: &CurrencyUnit) -> Result<Reservation, LedgerError> {
        let token = Token::from_str(token).map_err(|e| LedgerError::Decode(e.to_string()))?;
        let proofs = token
            .proofs(&self.mint.keysets().keysets)
            .map_err(|e| LedgerError::Decode(e.to_string()))?;
        Mint::check_inputs_unique(&proofs)?;
        // Checks signatures, keysets, and that all proofs share one unit.
        let verified = self.mint.verify_inputs(&proofs).await?;
        if verified.amount.unit() != unit {
            return Err(LedgerError::WrongUnit { got: verified.amount.unit().to_string(), expected: unit.to_string() });
        }
        let value = verified.amount.value();
        let ys = proofs.ys().map_err(|e| LedgerError::Decode(e.to_string()))?;

        let db = self.mint.localstore();
        let mut tx = db.begin_transaction().await?;
        let op = Operation::new_swap(Amount::ZERO, Amount::from(value), Amount::ZERO);
        let mut held = match tx.add_proofs(proofs, None, &op).await {
            Ok(p) => p,
            Err(e) => {
                tx.rollback().await?;
                return Err(e.into());
            }
        };
        if let Err(e) = Mint::update_proofs_state(&mut tx, &mut held, State::Pending).await {
            tx.rollback().await?;
            return Err(e.into());
        }
        tx.commit().await?;
        Ok(Reservation { value, ys })
    }

    async fn commit(&self, r: &Reservation) -> Result<(), LedgerError> {
        let db = self.mint.localstore();
        let mut tx = db.begin_transaction().await?;
        let mut held = tx.get_proofs(&r.ys).await?;
        if let Err(e) = Mint::update_proofs_state(&mut tx, &mut held, State::Spent).await {
            tx.rollback().await?;
            return Err(e.into());
        }
        tx.commit().await?;
        Ok(())
    }

    async fn release(&self, r: &Reservation) -> Result<(), LedgerError> {
        let db = self.mint.localstore();
        let mut tx = db.begin_transaction().await?;
        tx.remove_proofs(&r.ys, None).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn sign_change(
        &self,
        unit: &CurrencyUnit,
        amount: u64,
        outputs: &[BlindedMessage],
    ) -> Result<Vec<BlindSignature>, LedgerError> {
        if amount == 0 {
            return Ok(Vec::new());
        }
        self.check_outputs(unit, 0, outputs)?;
        let parts = Amount::from(amount)
            .split(&self.denominations(unit)?)
            .map_err(|e| LedgerError::Mint(e.to_string()))?;
        if parts.len() > outputs.len() {
            return Err(LedgerError::NotEnoughOutputs { amount, have: outputs.len() });
        }
        let to_sign: Vec<BlindedMessage> = outputs
            .iter()
            .zip(parts)
            .map(|(bm, a)| BlindedMessage { amount: a, ..bm.clone() })
            .collect();
        let sigs = self.mint.blind_sign(to_sign.clone()).await?;

        // Record signatures so a reused blinded message is rejected and the
        // client can restore change (NUT-09).
        let db = self.mint.localstore();
        let mut tx = db.begin_transaction().await?;
        let secrets: Vec<PublicKey> = to_sign.iter().map(|b| b.blinded_secret).collect();
        if let Err(e) = tx.add_blind_signatures(&secrets, &sigs, None).await {
            tx.rollback().await?;
            return Err(e.into());
        }
        tx.commit().await?;
        Ok(sigs)
    }
}
