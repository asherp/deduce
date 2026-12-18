//! Where payment for inference units goes.
//!
//! For now a node is paid in ecash from other mints it lists as accepted
//! (the same kind of sat ecash Routstr providers take). The node swaps the
//! token at the issuing mint into its own wallet, so the payer cannot spend
//! it twice, then issues inference units. Lightning can come later via
//! `pricing::PricedPayment`.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use cdk::wallet::{ReceiveOptions, Wallet};
use cdk_common::database::WalletDatabase;
use deduce_protocol::cashu::mint_url::MintUrl;
use deduce_protocol::cashu::nuts::Token;
use deduce_protocol::{AcceptedMint, CurrencyUnit};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TreasuryError {
    #[error("token could not be decoded: {0}")]
    Decode(String),
    #[error("ecash from {0} is not accepted here")]
    NotAccepted(String),
    #[error("only sat ecash is accepted, got {0}")]
    WrongUnit(String),
    #[error("could not redeem at the issuing mint: {0}")]
    Redeem(String),
}

#[async_trait]
pub trait Treasury: Send + Sync {
    /// Value of a token in msat, before redeeming it, so the caller can check
    /// it has room to issue units for it.
    fn quote_msat(&self, token: &str) -> Result<u64, TreasuryError>;
    /// Redeem the token into the node's own wallet. Returns msat received
    /// after the issuing mint's fees.
    async fn receive(&self, token: &str) -> Result<u64, TreasuryError>;
}

/// One CDK sat wallet per accepted mint, sharing one store.
pub struct EcashTreasury {
    wallets: HashMap<MintUrl, Wallet>,
}

impl EcashTreasury {
    pub fn new(
        accepted: &[AcceptedMint],
        store: Arc<dyn WalletDatabase<cdk_common::database::Error> + Send + Sync>,
        seed: [u8; 64],
    ) -> Result<Self, TreasuryError> {
        let mut wallets = HashMap::new();
        for a in accepted {
            if a.unit != "sat" {
                return Err(TreasuryError::WrongUnit(a.unit.clone()));
            }
            let w = Wallet::new(&a.url, CurrencyUnit::Sat, store.clone(), seed, None)
                .map_err(|e| TreasuryError::Decode(e.to_string()))?;
            wallets.insert(w.mint_url.clone(), w);
        }
        Ok(Self { wallets })
    }

    pub(crate) fn check(&self, token: &str) -> Result<(Token, &Wallet), TreasuryError> {
        let t = Token::from_str(token).map_err(|e| TreasuryError::Decode(e.to_string()))?;
        let url = t.mint_url().map_err(|e| TreasuryError::Decode(e.to_string()))?;
        let w = self.wallets.get(&url).ok_or_else(|| TreasuryError::NotAccepted(url.to_string()))?;
        match t.unit() {
            Some(CurrencyUnit::Sat) | None => {}
            Some(u) => return Err(TreasuryError::WrongUnit(u.to_string())),
        }
        Ok((t, w))
    }

    /// One wallet per accepted mint.
    pub fn wallets(&self) -> impl Iterator<Item = &Wallet> {
        self.wallets.values()
    }

    /// Balances held, per accepted mint, in sat.
    pub async fn balances(&self) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        for (url, w) in &self.wallets {
            out.push((url.to_string(), w.total_balance().await.map(u64::from).unwrap_or(0)));
        }
        out
    }
}

#[async_trait]
impl Treasury for EcashTreasury {
    fn quote_msat(&self, token: &str) -> Result<u64, TreasuryError> {
        let (t, _) = self.check(token)?;
        let sat = t.value().map_err(|e| TreasuryError::Decode(e.to_string()))?;
        Ok(u64::from(sat) * 1000)
    }

    async fn receive(&self, token: &str) -> Result<u64, TreasuryError> {
        let (_, w) = self.check(token)?;
        let sat = w.receive(token, ReceiveOptions::default()).await.map_err(|e| TreasuryError::Redeem(e.to_string()))?;
        Ok(u64::from(sat) * 1000)
    }
}
