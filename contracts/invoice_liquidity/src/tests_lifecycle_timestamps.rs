//! Issue #1360 — lifecycle transition timestamps.
//!
//! `get_invoice_lifecycle_timestamps` reports when an invoice's key
//! transitions (submitted, paid, disputed, defaulted, resolved) committed.
//! This suite pins: each milestone is recorded only when its transition
//! actually commits, a rejected call leaves the record unchanged,
//! `defaulted_at` survives an appeal cycle unchanged while `resolved_at`
//! advances, and a legacy/unknown invoice id reads back all `None`
//! without trapping.
#![cfg(test)]

use super::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::{Client as TokenClient, StellarAssetClient},
    Address, BytesN, Env,
};

const AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

struct T {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    token: TokenClient<'static>,
    freelancer: Address,
    payer: Address,
    funder: Address,
}

fn setup() -> T {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let usdc_id = env.register_stellar_asset_contract_v2(admin.clone());
    let usdc_addr = usdc_id.address();
    let token = TokenClient::new(&env, &usdc_addr);
    let token_admin = StellarAssetClient::new(&env, &usdc_addr);

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let funder = Address::generate(&env);

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    token_admin.mint(&payer, &(AMOUNT * 10));
    token_admin.mint(&funder, &(AMOUNT * 10));
    token_admin.mint(&contract.address, &(AMOUNT * 100));

    let xlm_admin = Address::generate(&env);
    let xlm_id = env.register_stellar_asset_contract_v2(xlm_admin);
    let eurc_admin = Address::generate(&env);
    let eurc_id = env.register_stellar_asset_contract_v2(eurc_admin);

    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), usdc_addr.clone(), eurc_id.address(), xlm_id.address(),));

    let mut info = env.ledger().get();
    info.timestamp = 1_700_000_000;
    env.ledger().set(info);

    T {
        env,
        contract,
        token,
        freelancer,
        payer,
        funder,
    }
}

fn submit(t: &T) -> u64 {
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(t.env.ledger().timestamp() + DUE_DATE_OFFSET),
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    )
}

fn advance(t: &T, seconds: u64) {
    let mut info = t.env.ledger().get();
    info.timestamp += seconds;
    t.env.ledger().set(info);
}

fn evidence_hash(env: &Env) -> BytesN<32> {
    BytesN::from_array(env, &[0xABu8; 32])
}

#[test]
fn submitted_at_is_recorded_on_submission_and_nothing_else_is() {
    let t = setup();
    let before = t.env.ledger().timestamp();
    let id = submit(&t);

    let ts = t.contract.get_invoice_lifecycle_timestamps(&id);
    assert_eq!(ts.submitted_at, Some(before));
    assert_eq!(ts.paid_at, None);
    assert_eq!(ts.disputed_at, None);
    assert_eq!(ts.defaulted_at, None);
    assert_eq!(ts.resolved_at, None);
}

#[test]
fn paid_at_is_recorded_only_on_the_completing_payment() {
    let t = setup();
    let id = submit(&t);
    t.contract.fund_invoice(&t.funder, &id, &AMOUNT, &false);

    let partial = AMOUNT / 3;
    t.contract.mark_paid(&id, &partial);
    let ts = t.contract.get_invoice_lifecycle_timestamps(&id);
    assert_eq!(ts.paid_at, None, "a partial payment never records paid_at");

    let paid_time = t.env.ledger().timestamp();
    t.contract.mark_paid(&id, &(AMOUNT - partial));
    let ts = t.contract.get_invoice_lifecycle_timestamps(&id);
    assert_eq!(ts.paid_at, Some(paid_time));
}

#[test]
fn a_rejected_transition_leaves_the_record_unchanged() {
    let t = setup();
    let id = submit(&t);
    t.contract.fund_invoice(&t.funder, &id, &AMOUNT, &false);

    let before = t.contract.get_invoice_lifecycle_timestamps(&id);

    // Overpayment is rejected before any state mutation.
    let result = t.contract.try_mark_paid(&id, &(AMOUNT + 1));
    assert!(result.is_err());

    let after = t.contract.get_invoice_lifecycle_timestamps(&id);
    assert_eq!(before, after);
}

#[test]
fn defaulted_at_survives_an_appeal_cycle_while_resolved_at_advances() {
    let t = setup();
    let id = submit(&t);
    t.contract.fund_invoice(&t.funder, &id, &AMOUNT, &false);

    advance(&t, DUE_DATE_OFFSET + 1);
    let default_time = t.env.ledger().timestamp();
    t.contract.claim_default(&t.funder, &id);

    let ts = t.contract.get_invoice_lifecycle_timestamps(&id);
    assert_eq!(ts.defaulted_at, Some(default_time));
    assert_eq!(ts.resolved_at, None);

    t.contract.appeal_default(&id, &evidence_hash(&t.env));

    advance(&t, 1);
    let resolve_time = t.env.ledger().timestamp();
    t.contract.resolve_appeal(&id, &true);

    let ts = t.contract.get_invoice_lifecycle_timestamps(&id);
    // The appeal being upheld still returns the invoice to `Defaulted`
    // (the reputational penalty is reversed, not the default itself), so
    // this must remain the *original* default time, not the appeal time.
    assert_eq!(
        ts.defaulted_at,
        Some(default_time),
        "an upheld appeal re-entering Defaulted is not a new default"
    );
    assert_eq!(ts.resolved_at, Some(resolve_time));
}

#[test]
fn disputed_at_and_resolved_at_are_recorded_across_a_dispute_cycle() {
    let t = setup();
    let id = submit(&t);

    let dispute_time = t.env.ledger().timestamp();
    t.contract
        .dispute_invoice(&id, &evidence_hash(&t.env));

    let ts = t.contract.get_invoice_lifecycle_timestamps(&id);
    assert_eq!(ts.disputed_at, Some(dispute_time));
    assert_eq!(ts.resolved_at, None);

    advance(&t, 1);
    let resolve_time = t.env.ledger().timestamp();
    let admin_resolution_hash = evidence_hash(&t.env);
    t.contract
        .resolve_dispute(&id, &admin_resolution_hash, &2);

    let ts = t.contract.get_invoice_lifecycle_timestamps(&id);
    assert_eq!(ts.disputed_at, Some(dispute_time));
    assert_eq!(ts.resolved_at, Some(resolve_time));

    // `dispute_invoice` has no "clear the dispute record" path today, so a
    // second dispute on the same invoice is rejected rather than advancing
    // disputed_at further -- documented, not fixed, in record_invoice_disputed.
    let result = t
        .contract
        .try_dispute_invoice(&id, &evidence_hash(&t.env));
    assert_eq!(result, Err(Ok(ContractError::AlreadyDisputed)));
    let ts_after = t.contract.get_invoice_lifecycle_timestamps(&id);
    assert_eq!(ts_after, ts);
}

#[test]
fn an_unknown_or_legacy_invoice_id_reads_back_all_none_without_trapping() {
    let t = setup();
    let never_submitted = 999_999u64;
    let ts = t.contract.get_invoice_lifecycle_timestamps(&never_submitted);
    assert_eq!(ts.submitted_at, None);
    assert_eq!(ts.paid_at, None);
    assert_eq!(ts.disputed_at, None);
    assert_eq!(ts.defaulted_at, None);
    assert_eq!(ts.resolved_at, None);
}

#[test]
fn the_view_does_not_mutate_storage() {
    let t = setup();
    let id = submit(&t);

    let first = t.contract.get_invoice_lifecycle_timestamps(&id);
    let second = t.contract.get_invoice_lifecycle_timestamps(&id);
    assert_eq!(first, second);

    // Confirms the invoice itself is untouched by repeated reads.
    let invoice_before = t.contract.get_invoice(&id);
    let _ = t.contract.get_invoice_lifecycle_timestamps(&id);
    let invoice_after = t.contract.get_invoice(&id);
    assert_eq!(invoice_before, invoice_after);
}
