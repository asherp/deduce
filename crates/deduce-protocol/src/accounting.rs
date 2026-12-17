//! Token arithmetic shared by client and mint.
//!
//! One unit is one model token. The client pays input units for the counted
//! prompt and output units for a cap on generation, and sets `max_tokens`
//! to that cap. After the call the mint keeps what was used and returns the
//! rest as blinded change.

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AccountingError {
    #[error("input underpaid: {needed} units needed, {paid} paid")]
    InputUnderpaid { needed: u64, paid: u64 },
    #[error("max_tokens {max_tokens} needs {max_tokens} output units, {paid} paid")]
    OutputUnderpaid { max_tokens: u32, paid: u64 },
    #[error("upstream produced {used} output tokens, more than the {max_tokens} paid for")]
    OutputOverrun { used: u64, max_tokens: u32 },
}

/// Mint-side check after the upstream call reports usage.
pub fn check_payment(input_tokens: u64, input_paid: u64, max_tokens: u32, output_paid: u64) -> Result<(), AccountingError> {
    if input_paid < input_tokens {
        return Err(AccountingError::InputUnderpaid { needed: input_tokens, paid: input_paid });
    }
    check_output_cap(max_tokens, output_paid)
}

/// The output cap must be paid in full before calling upstream.
pub fn check_output_cap(max_tokens: u32, output_paid: u64) -> Result<(), AccountingError> {
    if output_paid < u64::from(max_tokens) {
        return Err(AccountingError::OutputUnderpaid { max_tokens, paid: output_paid });
    }
    Ok(())
}

/// Result of settling the output side of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settlement {
    /// Output units the mint keeps.
    pub spent: u64,
    /// Output units returned to the client as blinded change.
    pub change: u64,
}

/// Settle output after the upstream call. Input is not refunded: the
/// client counted it before paying.
pub fn settle_output(output_paid: u64, used_output_tokens: u64, max_tokens: u32) -> Result<Settlement, AccountingError> {
    if used_output_tokens > u64::from(max_tokens) {
        return Err(AccountingError::OutputOverrun { used: used_output_tokens, max_tokens });
    }
    let spent = used_output_tokens.min(output_paid);
    Ok(Settlement { spent, change: output_paid - spent })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payment_check() {
        assert!(check_payment(250, 250, 512, 512).is_ok());
        assert_eq!(check_payment(250, 249, 512, 512), Err(AccountingError::InputUnderpaid { needed: 250, paid: 249 }));
        assert_eq!(check_payment(250, 250, 512, 511), Err(AccountingError::OutputUnderpaid { max_tokens: 512, paid: 511 }));
    }

    #[test]
    fn unused_output_becomes_change() {
        assert_eq!(settle_output(512, 130, 512), Ok(Settlement { spent: 130, change: 382 }));
        assert_eq!(settle_output(512, 0, 512), Ok(Settlement { spent: 0, change: 512 }));
        assert_eq!(settle_output(512, 512, 512), Ok(Settlement { spent: 512, change: 0 }));
        assert!(settle_output(512, 513, 512).is_err());
    }
}
