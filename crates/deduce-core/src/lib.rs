//! Client core for deduce, the code that runs on the phone.
//!
//! Pipeline (see the design doc):
//! 1. [`planner`] triages the query and splits it into [`fragment`]s.
//! 2. [`scrub`] swaps names and specifics for placeholders and runs a
//!    second pass looking for leftovers.
//! 3. [`route`] picks a mint per fragment, keeps fragments on separate
//!    operators, and randomizes order and timing.
//! 4. The `deduce-wallet` crate pays each fragment with blinded tokens from
//!    that mint and sends it as [`transport`] says (Tor or a relay).
//! 5. [`planner`] maps placeholders back and stitches the final answer.
//!
//! [`audit`] checks a plan against ground-truth secrets and runs the
//! "can a stranger rebuild the query?" test.

pub mod audit;
pub mod fragment;
pub mod planner;
pub mod route;
pub mod scrub;
pub mod transport;

#[cfg(feature = "llama")]
pub mod llama;

pub use fragment::{Fragment, Sensitivity};
pub use planner::{LocalModel, Plan, Planner};
pub use scrub::{Entity, EntityKind, PlaceholderMap};
