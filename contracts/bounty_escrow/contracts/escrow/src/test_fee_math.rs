#![cfg(test)]

//! Tests for the live fee math in `crate::fee`.
//!
//! Fee calculation uses ceiling division so that any non-zero rate on a
//! positive amount produces at least one stroop of fee. These are the
//! relevant cases from the removed orphaned `test_token_math.rs` suite,
//! updated to assert the live ceiling rounding and the
//! `fee + net == gross` split invariant.

use crate::fee::calculate_fee;
use crate::MAX_FEE_RATE;

fn split_gross(amount: i128, fee_rate: i128) -> (i128, i128) {
    let fee = calculate_fee(amount, fee_rate);
    (fee, amount - fee)
}

// ===========================================================================
// calculate_fee - basic behaviour
// ===========================================================================

#[test]
fn fee_zero_rate_returns_zero() {
    assert_eq!(calculate_fee(1_000_000, 0), 0);
}

#[test]
fn fee_zero_amount_returns_zero() {
    assert_eq!(calculate_fee(0, 500), 0);
}

#[test]
fn fee_exact_division() {
    // 10_000 * 500 / 10_000 = 500
    assert_eq!(calculate_fee(10_000, 500), 500);
}

#[test]
fn fee_ceil_rounds_up() {
    // 999 * 100 / 10_000 = 9.99 -> ceil = 10
    assert_eq!(calculate_fee(999, 100), 10);
}

#[test]
fn fee_one_basis_point() {
    // 10_000 * 1 / 10_000 = 1
    assert_eq!(calculate_fee(10_000, 1), 1);
}

#[test]
fn fee_max_rate() {
    // 1_000 * 5_000 / 10_000 = 500 (50%)
    assert_eq!(calculate_fee(1_000, MAX_FEE_RATE), 500);
}

#[test]
fn fee_ceil_single_unit_amount() {
    // 1 * 100 / 10_000 = 0.01 -> ceil = 1
    assert_eq!(calculate_fee(1, 100), 1);
}

// ===========================================================================
// calculate_fee - multiple decimal scenarios
// ===========================================================================

#[test]
fn fee_xlm_7_decimals() {
    // 100 XLM = 100_0000000 stroops, 2% fee (200 bp)
    let amount = 100_0000000_i128;
    assert_eq!(calculate_fee(amount, 200), 2_0000000);
}

#[test]
fn fee_usdc_6_decimals() {
    // 100 USDC = 100_000_000 (6 decimals), 2% fee (200 bp)
    let amount = 100_000_000_i128;
    assert_eq!(calculate_fee(amount, 200), 2_000_000);
}

#[test]
fn fee_low_decimal_token_2_decimals() {
    // 100 tokens = 10_000 (2 decimals), 3% fee (300 bp)
    let amount = 10_000_i128;
    assert_eq!(calculate_fee(amount, 300), 300);
}

#[test]
fn fee_small_amount_high_decimals_rounds_up() {
    // 1 stroop (smallest XLM unit), 1% fee: ceil(0.01) = 1
    assert_eq!(calculate_fee(1, 100), 1);
}

// ===========================================================================
// Splitting gross amount - invariant: fee + net == amount
// ===========================================================================

#[test]
fn split_invariant_exact() {
    let amount = 10_000_i128;
    let (fee, net) = split_gross(amount, 500);
    assert_eq!(fee, 500);
    assert_eq!(net, 9_500);
    assert_eq!(fee + net, amount);
}

#[test]
fn split_invariant_with_remainder() {
    // 999 * 100 / 10_000 = 9.99 -> fee 10, net 989.
    let amount = 999_i128;
    let (fee, net) = split_gross(amount, 100);
    assert_eq!(fee, 10);
    assert_eq!(net, 989);
    assert_eq!(fee + net, amount);
}

#[test]
fn split_invariant_zero_fee() {
    let amount = 5_000_i128;
    let (fee, net) = split_gross(amount, 0);
    assert_eq!(fee, 0);
    assert_eq!(net, amount);
    assert_eq!(fee + net, amount);
}

#[test]
fn split_invariant_max_rate() {
    let amount = 1_001_i128;
    let (fee, net) = split_gross(amount, MAX_FEE_RATE);
    // 1001 * 5000 / 10000 = 500.5 -> ceil = 501
    assert_eq!(fee, 501);
    assert_eq!(net, 500);
    assert_eq!(fee + net, amount);
}

#[test]
fn split_invariant_prime_amount() {
    let amount = 997_i128;
    let (fee, net) = split_gross(amount, 333);
    assert_eq!(fee, 34);
    assert_eq!(net, 963);
    assert_eq!(fee + net, amount);
}

#[test]
fn split_invariant_large_amount() {
    // 1 billion XLM in stroops (7 decimals).
    let amount = 10_000_000_000_000_000_i128;
    let (fee, net) = split_gross(amount, 250);
    assert_eq!(fee, 250_000_000_000_000);
    assert_eq!(fee + net, amount);
}

#[test]
fn split_invariant_single_stroop() {
    let amount = 1_i128;
    let (fee, net) = split_gross(amount, MAX_FEE_RATE);
    // ceil(0.5) = 1; fee + net == gross still holds.
    assert_eq!(fee, 1);
    assert_eq!(net, 0);
    assert_eq!(fee + net, amount);
}

// ===========================================================================
// Boundary / edge cases
// ===========================================================================

#[test]
fn fee_never_exceeds_amount() {
    for amount in [1_i128, 2, 3, 7, 99, 100, 999, 10_000, 1_000_000] {
        let fee = calculate_fee(amount, MAX_FEE_RATE);
        assert!(fee <= amount, "fee {} > amount {}", fee, amount);
    }
}

#[test]
fn split_net_never_negative() {
    for amount in [1_i128, 2, 3, 7, 99, 100, 999, 10_000] {
        let (fee, net) = split_gross(amount, MAX_FEE_RATE);
        assert!(net >= 0, "net {} negative for amount {}", net, amount);
        assert!(fee >= 0, "fee {} negative for amount {}", fee, amount);
    }
}

#[test]
fn fee_monotonic_with_amount() {
    let rate = 250_i128;
    let mut prev = 0_i128;
    for amount in (0..=10_000_i128).step_by(100) {
        let fee = calculate_fee(amount, rate);
        assert!(fee >= prev, "fee decreased at amount {}", amount);
        prev = fee;
    }
}

#[test]
fn fee_overflow_returns_zero() {
    assert_eq!(calculate_fee(i128::MAX, MAX_FEE_RATE), 0);
}
