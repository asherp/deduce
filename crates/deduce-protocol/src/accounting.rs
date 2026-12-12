//! Token arithmetic shared by client and mint.
//!
//! The client pays input units for the counted prompt and output units for a
//! cap on generation, and sets `max_tokens` to that cap. After the call the
//! mint keeps what was used and returns the rest as blinded change.

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AccountingError {
    #[error("tokens_per_unit must be greater than zero")]
    ZeroUnitSize,
    #[error("input underpaid: {needed} units needed, {paid} paid")]
    InputUnderpaid { needed: u64, paid: u64 },
    #[error("max_tokens {max_tokens} needs {needed} output units, {paid} paid")]
    OutputUnderpaid { max_tokens: u32, needed: u64, paid: u64 },
    #[error("upstream produced {used} output tokens, more than the {max_tokens} paid for")]
    OutputOverrun { used: u64, max_tokens: u32 },
}

/// Units needed to cover `tokens`, rounding up.
pub fn units_for(tokens: u64, tokens_per_unit: u32) -> Result<u64, AccountingError> {
    if tokens_per_unit == 0 {
        return Err(AccountingError::ZeroUnitSize);
    }
    Ok(tokens.div_ceil(u64::from(tokens_per_unit)))
}

/// Mint-side check before proxying a request upstream.
pub fn check_payment(
    input_tokens: u64,
    input_paid: u64,
    input_tokens_per_unit: u32,
    max_tokens: u32,
    output_paid: u64,
    output_tokens_per_unit: u32,
) -> Result<(), AccountingError> {
    let needed = units_for(input_tokens, input_tokens_per_unit)?;
    if input_paid < needed {
        return Err(AccountingError::InputUnderpaid { needed, paid: input_paid });
    }
    let needed = units_for(u64::from(max_tokens), output_tokens_per_unit)?;
    if output_paid < needed {
        return Err(AccountingError::OutputUnderpaid { max_tokens, needed, paid: output_paid });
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
pub fn settle_output(
    output_paid: u64,
    output_tokens_per_unit: u32,
    used_output_tokens: u64,
    max_tokens: u32,
) -> Result<Settlement, AccountingError> {
    if used_output_tokens > u64::from(max_tokens) {
        return Err(AccountingError::OutputOverrun { used: used_output_tokens, max_tokens });
    }
    let spent = units_for(used_output_tokens, output_tokens_per_unit)?.min(output_paid);
    Ok(Settlement { spent, change: output_paid - spent })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_up() {
        assert_eq!(units_for(0, 100), Ok(0));
        assert_eq!(units_for(1, 100), Ok(1));
        assert_eq!(units_for(100, 100), Ok(1));
        assert_eq!(units_for(101, 100), Ok(2));
        assert_eq!(units_for(5, 0), Err(AccountingError::ZeroUnitSize));
    }

    #[test]
    fn payment_check() {
        assert!(check_payment(250, 3, 100, 512, 6, 100).is_ok());
        assert_eq!(
            check_payment(250, 2, 100, 512, 6, 100),
            Err(AccountingError::InputUnderpaid { needed: 3, paid: 2 })
        );
        assert_eq!(
            check_payment(250, 3, 100, 512, 5, 100),
            Err(AccountingError::OutputUnderpaid { max_tokens: 512, needed: 6, paid: 5 })
        );
    }

    #[test]
    fn unused_output_becomes_change() {
        assert_eq!(settle_output(6, 100, 130, 512), Ok(Settlement { spent: 2, change: 4 }));
        assert_eq!(settle_output(6, 100, 0, 512), Ok(Settlement { spent: 0, change: 6 }));
        assert_eq!(settle_output(6, 100, 512, 512), Ok(Settlement { spent: 6, change: 0 }));
        assert!(settle_output(6, 100, 513, 512).is_err());
    }
}
