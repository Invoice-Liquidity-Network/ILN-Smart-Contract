//! Issue #1363 — per-token outstanding-principal counter.
//!
//! `get_outstanding_principal(token)` tracks funded capital per token that
//! has not yet been repaid or refunded. This suite pins: funding increases
//! it, settlement (partial or completing) decreases it by exactly the
//! gross payment, cancelling a partially-funded invoice decreases it by
//! the refunded tranche, totals stay isolated per token and reconcile with
//! the live invoice set, a rejected transition leaves it unchanged, and an
//! untouched token reads back `0`.
#![cfg(test)]

use super::*;
use soroban_sdk::{testutils::Address as _, token::StellarAssetClient, Address, Env};

const AMOUNT: i128 = 10_000_000;
const DISCOUNT_RATE: u32 = 0;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

struct F {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    token_a: Address,
    token_b: Address,
    freelancer: Address,
    payer: Address,
    lp_a: Address,
}

fn setup() -> F {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let token_a_id = env.register_stellar_asset_contract_v2(admin.clone());
    let token_a = token_a_id.address();
    let token_a_admin = StellarAssetClient::new(&env, &token_a);

    let token_b_admin_addr = Address::generate(&env);
    let token_b_id = env.register_stellar_asset_contract_v2(token_b_admin_addr);
    let token_b = token_b_id.address();
    let token_b_admin = StellarAssetClient::new(&env, &token_b);

    let xlm_admin = Address::generate(&env);
    let xlm_id = env.register_stellar_asset_contract_v2(xlm_admin);

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let lp_a = Address::generate(&env);

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    token_a_admin.mint(&lp_a, &(AMOUNT * 100));
    token_b_admin.mint(&lp_a, &(AMOUNT * 100));
    token_a_admin.mint(&contract.address, &(AMOUNT * 100));
    token_b_admin.mint(&contract.address, &(AMOUNT * 100));

    // All three constructor addresses become allowlisted tokens (whichever
    // named slot they fill), so `token_a` and `token_b` are both usable.
    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), token_a.clone(), token_b.clone(), xlm_id.address(),));

    let mut info = env.ledger().get();
    info.timestamp = 1_700_000_000;
    env.ledger().set(info);

    F {
        env,
        contract,
        token_a,
        token_b,
        freelancer,
        payer,
        lp_a,
    }
}

fn submit(t: &F, amount: i128, token: &Address) -> u64 {
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &amount,
        &(t.env.ledger().timestamp() + DUE_DATE_OFFSET),
        &DISCOUNT_RATE,
        token,
        &ReferralCode::None,
    )
}

#[test]
fn untouched_token_reads_back_zero() {
    let t = setup();
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), 0);
    // A token never passed to `initialize` or used at all is still a valid
    // query and must not trap.
    let never_used = Address::generate(&t.env);
    assert_eq!(t.contract.get_outstanding_principal(&never_used), 0);
}

#[test]
fn funding_increases_outstanding_principal_by_the_tranche() {
    let t = setup();
    let id = submit(&t, AMOUNT, &t.token_a);

    let partial = AMOUNT / 4;
    t.contract.fund_invoice(&t.lp_a, &id, &partial, &false);
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), partial);

    // Completing the funding adds the remaining tranche, not the full
    // invoice amount again.
    t.contract
        .fund_invoice(&t.lp_a, &id, &(AMOUNT - partial), &false);
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), AMOUNT);
}

#[test]
fn settlement_decreases_outstanding_principal_by_the_gross_payment() {
    let t = setup();
    let id = submit(&t, AMOUNT, &t.token_a);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), AMOUNT);

    let partial_payment = AMOUNT / 3;
    t.contract.mark_paid(&id, &partial_payment);
    assert_eq!(
        t.contract.get_outstanding_principal(&t.token_a),
        AMOUNT - partial_payment
    );

    t.contract.mark_paid(&id, &(AMOUNT - partial_payment));
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), 0);
}

#[test]
fn cancelling_a_partially_funded_invoice_decreases_outstanding_principal() {
    let t = setup();
    let id = submit(&t, AMOUNT, &t.token_a);
    let partial = AMOUNT / 2;
    t.contract.fund_invoice(&t.lp_a, &id, &partial, &false);
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), partial);

    t.contract.cancel_invoice(&id);
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), 0);
}

#[test]
fn totals_stay_isolated_per_token_and_reconcile_with_live_invoices() {
    let t = setup();

    let id_a1 = submit(&t, AMOUNT, &t.token_a);
    t.contract.fund_invoice(&t.lp_a, &id_a1, &AMOUNT, &false);

    let id_a2 = submit(&t, AMOUNT, &t.token_a);
    let a2_partial = AMOUNT / 5;
    t.contract.fund_invoice(&t.lp_a, &id_a2, &a2_partial, &false);

    let id_b1 = submit(&t, AMOUNT, &t.token_b);
    t.contract.fund_invoice(&t.lp_a, &id_b1, &AMOUNT, &false);

    // token_a holds id_a1 (fully funded, untouched) + id_a2 (partial).
    assert_eq!(
        t.contract.get_outstanding_principal(&t.token_a),
        AMOUNT + a2_partial
    );
    // token_b is unaffected by any token_a activity.
    assert_eq!(t.contract.get_outstanding_principal(&t.token_b), AMOUNT);

    // Settling id_a1 only moves the token_a total, never token_b's.
    t.contract.mark_paid(&id_a1, &AMOUNT);
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), a2_partial);
    assert_eq!(t.contract.get_outstanding_principal(&t.token_b), AMOUNT);
}

#[test]
fn a_rejected_transition_leaves_outstanding_principal_unchanged() {
    let t = setup();
    let id = submit(&t, AMOUNT, &t.token_a);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);
    let before = t.contract.get_outstanding_principal(&t.token_a);

    // Overpayment is rejected before any state mutation.
    let result = t.contract.try_mark_paid(&id, &(AMOUNT + 1));
    assert!(result.is_err());
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), before);

    // Funding a nonexistent invoice is rejected before any state mutation.
    let result = t.contract.try_fund_invoice(&t.lp_a, &999, &AMOUNT, &false);
    assert!(result.is_err());
    assert_eq!(t.contract.get_outstanding_principal(&t.token_a), before);
}
