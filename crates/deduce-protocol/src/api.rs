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
    /// Encoded Cashu token (`cashuB...`) in the model's input unit. It may
    /// cover more than the bill (e.g. the whole prompt at the uncached
    /// rate); the rest comes back as input change.
    pub input_token: String,
    /// Encoded Cashu token in the model's output unit, covering `max_tokens`.
    pub output_token: String,
    pub max_tokens: u32,
    /// Blinded messages, in the output unit, for the mint to sign as change
    /// (NUT-08 style). Send enough to represent any amount up to the output
    /// payment.
    #[serde(default)]
    pub change_outputs: Vec<BlindedMessage>,
    /// Blank outputs in the input unit for input change: cached tokens
    /// billed at the cached rate, or a prompt count that came out lower than
    /// what was paid.
    #[serde(default)]
    pub input_change_outputs: Vec<BlindedMessage>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Who counted the prompt tokens a bill is based on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CountedBy {
    /// The mint, with the model's published tokenizer and chat template.
    /// The wallet can recount and check.
    Tokenizer,
    /// The upstream's usage report (no public tokenizer). Not checkable.
    Upstream,
}

/// What the mint charged for one request, in units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bill {
    pub prompt_tokens: u64,
    /// Prompt tokens billed at the cached rate.
    pub cached_tokens: u64,
    /// Input units kept: uncached tokens plus cached tokens at the cached rate.
    pub input_units: u64,
    /// Output units kept: one per generated token.
    pub output_units: u64,
    pub counted_by: CountedBy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedeemResponse {
    pub content: String,
    /// The upstream's own usage report, for reference. The bill is what counts.
    pub usage: Usage,
    pub bill: Bill,
    /// Output units returned.
    pub change_amount: u64,
    /// Blind signatures on `change_outputs` totalling `change_amount`.
    #[serde(default)]
    pub change: Vec<BlindSignature>,
    /// Input units returned.
    #[serde(default)]
    pub input_change_amount: u64,
    /// Blind signatures on `input_change_outputs` totalling `input_change_amount`.
    #[serde(default)]
    pub input_change: Vec<BlindSignature>,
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
