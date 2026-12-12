//! Request and response bodies for `POST /v1/deduce/chat`.

use cashu::nuts::{BlindSignature, BlindedMessage};
use serde::{Deserialize, Serialize};

use crate::offer::{Direction, ModelId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

/// One fragment, paid for and sent to one mint.
///
/// There is no session id, account, or anything else that links two
/// requests. Each request carries its own payment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedeemRequest {
    pub model: ModelId,
    pub messages: Vec<ChatMessage>,
    /// Encoded Cashu token (`cashuB...`) in the model's input unit.
    pub input_token: String,
    /// Encoded Cashu token in the model's output unit, covering `max_tokens`.
    pub output_token: String,
    pub max_tokens: u32,
    /// Blinded messages, in the output unit, for the mint to sign as change
    /// (NUT-08 style). Send enough to represent any amount up to the output
    /// payment.
    #[serde(default)]
    pub change_outputs: Vec<BlindedMessage>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedeemResponse {
    pub content: String,
    pub usage: Usage,
    /// Output units returned.
    pub change_amount: u64,
    /// Blind signatures on `change_outputs` totalling `change_amount`.
    #[serde(default)]
    pub change: Vec<BlindSignature>,
}

/// Body of `POST /v1/deduce/buy`: pay with ecash from an accepted mint,
/// receive inference units blind-signed onto the client's blank outputs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuyRequest {
    pub model: ModelId,
    pub direction: Direction,
    /// Encoded Cashu token from one of the mint's accepted mints.
    pub payment_token: String,
    /// Blank outputs in the bought unit's keyset. The mint picks the
    /// denominations. Send enough for the largest amount the payment could buy.
    pub outputs: Vec<BlindedMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuyResponse {
    /// Units issued.
    pub units: u64,
    /// What the payment was worth after the accepted mint's fees.
    pub paid_msat: u64,
    /// Blind signatures on the first `signatures.len()` outputs.
    pub signatures: Vec<BlindSignature>,
}
