//! Shared types for deduce: what a mint offers, how a request is paid,
//! and the arithmetic both sides use to settle it.
//!
//! Each provider node is its own Cashu mint. Its tokens are claims on
//! inference for one model, not money. For every model a mint offers there
//! are two units, one for input tokens and one for output tokens. In Cashu a
//! keyset has exactly one unit, so each model is backed by one input keyset
//! and one output keyset.

pub mod accounting;
pub mod api;
pub mod offer;

pub use accounting::{AccountingError, Settlement};
pub use api::{Bill, BuyRequest, BuyResponse, ChatMessage, CountedBy, RedeemRequest, RedeemResponse, Role, Usage};
pub use offer::{AcceptedMint, CacheRules, CompactionHints, Direction, MintInfo, ModelId, ModelOffer, TokenizerRef, UnitTerms, msat_for_units, units_for_msat};

/// Re-exported so client and mint use the same Cashu types.
pub use cashu;
pub use cashu::nuts::{BlindSignature, BlindedMessage, CurrencyUnit};

/// Path prefix of the mint's inference API. The standard Cashu NUT
/// endpoints (`/v1/keys`, `/v1/swap`, ...) live alongside it.
pub const API_PREFIX: &str = "/v1/deduce";

/// A voucher a node writes for its own units (`deduce-voucher:<msat>:<nonce>:<mac>`),
/// paid in where a Cashu token would be. Only the node that wrote it can
/// check it; see `deduce_mint::offline`.
pub const VOUCHER_PREFIX: &str = "deduce-voucher:";

/// The msat a voucher claims to be worth, if `s` looks like one.
pub fn voucher_msat(s: &str) -> Option<u64> {
    s.trim().strip_prefix(VOUCHER_PREFIX)?.split(':').next()?.parse().ok()
}
