//! Issue #1445 — payer reputation distinguishes late settlement.
//!
//! Rule (defaults: 7-day grace, 1-point penalty):
//!  - `timestamp <= due_date`              → +1
//!  - `due_date < timestamp <= due + grace` → +0
//!  - `timestamp > due + grace`            → −penalty, floored at 0
//!
//! The late counter lives under `DataKey::PaidLateCount`, outside the
//! persisted `ReputationProfile`, so profiles written earlier still decode.

#![cfg(test)]

use super::*;
use crate::constants::{
    DEFAULT_LATE_GRACE_PERIOD_SECS, ECONOMIC_PARAM_COOLDOWN_LEDGERS, MAX_LATE_GRACE_PERIOD_SECS,
    MAX_LATE_PENALTY_POINTS,
};
use crate::test::{setup, TestEnv};
use soroban_sdk::testutils::{Events as _, Ledger as _};

const INVOICE_AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

/// Submit and fully fund an invoice; returns `(id, due_date)`.
fn funded_invoice(t: &TestEnv) -> (u64, u64) {
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let id = t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );
    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    (id, due_date)
}

fn set_time(t: &TestEnv, timestamp: u64) {
    let mut info = t.env.ledger().get();
    info.timestamp = timestamp;
    t.env.ledger().set(info);
}

/// Pay `id` in full at `timestamp`.
fn pay_at(t: &TestEnv, id: u64, timestamp: u64) {
    set_time(t, timestamp);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);
}

fn set_payer_score_direct(t: &TestEnv, score: u32) {
    t.env.as_contract(&t.contract.address, || {
        invoice::set_payer_score(&t.env, &t.payer, score);
    });
}

fn advance_past_param_cooldown(t: &TestEnv) {
    let mut info = t.env.ledger().get();
    info.sequence_number += ECONOMIC_PARAM_COOLDOWN_LEDGERS as u32;
    t.env.ledger().set(info);
}

fn last_settlement_event(t: &TestEnv) -> std::string::String {
    t.env
        .events()
        .all()
        .events()
        .iter()
        .map(|e| std::format!("{:?}", e))
        .find(|e| e.contains("payer_settlement_scored"))
        .expect("PayerSettlementScored event")
}

#[test]
fn reputation_paid_on_due_date_is_on_time() {
    let t = setup();
    let (id, due) = funded_invoice(&t);

    pay_at(&t, id, due);
    // events().all() only covers the most recent call, so read it first.
    let event = last_settlement_event(&t);
    assert!(event.contains("score_delta"));
    assert!(event.contains("I32(1)"));

    assert_eq!(t.contract.payer_score(&t.payer), 51);
    assert_eq!(t.contract.invoices_paid_late(&t.payer), 0);
}

#[test]
fn reputation_late_within_grace_earns_nothing() {
    let t = setup();
    let (id, due) = funded_invoice(&t);

    pay_at(&t, id, due + 1);
    // Emitted even though the score is unchanged.
    assert!(last_settlement_event(&t).contains("I32(0)"));

    assert_eq!(t.contract.payer_score(&t.payer), 50);
    assert_eq!(t.contract.invoices_paid_late(&t.payer), 1);
    // The paid counter still increments: a late payment is still a payment.
    assert_eq!(t.contract.get_reputation(&t.payer).invoices_paid, 1);
}

#[test]
fn reputation_late_at_grace_boundary_earns_nothing() {
    let t = setup();
    let (id, due) = funded_invoice(&t);

    pay_at(&t, id, due + DEFAULT_LATE_GRACE_PERIOD_SECS);

    assert_eq!(t.contract.payer_score(&t.payer), 50);
    assert_eq!(t.contract.invoices_paid_late(&t.payer), 1);
}

#[test]
fn reputation_late_beyond_grace_is_penalised() {
    let t = setup();
    let (id, due) = funded_invoice(&t);

    pay_at(&t, id, due + DEFAULT_LATE_GRACE_PERIOD_SECS + 1);
    assert!(last_settlement_event(&t).contains("I32(-1)"));

    assert_eq!(t.contract.payer_score(&t.payer), 49);
    assert_eq!(t.contract.invoices_paid_late(&t.payer), 1);
}

#[test]
fn reputation_sixty_days_late_matches_issue_example() {
    let t = setup();
    let (id, due) = funded_invoice(&t);

    pay_at(&t, id, due + 60 * 24 * 60 * 60);

    // Before #1445 this was +1, identical to an on-time payer.
    assert_eq!(t.contract.payer_score(&t.payer), 49);
}

#[test]
fn reputation_late_penalty_floors_at_zero() {
    let t = setup();
    advance_past_param_cooldown(&t);
    t.contract
        .set_late_settlement_params(&0, &MAX_LATE_PENALTY_POINTS);
    set_payer_score_direct(&t, 3);
    let (id, due) = funded_invoice(&t);

    pay_at(&t, id, due + 1);

    assert_eq!(t.contract.payer_score(&t.payer), 0);
}

#[test]
fn reputation_late_counter_increments_only_on_late_settlement() {
    let t = setup();
    let (a, due_a) = funded_invoice(&t);
    let (b, due_b) = funded_invoice(&t);
    let (c, due_c) = funded_invoice(&t);
    assert_eq!(due_a, due_b);
    assert_eq!(due_b, due_c);

    pay_at(&t, a, due_a - 10);
    pay_at(&t, b, due_b);
    assert_eq!(t.contract.invoices_paid_late(&t.payer), 0);

    pay_at(&t, c, due_c + 1);
    assert_eq!(t.contract.invoices_paid_late(&t.payer), 1);
    assert_eq!(t.contract.get_reputation(&t.payer).invoices_paid, 3);
    // +1, +1, +0
    assert_eq!(t.contract.payer_score(&t.payer), 52);
    // The freelancer's late counter is untouched: lateness is the payer's.
    assert_eq!(t.contract.invoices_paid_late(&t.freelancer), 0);
}

#[test]
fn reputation_governance_params_change_the_rule() {
    let t = setup();
    advance_past_param_cooldown(&t);
    t.contract.set_late_settlement_params(&0, &2);
    assert_eq!(
        t.contract.get_late_settlement_params(),
        LateSettlementParams {
            grace_period_secs: 0,
            penalty_points: 2,
        }
    );
    let (id, due) = funded_invoice(&t);

    pay_at(&t, id, due + 1);

    assert_eq!(t.contract.payer_score(&t.payer), 48);
}

/// Late payment after a long idle period: lazy decay is applied first, then
/// the late rule. Settlement is activity, so the decay clock restarts.
#[test]
fn reputation_late_settlement_composes_with_decay() {
    let t = setup();
    set_payer_score_direct(&t, 80);
    let (id, due) = funded_invoice(&t);

    // Default config: 50 bps per 10_000 ledgers. Idle 3 periods.
    let mut info = t.env.ledger().get();
    info.sequence_number += 30_000;
    t.env.ledger().set(info);
    let decayed = t.contract.payer_score(&t.payer);
    assert!(decayed < 80);

    pay_at(&t, id, due + 1);
    assert_eq!(t.contract.payer_score(&t.payer), decayed);

    // Decay clock was reset by the settlement: no further decay yet.
    let mut info = t.env.ledger().get();
    info.sequence_number += 9_999;
    t.env.ledger().set(info);
    assert_eq!(t.contract.payer_score(&t.payer), decayed);
}

/// A profile persisted before #1445 (same struct, no late counter) keeps
/// decoding, and starts with a late count of 0.
#[test]
fn reputation_storage_compat_with_pre_existing_profile() {
    let t = setup();
    t.env.as_contract(&t.contract.address, || {
        invoice::set_reputation(
            &t.env,
            &ReputationProfile {
                address: t.payer.clone(),
                invoices_submitted: 0,
                invoices_paid: 7,
                invoices_defaulted: 2,
                score: 50,
            },
        );
    });
    assert_eq!(t.contract.invoices_paid_late(&t.payer), 0);

    let (id, due) = funded_invoice(&t);
    pay_at(&t, id, due + 1);

    let profile = t.contract.get_reputation(&t.payer);
    assert_eq!(profile.invoices_paid, 8);
    assert_eq!(profile.invoices_defaulted, 2);
    assert_eq!(t.contract.invoices_paid_late(&t.payer), 1);
}

#[test]
fn config_parameter_bounds_late_settlement_defaults() {
    let t = setup();
    assert_eq!(
        t.contract.get_late_settlement_params(),
        LateSettlementParams {
            grace_period_secs: DEFAULT_LATE_GRACE_PERIOD_SECS,
            penalty_points: 1,
        }
    );
}

#[test]
fn config_parameter_bounds_late_settlement_rejects_out_of_range() {
    let t = setup();
    advance_past_param_cooldown(&t);

    assert_eq!(
        t.contract
            .try_set_late_settlement_params(&(MAX_LATE_GRACE_PERIOD_SECS + 1), &1),
        Err(Ok(ContractError::InvalidLateSettlementParams))
    );
    assert_eq!(
        t.contract
            .try_set_late_settlement_params(&0, &(MAX_LATE_PENALTY_POINTS + 1)),
        Err(Ok(ContractError::InvalidLateSettlementParams))
    );
    assert_eq!(
        t.contract
            .try_set_late_settlement_params(&u64::MAX, &u32::MAX),
        Err(Ok(ContractError::InvalidLateSettlementParams))
    );
    // Rejected calls leave the defaults in place.
    assert_eq!(
        t.contract.get_late_settlement_params().grace_period_secs,
        DEFAULT_LATE_GRACE_PERIOD_SECS
    );
}

#[test]
fn config_parameter_bounds_late_settlement_accepts_bounds() {
    let t = setup();
    advance_past_param_cooldown(&t);
    t.contract
        .set_late_settlement_params(&MAX_LATE_GRACE_PERIOD_SECS, &MAX_LATE_PENALTY_POINTS);
    assert_eq!(
        t.contract.get_late_settlement_params(),
        LateSettlementParams {
            grace_period_secs: MAX_LATE_GRACE_PERIOD_SECS,
            penalty_points: MAX_LATE_PENALTY_POINTS,
        }
    );

    advance_past_param_cooldown(&t);
    t.contract.set_late_settlement_params(&0, &0);
    assert_eq!(t.contract.get_late_settlement_params().penalty_points, 0);
}

#[test]
fn config_parameter_bounds_late_settlement_is_rate_limited() {
    let t = setup();
    advance_past_param_cooldown(&t);
    t.contract.set_late_settlement_params(&0, &1);
    assert_eq!(
        t.contract.try_set_late_settlement_params(&0, &2),
        Err(Ok(ContractError::RateLimited))
    );
}
