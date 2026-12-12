//! Paying for fragments.
//!
//! The real implementation wraps a CDK wallet per mint (`cdk::wallet::Wallet`
//! with a custom unit per model and direction). It is a trait here so the
//! planner and router can be built and tested before that lands.

use deduce_protocol::{BlindedMessage, Direction, ModelId};

/// Tokens bought ahead of time from each mint, one balance per unit.
pub trait InferenceWallet {
    type Error: std::error::Error;

    /// Balance at `mint_url` in the given model's unit.
    fn balance(&self, mint_url: &str, model: &ModelId, dir: Direction) -> Result<u64, Self::Error>;

    /// Take `amount` units out as an encoded token (`cashuB...`) to send.
    fn send(&mut self, mint_url: &str, model: &ModelId, dir: Direction, amount: u64) -> Result<String, Self::Error>;

    /// Blinded outputs for change, plus the secrets needed to unblind later.
    fn change_outputs(
        &mut self,
        mint_url: &str,
        model: &ModelId,
        max_amount: u64,
    ) -> Result<Vec<BlindedMessage>, Self::Error>;
}
