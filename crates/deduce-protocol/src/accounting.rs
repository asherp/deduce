//! Token arithmetic shared by client and mint.
//!
//! One unit is one model token. The client pays input units for the counted
//! prompt and output units for a cap on generation, and sets `max_tokens`
//! to that cap. After the call the mint keeps what the bill says and returns
//! the rest of both payments as blinded change.
//!
//! Cached prompt tokens are paid in the ordinary input unit at a fraction of
//! a unit each ([`input_units`]). Which tokens count as cached is decided by
//! the mint's published [`CacheRules`]; see the `deduce-billing` crate.

use thiserror::Error;

use crate::offer::CacheRules;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AccountingError {
    #[error("input underpaid: {needed} units needed, {paid} paid")]
    InputUnderpaid { needed: u64, paid: u64 },
    #[error("max_tokens {max_tokens} needs {max_tokens} output units, {paid} paid")]
    OutputUnderpaid { max_tokens: u32, paid: u64 },
    #[error("upstream produced {used} output tokens, more than the {max_tokens} paid for")]
    OutputOverrun { used: u64, max_tokens: u32 },
}

/// Input units for a prompt of `prompt_tokens`, of which `cached_tokens`
/// are billed at the cached rate. Cached tokens round up as a group, so the
/// mint never sells a fraction of a unit.
pub fn input_units(prompt_tokens: u64, cached_tokens: u64, cache: Option<&CacheRules>) -> u64 {
    let cached = cached_tokens.min(prompt_tokens);
    let Some(rules) = cache.filter(|_| cached > 0) else {
        return prompt_tokens;
    };
    let cached_units = (u128::from(cached) * u128::from(rules.cached_input_ppm)).div_ceil(1_000_000);
    let cached_units = u64::try_from(cached_units).unwrap_or(u64::MAX).min(cached);
    prompt_tokens - cached + cached_units
}

/// The output cap must be paid in full before calling upstream.
pub fn check_output_cap(max_tokens: u32, output_paid: u64) -> Result<(), AccountingError> {
    if output_paid < u64::from(max_tokens) {
        return Err(AccountingError::OutputUnderpaid { max_tokens, paid: output_paid });
    }
    Ok(())
}

/// Result of settling one side of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settlement {
    /// Units the mint keeps.
    pub spent: u64,
    /// Units returned to the client as blinded change.
    pub change: u64,
}

/// Settle input: keep the bill, return the rest.
pub fn settle_input(input_paid: u64, billed: u64) -> Result<Settlement, AccountingError> {
    if input_paid < billed {
        return Err(AccountingError::InputUnderpaid { needed: billed, paid: input_paid });
    }
    Ok(Settlement { spent: billed, change: input_paid - billed })
}

/// Settle output after the upstream call.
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

    fn rules(ppm: u32) -> CacheRules {
        CacheRules { cached_input_ppm: ppm, ttl_secs: 300, block_tokens: 16, min_prefix_tokens: 0 }
    }

    #[test]
    fn cached_tokens_cost_a_fraction() {
        assert_eq!(input_units(250, 0, Some(&rules(100_000))), 250);
        // 160 cached at 10%: 16 units, plus 90 uncached.
        assert_eq!(input_units(250, 160, Some(&rules(100_000))), 106);
        // Rounds up: 17 cached at 10% is 1.7 -> 2.
        assert_eq!(input_units(20, 17, Some(&rules(100_000))), 5);
        // Free cache still never goes below the uncached part.
        assert_eq!(input_units(250, 160, Some(&rules(0))), 90);
        // No rules: no discount.
        assert_eq!(input_units(250, 160, None), 250);
        // Cached can't exceed the prompt.
        assert_eq!(input_units(10, 99, Some(&rules(500_000))), 5);
    }

    #[test]
    fn unused_input_becomes_change() {
        assert_eq!(settle_input(250, 106), Ok(Settlement { spent: 106, change: 144 }));
        assert_eq!(settle_input(105, 106), Err(AccountingError::InputUnderpaid { needed: 106, paid: 105 }));
    }

    #[test]
    fn unused_output_becomes_change() {
        assert_eq!(settle_output(512, 130, 512), Ok(Settlement { spent: 130, change: 382 }));
        assert_eq!(settle_output(512, 0, 512), Ok(Settlement { spent: 0, change: 512 }));
        assert_eq!(settle_output(512, 512, 512), Ok(Settlement { spent: 512, change: 0 }));
        assert!(settle_output(512, 513, 512).is_err());
        assert!(check_output_cap(512, 511).is_err());
    }
}
