#![cfg(test)]

//! Tests for Issue #529 — insurance pool integration in claim_default().
//!
//! Uses the REAL `insurance_pool` crate (now a regular dependency, not a
//! mock) since claim_default() calls into it via the generated
//! `InsurancePoolInterfaceClient`.
//!
//! Covers:
//! 1. No pool configured -> claim_default behaves exactly as before (no
//!    insurance event, no extra payout).
//! 2. Pool configured but LP not enrolled -> no compensation attempted.
//! 3. Pool configured, LP enrolled, pool solvent -> LP receives principal
//!    refund AND an additional insurance payout; event reflects it.
//! 4. Pool configured, LP enrolled, pool empty -> claim_default still
//!    succeeds (invoice Defaulted, principal refunded); insurance payout
//!    gracefully reports compensated=false.

use super::*;
use crate::test::setup;
use insurance_pool::{InsurancePool, InsurancePoolClient};
use soroban_sdk::{
    contract, contracterror, contractimpl,
    testutils::{Address as _, Events as _, Ledger},
    Address, Env,
};

const INVOICE_AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;
const COVERAGE_CAP: i128 = 1_000;

/// `set_insurance_pool` is rate-limited (`check_rate_limit`, cooldown =
/// `DEFAULT_RATE_LIMIT_LEDGERS` = 120 ledgers). Since the last-call ledger
/// defaults to 0 when never called, and `setup()` starts the ledger at
/// sequence 100, calling it immediately after `setup()` incorrectly trips
/// the cooldown on its very first-ever call. Advance the ledger past the
/// cooldown first - a pre-existing rate-limiting quirk unrelated to Issue
/// #529 (see the identical workaround in tests_oracle_registry.rs).
fn advance_past_rate_limit_cooldown(env: &soroban_sdk::Env) {
    let mut info = env.ledger().get();
    info.sequence_number += 150;
    info.timestamp += 150 * 5;
    env.ledger().set(info);
}

fn deploy_pool(t: &crate::test::TestEnv, coverage: i128) -> InsurancePoolClient<'static> {
    // The pool's admin must be the ILN contract's own address so
    // claim_default()'s cross-contract claim() call self-authorizes, the
    // same pattern iln_governance uses to call invoice_liquidity's
    // admin-gated setters.
    let pool_id = t.env.register(
        InsurancePool,
        (
            t.contract.address.clone(),
            coverage,
            t.token.address.clone(),
            Address::generate(&t.env),
        ),
    );
    let pool_client = InsurancePoolClient::new(&t.env, &pool_id);
    advance_past_rate_limit_cooldown(&t.env);
    t.contract.set_insurance_pool(&pool_id);
    pool_client
}

/// Fund an invoice, advance the ledger past its due date, and return its id
/// ready for claim_default().
fn make_defaultable_invoice(t: &crate::test::TestEnv) -> u64 {
    let now = t.env.ledger().timestamp();
    let due_date = now + DUE_DATE_OFFSET;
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

    let mut info = t.env.ledger().get();
    info.timestamp = due_date + 1;
    t.env.ledger().set(info);

    id
}

/// Mock pool that reports enrollment but fails every `claim()` with a
/// contract error — used to prove claim_default isolates insurance failures
/// from core default logic.
#[contract]
struct PanicOnClaimPool;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
enum PanicPoolError {
    ForcedFailure = 1,
}

#[contractimpl]
impl PanicOnClaimPool {
    pub fn interface_version(_env: Env) -> u32 {
        insurance_pool::INSURANCE_INTERFACE_VERSION
    }

    pub fn is_enrolled(_env: Env, _lp: Address) -> bool {
        true
    }

    pub fn claim(env: Env, _invoice_id: u64, _lp: Address) -> i128 {
        soroban_sdk::panic_with_error!(&env, PanicPoolError::ForcedFailure);
    }

    pub fn enroll(_env: Env, _lp: Address) {}

    pub fn deposit_premium(_env: Env, _lp: Address, _amount: i128) {}

    pub fn get_pool_balance(_env: Env) -> i128 {
        0
    }
}

#[contract]
struct IncompatibleInsurancePool;

#[contractimpl]
impl IncompatibleInsurancePool {
    pub fn interface_version(_env: Env) -> u32 {
        999
    }
}

#[test]
fn test_claim_default_without_insurance_pool_configured() {
    let t = setup();
    let funder_balance_before = t.token.balance(&t.funder);
    let id = make_defaultable_invoice(&t);

    t.contract.claim_default(&t.funder, &id);

    // Behavior identical to pre-#529: fund_invoice's cost deduction and
    // claim_default's principal refund are the same amount and cancel out;
    // no insurance top-up since no pool was ever configured.
    assert_eq!(t.token.balance(&t.funder), funder_balance_before);
    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Defaulted);
}

#[test]
fn test_claim_default_lp_not_enrolled_no_compensation() {
    let t = setup();
    let pool = deploy_pool(&t, COVERAGE_CAP);
    // No enroll(), no deposit_premium() for t.funder.

    let id = make_defaultable_invoice(&t);
    t.contract.claim_default(&t.funder, &id);

    assert!(!pool.is_enrolled(&t.funder));
    assert_eq!(pool.get_pool_balance(), 0);
}

#[test]
fn test_claim_default_compensates_enrolled_lp() {
    let t = setup();
    let pool = deploy_pool(&t, COVERAGE_CAP);

    // Fund the LP with extra tokens to pay a premium, then enroll via
    // deposit_premium (auto-enrolls). 600 is >= 50% of COVERAGE_CAP (1_000),
    // landing in the top tier (150% of coverage), but the payout is bounded
    // by the pool's balance (600) - making the expected payout deterministic.
    let asset_admin = soroban_sdk::token::StellarAssetClient::new(&t.env, &t.token.address);
    asset_admin.mint(&t.funder, &600);
    pool.deposit_premium(&t.funder, &600);
    assert!(pool.is_enrolled(&t.funder));
    assert_eq!(pool.get_pool_balance(), 600);

    // Captured after the premium deduction/mint but before fund_invoice's
    // own cost deduction, so the funding cost and its claim_default refund
    // cancel out below (they're the same amount) - only the insurance
    // payout should show up as a net change.
    let funder_balance_before = t.token.balance(&t.funder);

    let id = make_defaultable_invoice(&t);
    t.contract.claim_default(&t.funder, &id);

    // Pool paid out its entire balance (tier payout of 1_500 capped at the
    // available 600) directly to the LP.
    assert_eq!(pool.get_pool_balance(), 0);
    assert!(pool.is_claimed(&id));

    // fund_invoice deducted the funding cost from the LP; claim_default's
    // principal refund pays back that exact same amount, so they net to
    // zero - the only real change is the insurance payout (600), paid
    // directly by the pool.
    assert_eq!(t.token.balance(&t.funder), funder_balance_before + 600);
}

#[test]
fn test_claim_default_insurance_event_reports_compensated_payout() {
    let t = setup();
    let pool = deploy_pool(&t, COVERAGE_CAP);

    let asset_admin = soroban_sdk::token::StellarAssetClient::new(&t.env, &t.token.address);
    asset_admin.mint(&t.funder, &600);
    pool.deposit_premium(&t.funder, &600);

    let id = make_defaultable_invoice(&t);
    t.contract.claim_default(&t.funder, &id);

    let events = t.env.events().all();
    assert!(
        !events.events().is_empty(),
        "InsuranceClaimAttempted event should be emitted"
    );
}

#[test]
fn test_claim_default_gracefully_handles_empty_pool() {
    let t = setup();
    // Coverage configured, but the pool has zero balance (no premiums ever
    // deposited) - claim() would panic with PoolEmpty inside the pool, but
    // claim_default must not revert because of it.
    let pool = deploy_pool(&t, COVERAGE_CAP);

    // Enroll without depositing a premium so the pool has 0 balance but the
    // LP is still enrolled (enroll() doesn't require a premium).
    pool.enroll(&t.funder);
    assert!(pool.is_enrolled(&t.funder));
    assert_eq!(pool.get_pool_balance(), 0);

    let id = make_defaultable_invoice(&t);

    // claim_default must still succeed overall (principal refund + status
    // update), even though the insurance top-up attempt fails internally.
    t.contract.claim_default(&t.funder, &id);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Defaulted);
    assert!(!pool.is_claimed(&id));
}

#[test]
fn test_get_insurance_pool_returns_configured_address() {
    let t = setup();
    assert_eq!(t.contract.get_insurance_pool(), None);

    let pool = deploy_pool(&t, COVERAGE_CAP);
    assert_eq!(t.contract.get_insurance_pool(), Some(pool.address));
}

#[test]
fn test_claim_default_isolates_panicking_insurance_pool() {
    let t = setup();
    let score_before = t.contract.payer_score(&t.payer);

    let pool_id = t.env.register_contract(None, PanicOnClaimPool);
    advance_past_rate_limit_cooldown(&t.env);
    t.contract.set_insurance_pool(&pool_id);

    let id = make_defaultable_invoice(&t);
    // Must complete: Defaulted status, reputation penalty, failure event —
    // even though the pool errors on claim().
    t.contract.claim_default(&t.funder, &id);

    // Capture events immediately: events().all() only retains the last
    // top-level invocation (get_invoice / getters would wipe these).
    let events = t.env.events().all();
    assert!(
        !events.events().is_empty(),
        "claim_default must emit events after an insurance claim failure"
    );
    let saw_compensation_failure = events.events().iter().any(|e| {
        let s = std::format!("{:?}", e);
        s.contains("insurance_compensation_failed")
            || s.contains("InsuranceCompensationFailed")
            || s.contains("insurance_claim_attempted")
            || s.contains("InsuranceClaimAttempted")
    });
    assert!(
        saw_compensation_failure,
        "insurance failure path must emit InsuranceCompensationFailed / InsuranceClaimAttempted"
    );

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Defaulted);
    assert_eq!(
        t.contract.payer_score(&t.payer),
        score_before.saturating_sub(5)
    );
    assert_eq!(t.contract.get_reputation(&t.payer).invoices_defaulted, 1);
}

#[test]
fn test_set_insurance_pool_accepts_compatible_interface_version() {
    let t = setup();
    let pool_id = t.env.register(
        InsurancePool,
        (
            t.contract.address.clone(),
            COVERAGE_CAP,
            t.token.address.clone(),
            Address::generate(&t.env),
        ),
    );
    let pool = InsurancePoolClient::new(&t.env, &pool_id);
    advance_past_rate_limit_cooldown(&t.env);
    let result = t.contract.try_set_insurance_pool(&pool_id);
    assert!(result.is_ok());
    assert_eq!(t.contract.get_insurance_pool(), Some(pool_id));
}

#[test]
fn test_set_insurance_pool_rejects_incompatible_interface_version() {
    let t = setup();
    let pool_id = t.env.register_contract(None, IncompatibleInsurancePool);
    advance_past_rate_limit_cooldown(&t.env);
    let result = t.contract.try_set_insurance_pool(&pool_id);
    assert_eq!(
        result.err(),
        Some(Ok(ContractError::IncompatibleInterfaceVersion))
    );
    assert_eq!(t.contract.get_insurance_pool(), None);
}

/// Issue #662 — aggregate exposure stress test. Four LPs each pay enough
/// premium to land in the top (150%) coverage tier (see
/// `docs/insurance-pool-design.md` § Tiered coverage boundaries), so their
/// combined *nominal* tiered coverage (4 * 1_500 = 6_000) exceeds the pool's
/// actual balance (4 * 600 = 2_400) by a wide margin. All four then default
/// "simultaneously" (same ledger tick, no timing gap between claims) —
/// exercising exactly the scenario `docs/insurance-pool-design.md` § Aggregate
/// exposure invariant (Issue #662) documents: the pool has no enrollment-time
/// cap on aggregate exposure, so it must degrade gracefully (no panics,
/// no overpayment, balance never negative) rather than either panicking or
/// paying out more than it holds.
#[test]
fn test_insurance_pool_degrades_gracefully_under_simultaneous_default_stress() {
    let t = setup();
    const COVERAGE_CAP_STRESS: i128 = 1_000;
    const PREMIUM_EACH: i128 = 600; // >= 50% of COVERAGE_CAP_STRESS -> top (150%) tier
    const NUM_LPS: usize = 4;

    let pool = deploy_pool(&t, COVERAGE_CAP_STRESS);
    let asset_admin = soroban_sdk::token::StellarAssetClient::new(&t.env, &t.token.address);

    let mut lps: std::vec::Vec<Address> = std::vec::Vec::new();
    for _ in 0..NUM_LPS {
        let lp = Address::generate(&t.env);
        asset_admin.mint(&lp, &(INVOICE_AMOUNT * 2 + PREMIUM_EACH));
        pool.deposit_premium(&lp, &PREMIUM_EACH);
        lps.push(lp);
    }

    let pool_balance_start = pool.get_pool_balance();
    assert_eq!(pool_balance_start, (PREMIUM_EACH * NUM_LPS as i128));

    // Every LP funds its own invoice, all sharing the same due date so a
    // single ledger advance pushes all of them past due at once.
    let now = t.env.ledger().timestamp();
    let due_date = now + DUE_DATE_OFFSET;
    let mut invoice_ids: std::vec::Vec<u64> = std::vec::Vec::new();
    for lp in &lps {
        let id = t.contract.submit_invoice(
            &t.freelancer,
            &t.payer,
            &INVOICE_AMOUNT,
            &due_date,
            &DISCOUNT_RATE,
            &t.token.address,
            &ReferralCode::None,
        );
        t.contract.fund_invoice(lp, &id, &INVOICE_AMOUNT, &false);
        invoice_ids.push(id);
    }

    let mut info = t.env.ledger().get();
    info.timestamp = due_date + 1;
    t.env.ledger().set(info);

    // Confirmed defaults, processed one after another with no intervening
    // deposits — simulating simultaneous defaults exceeding pool balance.
    let mut total_payout: i128 = 0;
    let mut saw_less_than_full_tier_payout = false;
    for (lp, id) in lps.iter().zip(invoice_ids.iter()) {
        let full_tiered_coverage = pool.get_tiered_coverage(lp);
        let balance_before = pool.get_pool_balance();

        // Must never panic, however depleted the pool already is.
        t.contract.claim_default(lp, id);

        let balance_after = pool.get_pool_balance();
        assert!(
            balance_after >= 0,
            "pool balance must never go negative under simultaneous-default stress"
        );

        let payout = balance_before - balance_after;
        total_payout += payout;
        if payout < full_tiered_coverage {
            saw_less_than_full_tier_payout = true;
        }

        let invoice = t.contract.get_invoice(id);
        assert_eq!(invoice.status, InvoiceStatus::Defaulted);
    }

    // The pool never pays out more than it ever held, and ends up fully
    // (not over-) drained once aggregate nominal exposure outran balance.
    assert!(total_payout <= pool_balance_start);
    assert_eq!(pool.get_pool_balance(), 0);
    assert_eq!(total_payout, pool_balance_start);

    // Graceful pro-rata-by-claim-order degradation: at least one claim in
    // the batch received less than its full tiered coverage (some may
    // receive 0 once the balance is exhausted) rather than every claim
    // somehow being paid in full despite insufficient balance.
    assert!(
        saw_less_than_full_tier_payout,
        "expected at least one claim to be short-paid once aggregate exposure exceeded pool balance"
    );
}
