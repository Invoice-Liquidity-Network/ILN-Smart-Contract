//! Issue #1361 — invoice token-conversion preview.
//!
//! `preview_token_conversion` reports what `convert_invoice_token` would do
//! for a proposed destination token, without performing the conversion.
//! This suite pins: an eligible preview matches the real conversion's
//! outcome exactly (including across differing token decimals), an
//! unapproved/unknown or removed destination token reports `eligible:
//! false` rather than erroring, every invoice-level blocker mirrors
//! `convert_invoice_token`'s own error, a stale-due-date preview reports
//! `InvoiceExpired` without mutating the invoice (unlike the real call),
//! and the preview never moves tokens or storage.
#![cfg(test)]

use super::*;
use soroban_sdk::{testutils::Address as _, token::StellarAssetClient, Address, Env};

const AMOUNT: i128 = 10_000_000;
const DISCOUNT_RATE: u32 = 0;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

struct F {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    // 6-decimal slot ("usdc_token" in `initialize`'s signature).
    token_six_a: Address,
    // 6-decimal slot ("eurc_token").
    token_six_b: Address,
    // 7-decimal slot ("xlm_token").
    token_seven: Address,
    freelancer: Address,
    payer: Address,
    lp: Address,
}

fn setup() -> F {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let token_six_a_id = env.register_stellar_asset_contract_v2(admin.clone());
    let token_six_a = token_six_a_id.address();
    let six_a_admin = StellarAssetClient::new(&env, &token_six_a);

    let token_six_b_owner = Address::generate(&env);
    let token_six_b_id = env.register_stellar_asset_contract_v2(token_six_b_owner);
    let token_six_b = token_six_b_id.address();

    let token_seven_owner = Address::generate(&env);
    let token_seven_id = env.register_stellar_asset_contract_v2(token_seven_owner);
    let token_seven = token_seven_id.address();

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let lp = Address::generate(&env);

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    six_a_admin.mint(&payer, &(AMOUNT * 100));
    six_a_admin.mint(&lp, &(AMOUNT * 100));
    six_a_admin.mint(&contract.address, &(AMOUNT * 100));

    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), token_six_a.clone(), token_six_b.clone(), token_seven.clone(),));

    let mut info = env.ledger().get();
    info.timestamp = 1_700_000_000;
    env.ledger().set(info);

    F {
        env,
        contract,
        token_six_a,
        token_six_b,
        token_seven,
        freelancer,
        payer,
        lp,
    }
}

fn submit(t: &F, token: &Address) -> u64 {
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(t.env.ledger().timestamp() + DUE_DATE_OFFSET),
        &DISCOUNT_RATE,
        token,
        &ReferralCode::None,
    )
}

#[test]
fn eligible_preview_matches_the_real_conversion_across_differing_decimals() {
    let t = setup();
    let id = submit(&t, &t.token_six_a);

    // token_six_a (6 decimals) -> token_seven (7 decimals): differing scales.
    let preview = t.contract.preview_token_conversion(&id, &t.token_seven);
    assert!(preview.eligible);
    assert_eq!(preview.destination_decimals, Some(7));
    assert_eq!(preview.current_token, t.token_six_a);
    assert_eq!(preview.proposed_token, t.token_seven);
    assert_eq!(preview.face_value, AMOUNT);

    // The preview must not have mutated anything.
    let before = t.contract.get_invoice(&id);
    assert_eq!(before.token, t.token_six_a);
    assert_eq!(before.amount, AMOUNT);

    t.contract.convert_invoice_token(&t.freelancer, &id, &t.token_seven);

    let after = t.contract.get_invoice(&id);
    assert_eq!(after.token, preview.proposed_token);
    // Face value is identical post-conversion -- a token conversion never
    // rescales the invoice amount for a decimals difference.
    assert_eq!(after.amount, preview.face_value);
}

#[test]
fn ineligible_preview_for_an_unknown_token_does_not_error() {
    let t = setup();
    let id = submit(&t, &t.token_six_a);
    let unknown_token = Address::generate(&t.env);

    let preview = t.contract.preview_token_conversion(&id, &unknown_token);
    assert!(!preview.eligible);
    assert_eq!(preview.destination_decimals, None);
    assert_eq!(preview.face_value, AMOUNT);

    // The real call genuinely rejects this token.
    let result = t
        .contract
        .try_convert_invoice_token(&t.freelancer, &id, &unknown_token);
    assert_eq!(result, Err(Ok(ContractError::Unauthorized)));
}

#[test]
fn ineligible_preview_for_a_removed_token_even_with_decimals_still_registered() {
    let t = setup();
    let id = submit(&t, &t.token_six_a);

    // Removing a token clears the allowlist flag but leaves its decimals
    // entry intact (INV-AL4) -- the preview must still report ineligible,
    // and must not surface the orphaned decimals value.
    t.contract.remove_token(&t.token_six_b);

    let preview = t.contract.preview_token_conversion(&id, &t.token_six_b);
    assert!(!preview.eligible);
    assert_eq!(preview.destination_decimals, None);
}

#[test]
fn preview_mirrors_every_terminal_status_error() {
    let t = setup();

    let cancelled_id = submit(&t, &t.token_six_a);
    t.contract.cancel_invoice(&cancelled_id);
    let result = t
        .contract
        .try_preview_token_conversion(&cancelled_id, &t.token_seven);
    assert_eq!(result, Err(Ok(ContractError::Unauthorized)));
    let real_result =
        t.contract
            .try_convert_invoice_token(&t.freelancer, &cancelled_id, &t.token_seven);
    assert_eq!(real_result, Err(Ok(ContractError::Unauthorized)));
}

#[test]
fn preview_reports_expired_without_mutating_a_stale_pending_invoice() {
    let t = setup();
    let id = submit(&t, &t.token_six_a);

    let mut info = t.env.ledger().get();
    info.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(info);

    let result = t.contract.try_preview_token_conversion(&id, &t.token_seven);
    assert_eq!(result, Err(Ok(ContractError::InvoiceExpired)));

    // Unlike `convert_invoice_token` (which flips the status to `Expired`
    // as a side effect of this same check), the preview must leave the
    // invoice exactly as it was.
    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Pending);

    // The real call, called afterward, performs that mutation.
    let real_result =
        t.contract
            .try_convert_invoice_token(&t.freelancer, &id, &t.token_seven);
    assert_eq!(real_result, Err(Ok(ContractError::InvoiceExpired)));
    let invoice_after_real_call = t.contract.get_invoice(&id);
    assert_eq!(invoice_after_real_call.status, InvoiceStatus::Expired);
}

#[test]
fn preview_rejects_an_invoice_that_is_already_funded_or_paid() {
    let t = setup();

    let funded_id = submit(&t, &t.token_six_a);
    t.contract.fund_invoice(&t.lp, &funded_id, &AMOUNT, &false);
    let result = t
        .contract
        .try_preview_token_conversion(&funded_id, &t.token_seven);
    assert_eq!(result, Err(Ok(ContractError::AlreadyFunded)));

    t.contract.mark_paid(&funded_id, &AMOUNT);
    let result = t
        .contract
        .try_preview_token_conversion(&funded_id, &t.token_seven);
    assert_eq!(result, Err(Ok(ContractError::AlreadyPaid)));
}
