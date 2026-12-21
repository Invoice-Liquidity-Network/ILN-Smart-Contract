//! Issue #1359 — expose LP yield calculation inputs with claimable amount
//! (`get_funder_yield_breakdown`).
#![cfg(test)]

use super::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::{Client as TokenClient, StellarAssetClient},
    Address, Env,
};

const AMOUNT: i128 = 10_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

struct F {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    token: TokenClient<'static>,
    token_id: Address,
    freelancer: Address,
    payer: Address,
    lp_a: Address,
    lp_b: Address,
}

fn setup() -> F {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let usdc_id = env.register_stellar_asset_contract_v2(admin.clone());
    let usdc_addr = usdc_id.address();
    let token = TokenClient::new(&env, &usdc_addr);
    let token_admin = StellarAssetClient::new(&env, &usdc_addr);

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let lp_a = Address::generate(&env);
    let lp_b = Address::generate(&env);

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    token_admin.mint(&payer, &(AMOUNT * 100));
    token_admin.mint(&lp_a, &(AMOUNT * 100));
    token_admin.mint(&lp_b, &(AMOUNT * 100));
    token_admin.mint(&contract.address, &(AMOUNT * 100));

    let xlm_admin = Address::generate(&env);
    let xlm_id = env.register_stellar_asset_contract_v2(xlm_admin);
    let eurc_admin = Address::generate(&env);
    let eurc_id = env.register_stellar_asset_contract_v2(eurc_admin);
    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), usdc_addr.clone(), eurc_id.address(), xlm_id.address(),));

    let mut info = env.ledger().get();
    info.timestamp = 1_700_000_000;
    env.ledger().set(info);

    F {
        env,
        contract,
        token,
        token_id: usdc_addr,
        freelancer,
        payer,
        lp_a,
        lp_b,
    }
}

fn submit(t: &F, amount: i128) -> u64 {
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &amount,
        &(t.env.ledger().timestamp() + DUE_DATE_OFFSET),
        &DISCOUNT_RATE,
        &t.token_id,
        &ReferralCode::None,
    )
}

#[test]
fn before_paid_every_funder_has_zero_gross_yield_and_zero_claimable() {
    let t = setup();
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &(AMOUNT / 2), &false);
    t.contract.fund_invoice(&t.lp_b, &id, &(AMOUNT / 2), &false);

    let breakdown_a = t.contract.get_funder_yield_breakdown(&id, &t.lp_a);
    let breakdown_b = t.contract.get_funder_yield_breakdown(&id, &t.lp_b);

    assert_eq!(breakdown_a.principal_share, AMOUNT / 2);
    assert_eq!(breakdown_a.gross_yield, 0);
    assert_eq!(breakdown_a.claimable_amount, 0);
    assert_eq!(breakdown_a.fee, 0);
    assert_eq!(breakdown_b.principal_share, AMOUNT / 2);
    assert_eq!(breakdown_b.gross_yield, 0);
    assert_eq!(breakdown_b.claimable_amount, 0);
}

#[test]
fn after_paid_two_equal_funders_split_the_yield_evenly_with_no_remainder() {
    let t = setup();
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &(AMOUNT / 2), &false);
    t.contract.fund_invoice(&t.lp_b, &id, &(AMOUNT / 2), &false);
    t.contract.mark_paid(&id, &AMOUNT);

    let total_yield = t.contract.claim_yield(&id);
    let breakdown_a = t.contract.get_funder_yield_breakdown(&id, &t.lp_a);
    let breakdown_b = t.contract.get_funder_yield_breakdown(&id, &t.lp_b);

    // Exact 50/50 split of a yield total that happens to divide evenly —
    // no rounding dust on either side, and the two halves reconcile
    // exactly to claim_yield's own total.
    assert_eq!(breakdown_a.gross_yield, total_yield / 2);
    assert_eq!(breakdown_b.gross_yield, total_yield / 2);
    assert_eq!(breakdown_a.gross_yield + breakdown_b.gross_yield, total_yield);
    assert_eq!(breakdown_a.rounding_remainder, 0);
    assert_eq!(breakdown_b.rounding_remainder, 0);
    assert_eq!(breakdown_a.claimable_amount, breakdown_a.gross_yield);
}

#[test]
fn an_uneven_split_still_conserves_the_total_within_rounding_dust() {
    let t = setup();
    // 1/3 vs 2/3 split, deliberately not evenly divisible.
    let third = AMOUNT / 3;
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &third, &false);
    t.contract.fund_invoice(&t.lp_b, &id, &(AMOUNT - third), &false);
    t.contract.mark_paid(&id, &AMOUNT);

    let total_yield = t.contract.claim_yield(&id);
    let breakdown_a = t.contract.get_funder_yield_breakdown(&id, &t.lp_a);
    let breakdown_b = t.contract.get_funder_yield_breakdown(&id, &t.lp_b);

    // Each share truncates down independently, so the sum can fall short
    // of the total by at most a few units of dust — never exceed it.
    let reconciled = breakdown_a.gross_yield + breakdown_b.gross_yield;
    assert!(reconciled <= total_yield);
    assert!(total_yield - reconciled < 10);
}

#[test]
fn a_single_funder_who_fully_funded_gets_the_entire_yield() {
    let t = setup();
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);
    t.contract.mark_paid(&id, &AMOUNT);

    let total_yield = t.contract.claim_yield(&id);
    let breakdown = t.contract.get_funder_yield_breakdown(&id, &t.lp_a);

    assert_eq!(breakdown.principal_share, AMOUNT);
    assert_eq!(breakdown.gross_yield, total_yield);
    assert_eq!(breakdown.claimable_amount, total_yield);
    assert_eq!(breakdown.rounding_remainder, 0);
}

#[test]
fn an_address_that_never_funded_the_invoice_is_rejected() {
    let t = setup();
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);

    let stranger = Address::generate(&t.env);
    let result = t.contract.try_get_funder_yield_breakdown(&id, &stranger);

    assert_eq!(result, Err(Ok(ContractError::NotAFunder)));
}

#[test]
fn an_unknown_invoice_id_is_rejected() {
    let t = setup();
    let result = t.contract.try_get_funder_yield_breakdown(&999_999, &t.lp_a);
    assert_eq!(result, Err(Ok(ContractError::InvoiceNotFound)));
}
