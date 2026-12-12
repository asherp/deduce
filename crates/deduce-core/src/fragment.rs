use serde::{Deserialize, Serialize};

/// How much a fragment reveals, as judged by the need-to-know check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    /// Generic; can go to any mint.
    Bland,
    /// Carries something real; only trusted mints.
    Specific,
    /// Never leaves the phone.
    LocalOnly,
}

/// One self-contained question sent to one hosted model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fragment {
    /// Index within the plan. Never sent to a mint.
    pub index: usize,
    /// Scrubbed text, with placeholders in place of specifics.
    pub text: String,
    pub sensitivity: Sensitivity,
    /// Output token cap to pay for.
    pub max_tokens: u32,
}
