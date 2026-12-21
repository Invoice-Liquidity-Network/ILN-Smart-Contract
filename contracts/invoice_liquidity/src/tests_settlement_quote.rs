//! Issue #1358 — settlement fee / net-payout quote.
//!
//! `quote_settlement` previews what `mark_paid` would do for a given
//! `(invoice_id, amount)` pair without moving any tokens or writing any
//! storage. This suite pins that the preview matches `mark_paid`'s real
//! outcome exactly, in both the partial- and completing-payment cases, and
//! that every rejection reason mirrors `mark_paid`'s own.
#![cfg(test)]

use super::*;
use soroban_sdk::{testutils::Address as _, vec, Address, Env};

const AMOUNT: i128 = 10_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

struct F {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    token: soroban_sdk::token::Client<'static>,
    token_id: Address,
    admin: Address,
    freelancer: Address,
    payer: Address,
    lp_a: Address,
}

fn setup() -> F {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let usdc_id = env.register_stellar_asset_contract_v2(admin.clone());
    let usdc_addr = usdc_id.address();
    let token = soroban_sdk::token::Client::new(&env, &usdc_addr);
    let token_admin = soroban_sdk::token::StellarAssetClient::new(&env, &usdc_addr);

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let lp_a = Address::generate(&env);

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    token_admin.mint(&payer, &(AMOUNT * 100));
    token_admin.mint(&lp_a, &(AMOUNT * 100));
    token_admin.mint(&contract.address, &(AMOUNT * 100));

    let xlm_admin = Address::generate(&env);
    let xlm_id = env.register_stellar_asset_contract_v2(xlm_admin);
    let eurc_admin = Address::generate(&env);
    let eurc_id = env.register_stellar_asset_contract_v2(eurc_admin);

    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), xlm_id.address(), usdc_addr.clone(), eurc_id.address(),));

    let mut info = env.ledger().get();
    info.timestamp = 1_700_000_000;
    env.ledger().set(info);

    F {
        env,
        contract,
        token,
        token_id: usdc_addr,
        admin,
        freelancer,
        payer,
        lp_a,
    }
}

fn advance_ledgers(env: &Env) {
    let mut info = env.ledger().get();
    info.sequence_number += 5_000;
    env.ledger().set(info);
}

fn set_flat_fee(t: &F, rate: u32) {
    advance_ledgers(&t.env);
    t.contract.update_fee_rate(&rate);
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
fn quote_for_a_partial_payment_has_zero_fee_and_payout() {
    let t = setup();
    set_flat_fee(&t, 250); // 2.5%
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);

    let partial = AMOUNT / 4;
    let quote = t.contract.quote_settlement(&id, &partial);

    assert_eq!(quote.invoice_id, id);
    assert_eq!(quote.gross_payment, partial);
    assert!(!quote.completes_invoice);
    assert_eq!(quote.protocol_fee, 0);
    assert_eq!(quote.net_payout, 0);
    assert_eq!(quote.remaining_after_payment, AMOUNT - partial);
}

#[test]
fn quote_for_the_completing_payment_matches_mark_paid_exactly() {
    let t = setup();
    set_flat_fee(&t, 250); // 2.5%
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);

    let quote = t.contract.quote_settlement(&id, &AMOUNT);
    assert!(quote.completes_invoice);
    assert_eq!(quote.remaining_after_payment, 0);

    let expected_fee = AMOUNT * 250 / 10_000;
    assert_eq!(quote.protocol_fee, expected_fee);
    assert_eq!(quote.net_payout, AMOUNT - expected_fee);

    // The quote must not have moved any tokens or mutated any state: taking
    // balance snapshots only now (after the read-only call) and comparing
    // them to the balances actually produced by the real settlement proves
    // the two paths agree exactly.
    let admin_before = t.token.balance(&t.admin);
    let lp_before = t.token.balance(&t.lp_a);
    let contract_before = t.token.balance(&t.contract.address);

    t.contract.mark_paid(&id, &AMOUNT);

    assert_eq!(t.token.balance(&t.admin), admin_before + quote.protocol_fee);
    assert_eq!(t.token.balance(&t.lp_a), lp_before + quote.net_payout);
    assert_eq!(t.token.balance(&t.contract.address), contract_before);
}

#[test]
fn quote_touches_no_storage_and_no_tokens() {
    let t = setup();
    set_flat_fee(&t, 250);
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);

    let admin_before = t.token.balance(&t.admin);
    let lp_before = t.token.balance(&t.lp_a);
    let contract_before = t.token.balance(&t.contract.address);
    let payer_before = t.token.balance(&t.payer);

    let _ = t.contract.quote_settlement(&id, &AMOUNT);
    let _ = t.contract.quote_settlement(&id, &(AMOUNT / 2));

    assert_eq!(t.token.balance(&t.admin), admin_before);
    assert_eq!(t.token.balance(&t.lp_a), lp_before);
    assert_eq!(t.token.balance(&t.contract.address), contract_before);
    assert_eq!(t.token.balance(&t.payer), payer_before);

    // A repeat quote for the same completing amount is identical -
    // confirms no hidden state (e.g. a cursor or counter) was advanced.
    let first = t.contract.quote_settlement(&id, &AMOUNT);
    let second = t.contract.quote_settlement(&id, &AMOUNT);
    assert_eq!(first, second);
}

#[test]
fn quote_rejects_non_positive_amount() {
    let t = setup();
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);

    let result = t.contract.try_quote_settlement(&id, &0);
    assert_eq!(result, Err(Ok(ContractError::InvalidAmount)));

    let result = t.contract.try_quote_settlement(&id, &-1);
    assert_eq!(result, Err(Ok(ContractError::InvalidAmount)));
}

#[test]
fn quote_rejects_unknown_invoice() {
    let t = setup();
    let result = t.contract.try_quote_settlement(&999, &AMOUNT);
    assert_eq!(result, Err(Ok(ContractError::InvoiceNotFound)));
}

#[test]
fn quote_rejects_unfunded_invoice_statuses() {
    let t = setup();

    // Pending: submitted, never funded at all.
    let pending_id = submit(&t, AMOUNT);
    let result = t.contract.try_quote_settlement(&pending_id, &AMOUNT);
    assert_eq!(result, Err(Ok(ContractError::NotFunded)));

    // PartiallyFunded: funded below the full amount.
    let partial_id = submit(&t, AMOUNT);
    t.contract
        .fund_invoice(&t.lp_a, &partial_id, &(AMOUNT / 2), &false);
    let result = t.contract.try_quote_settlement(&partial_id, &AMOUNT);
    assert_eq!(result, Err(Ok(ContractError::NotFunded)));
}

#[test]
fn quote_rejects_an_already_paid_invoice() {
    let t = setup();
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);
    t.contract.mark_paid(&id, &AMOUNT);

    let result = t.contract.try_quote_settlement(&id, &AMOUNT);
    assert_eq!(result, Err(Ok(ContractError::AlreadyPaid)));
}

#[test]
fn quote_rejects_a_cancelled_invoice() {
    let t = setup();
    let id = submit(&t, AMOUNT);
    t.contract.cancel_invoice(&id);

    let result = t.contract.try_quote_settlement(&id, &AMOUNT);
    assert_eq!(result, Err(Ok(ContractError::AlreadyCancelled)));
}

#[test]
fn quote_rejects_overpayment() {
    let t = setup();
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);

    let result = t.contract.try_quote_settlement(&id, &(AMOUNT + 1));
    assert_eq!(result, Err(Ok(ContractError::OverpaymentRejected)));
}

#[test]
fn quote_tracks_remaining_balance_across_successive_partial_payments() {
    let t = setup();
    set_flat_fee(&t, 250);
    let id = submit(&t, AMOUNT);
    t.contract.fund_invoice(&t.lp_a, &id, &AMOUNT, &false);

    let first_partial = AMOUNT / 3;
    let quote_one = t.contract.quote_settlement(&id, &first_partial);
    assert!(!quote_one.completes_invoice);
    assert_eq!(quote_one.remaining_after_payment, AMOUNT - first_partial);

    t.contract.mark_paid(&id, &first_partial);

    let remaining = AMOUNT - first_partial;
    let quote_two = t.contract.quote_settlement(&id, &remaining);
    assert!(quote_two.completes_invoice);
    assert_eq!(quote_two.remaining_after_payment, 0);
    let expected_fee = AMOUNT * 250 / 10_000;
    assert_eq!(quote_two.protocol_fee, expected_fee);
    assert_eq!(quote_two.net_payout, AMOUNT - expected_fee);
}
