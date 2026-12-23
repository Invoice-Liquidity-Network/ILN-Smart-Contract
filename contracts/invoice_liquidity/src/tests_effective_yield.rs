//! Issue #1441 — `InvoiceFunded.effective_yield_bps` is a simple APR on the
//! LP's cost, not `discount_rate × days_to_due / 365`.
//!
//! Reference formula (docs/events.md):
//! `rate × 10_000 × SECONDS_PER_YEAR / ((10_000 − rate) × seconds_to_due)`,
//! floored, saturating to `u32::MAX`.

#![cfg(test)]

use super::*;
use crate::rate_logic::{annualized_yield_bps, SECONDS_PER_YEAR};
use crate::test::setup;
use proptest::prelude::*;
use soroban_sdk::testutils::Events as _;

const DAY: u64 = 24 * 60 * 60;

/// Floating-point reference for the documented formula.
fn reference_bps(rate: u32, seconds: u64) -> f64 {
    let rate = rate as f64;
    rate / (10_000.0 - rate) * (SECONDS_PER_YEAR as f64) / (seconds as f64) * 10_000.0
}

fn assert_within_one_bps(rate: u32, seconds: u64) {
    let got = annualized_yield_bps(rate, seconds) as f64;
    let want = reference_bps(rate, seconds);
    assert!(
        (got - want).abs() <= 1.0,
        "rate={rate} seconds={seconds}: got {got}, reference {want}"
    );
}

#[test]
fn test_effective_yield_30_days_300_bps() {
    // 300 / 9_700 × 365 / 30 ≈ 37.63% APR. The old formula reported 24.
    assert_eq!(annualized_yield_bps(300, 30 * DAY), 3_762);
    assert_within_one_bps(300, 30 * DAY);
}

#[test]
fn test_effective_yield_one_day() {
    assert_eq!(annualized_yield_bps(300, DAY), 112_886);
    assert_within_one_bps(300, DAY);
}

#[test]
fn test_effective_yield_365_days() {
    // Held for exactly a year, APR equals the return on cost: 300 / 9_700.
    assert_eq!(annualized_yield_bps(300, 365 * DAY), 309);
    assert_within_one_bps(300, 365 * DAY);
}

#[test]
fn test_effective_yield_under_24_hours_is_not_truncated_to_zero() {
    // The old whole-day formula reported 0 for anything under 24h.
    assert_eq!(annualized_yield_bps(300, 12 * 60 * 60), 225_773);
    assert_within_one_bps(300, 12 * 60 * 60);
}

#[test]
fn test_effective_yield_due_date_edge_saturates() {
    // Funding on the due date: zero seconds remain, the return is unbounded.
    assert_eq!(annualized_yield_bps(300, 0), u32::MAX);
    // One second before due: true value (~9.75e9 bps) exceeds u32.
    assert_eq!(annualized_yield_bps(300, 1), u32::MAX);
}

#[test]
fn test_effective_yield_degenerate_rates() {
    assert_eq!(annualized_yield_bps(0, 30 * DAY), 0);
    assert_eq!(annualized_yield_bps(0, 0), 0);
    // A 100% (or larger) discount means the LP's cost is zero.
    assert_eq!(annualized_yield_bps(10_000, 30 * DAY), u32::MAX);
    assert_eq!(annualized_yield_bps(u32::MAX, 30 * DAY), u32::MAX);
}

#[test]
fn test_effective_yield_emitted_in_invoice_funded_event() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + 30 * DAY;
    let id = t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &1_000_000_000,
        &due_date,
        &300,
        &t.token.address,
        &ReferralCode::None,
    );

    t.contract.fund_invoice(&t.funder, &id, &1_000_000_000, &false);

    let funded = t
        .env
        .events()
        .all()
        .events()
        .iter()
        .map(|e| std::format!("{:?}", e))
        .find(|e| e.contains("effective_yield_bps"))
        .expect("InvoiceFunded event");
    let field = funded
        .split("effective_yield_bps")
        .nth(1)
        .expect("effective_yield_bps field");
    assert!(
        field
            .split("val: ")
            .nth(1)
            .is_some_and(|v| v.starts_with("U32(3762)")),
        "expected effective_yield_bps = 3762, event: {funded}"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Never panics for any rate or duration, and stays within ±1 bps of the
    /// reference whenever the true value fits in a u32.
    #[test]
    fn prop_effective_yield_no_panic_and_matches_reference(
        rate in any::<u32>(),
        seconds in any::<u64>(),
    ) {
        let got = annualized_yield_bps(rate, seconds);
        if rate == 0 {
            prop_assert_eq!(got, 0);
        } else if rate >= 10_000 || seconds == 0 {
            prop_assert_eq!(got, u32::MAX);
        } else {
            let want = reference_bps(rate, seconds);
            if want < u32::MAX as f64 - 1.0 {
                prop_assert!((got as f64 - want).abs() <= 1.0, "got {} want {}", got, want);
            } else {
                prop_assert!(got as f64 >= want - 1.0);
            }
        }
    }

    /// Longer time-to-due never increases the annualized yield.
    #[test]
    fn prop_effective_yield_monotonic_in_duration(
        rate in 1u32..10_000,
        a in 1u64..(10 * 365 * DAY),
        b in 1u64..(10 * 365 * DAY),
    ) {
        let (short, long) = if a <= b { (a, b) } else { (b, a) };
        prop_assert!(annualized_yield_bps(rate, short) >= annualized_yield_bps(rate, long));
    }
}
