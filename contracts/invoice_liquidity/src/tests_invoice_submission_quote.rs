//! Issue #1357 — read-only invoice submission quote
//! (`quote_invoice_submission`).
#![cfg(test)]

use super::*;
use crate::test::{setup, TestEnv};
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    Address,
};

const AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;
const MIN_INVOICE_DURATION: u64 = 24 * 60 * 60;

fn valid_due_date(t: &TestEnv) -> u64 {
    t.env.ledger().timestamp() + DUE_DATE_OFFSET
}

#[test]
fn valid_terms_return_all_ok_and_the_exact_accepted_terms() {
    let t = setup();
    let due_date = valid_due_date(&t);

    let quote = t.contract.quote_invoice_submission(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(quote.self_invoice_check, CheckOutcome::Ok);
    assert_eq!(quote.discount_check, CheckOutcome::Ok);
    assert_eq!(quote.volume_check, CheckOutcome::Ok);
    assert_eq!(quote.token_check, CheckOutcome::Ok);
    assert_eq!(quote.terms_check, CheckOutcome::Ok);
    assert_eq!(quote.payer_reputation, crate::constants::DEFAULT_PAYER_SCORE);

    let terms = quote.accepted_terms.to_option().expect("all checks passed");
    assert_eq!(terms.freelancer, t.freelancer);
    assert_eq!(terms.payer, t.payer);
    assert_eq!(terms.amount, AMOUNT);
    assert_eq!(terms.due_date, due_date);
    assert_eq!(terms.discount_rate, DISCOUNT_RATE);
    assert_eq!(terms.token, t.token.address);
}

#[test]
fn a_quoted_acceptance_reconciles_with_a_real_submission() {
    let t = setup();
    let due_date = valid_due_date(&t);

    let quote = t.contract.quote_invoice_submission(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );
    assert!(quote.accepted_terms.to_option().is_some(), "sanity: the quote accepted these terms");

    // The same terms, submitted for real, must actually succeed —
    // the quote and submit_invoice must never disagree.
    let result = t.contract.try_submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );
    assert!(result.is_ok());
}

#[test]
fn quote_requires_no_authorization() {
    // A fresh env with NO mocked auths at all — require_auth() anywhere in
    // this call path would panic.
    let env = soroban_sdk::Env::default();
    let admin = Address::generate(&env);
    let usdc = env.register_stellar_asset_contract_v2(admin.clone()).address();
    let eurc_admin = Address::generate(&env);
    let eurc = env.register_stellar_asset_contract_v2(eurc_admin).address();
    let xlm_admin = Address::generate(&env);
    let xlm = env.register_stellar_asset_contract_v2(xlm_admin).address();

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    // initialize() itself needs admin auth — mock only for this one call.
    env.mock_all_auths();
    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), usdc.clone(), eurc.clone(), xlm.clone(),));
    env.set_auths(&[]);

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let now = env.ledger().timestamp();

    // Does not panic despite zero mocked/real auths for this call.
    let quote = contract.quote_invoice_submission(
        &freelancer,
        &payer,
        &AMOUNT,
        &(now + DUE_DATE_OFFSET),
        &DISCOUNT_RATE,
        &usdc,
        &ReferralCode::None,
    );
    assert_eq!(quote.token_check, CheckOutcome::Ok);
}

#[test]
fn self_invoice_is_flagged_without_affecting_independent_checks() {
    let t = setup();
    let due_date = valid_due_date(&t);

    let quote = t.contract.quote_invoice_submission(
        &t.freelancer,
        &t.freelancer, // payer == freelancer
        &AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(
        quote.self_invoice_check,
        CheckOutcome::Failed(ContractError::SelfInvoice as u32)
    );
    assert_eq!(quote.discount_check, CheckOutcome::Ok);
    assert_eq!(quote.volume_check, CheckOutcome::Ok);
    assert_eq!(quote.token_check, CheckOutcome::Ok);
    assert_eq!(quote.terms_check, CheckOutcome::Ok);
    assert!(quote.accepted_terms.to_option().is_none());
}

#[test]
fn zero_discount_rate_fails_only_the_discount_check() {
    let t = setup();
    let due_date = valid_due_date(&t);

    let quote = t.contract.quote_invoice_submission(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &due_date,
        &0,
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(
        quote.discount_check,
        CheckOutcome::Failed(ContractError::InvalidDiscountRate as u32)
    );
    assert_eq!(quote.self_invoice_check, CheckOutcome::Ok);
    assert_eq!(quote.volume_check, CheckOutcome::Ok);
    assert_eq!(quote.token_check, CheckOutcome::Ok);
    assert!(quote.accepted_terms.to_option().is_none());
}

#[test]
fn amount_below_the_token_decimal_floor_fails_the_terms_check() {
    let t = setup();
    let due_date = valid_due_date(&t);

    let quote = t.contract.quote_invoice_submission(
        &t.freelancer,
        &t.payer,
        &1, // far below USDC's registered-decimals floor
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(
        quote.terms_check,
        CheckOutcome::Failed(ContractError::InvalidAmount as u32)
    );
    assert_eq!(quote.self_invoice_check, CheckOutcome::Ok);
    assert_eq!(quote.discount_check, CheckOutcome::Ok);
    assert_eq!(quote.token_check, CheckOutcome::Ok);
    assert!(quote.accepted_terms.to_option().is_none());
}

#[test]
fn a_due_date_too_soon_fails_the_terms_check() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + (MIN_INVOICE_DURATION / 2);

    let quote = t.contract.quote_invoice_submission(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(
        quote.terms_check,
        CheckOutcome::Failed(ContractError::DueDateTooSoon as u32)
    );
    assert!(quote.accepted_terms.to_option().is_none());
}

#[test]
fn an_unapproved_token_fails_the_token_check() {
    let t = setup();
    let due_date = valid_due_date(&t);
    let foreign_token = Address::generate(&t.env);

    let quote = t.contract.quote_invoice_submission(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &foreign_token,
        &ReferralCode::None,
    );

    assert_eq!(
        quote.token_check,
        CheckOutcome::Failed(ContractError::Unauthorized as u32)
    );
    assert!(quote.accepted_terms.to_option().is_none());
}
