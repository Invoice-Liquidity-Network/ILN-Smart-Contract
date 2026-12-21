//! Issue #1390 — a dedicated protocol-fee recipient, separate from Admin.
//!
//! `mark_paid` resolves the fee destination via `get_fee_recipient_address`:
//! the configured `FeeRecipient` if one has been set, otherwise Admin
//! (backwards-compatible default). A configured recipient that cannot
//! receive the token is escrowed via the existing `pay_or_escrow` path
//! (Issue #1072), not stranded.
#![cfg(test)]

use super::*;
use soroban_sdk::{
    testutils::{Address as _, IssuerFlags, Ledger},
    token::{Client as TokenClient, StellarAssetClient},
    Address, Env, IntoVal,
};

const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;
const AMOUNT: i128 = 1_000_000_000;

struct T {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    admin: Address,
    freelancer: Address,
    payer: Address,
    lp: Address,
    token: Address,
    sac: StellarAssetClient<'static>,
    tc: TokenClient<'static>,
}

/// Mirrors `tests_token_safety::setup` — a SAC with AUTH_REVOCABLE set
/// before any balance exists, so any balance (including a configured fee
/// recipient's) is freezable.
fn setup() -> T {
    let env = Env::default();
    env.mock_all_auths();

    let issuer_admin = Address::generate(&env);
    let sac_contract = env.register_stellar_asset_contract_v2(issuer_admin);
    sac_contract.issuer().set_flag(IssuerFlags::RevocableFlag);
    let token = sac_contract.address();
    let sac = StellarAssetClient::new(&env, &token);
    let tc = TokenClient::new(&env, &token);

    let admin = Address::generate(&env);
    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let lp = Address::generate(&env);
    sac.mint(&payer, &(AMOUNT * 10));
    sac.mint(&lp, &(AMOUNT * 10));

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);
    let eurc = Address::generate(&env);
    let xlm = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), token.clone(), eurc.clone(), xlm.clone(),));

    let mut info = env.ledger().get();
    info.timestamp = 1_700_000_000;
    info.sequence_number += crate::constants::DEFAULT_RATE_LIMIT_LEDGERS as u32;
    env.ledger().set(info);

    T {
        env,
        contract,
        admin,
        freelancer,
        payer,
        lp,
        token,
        sac,
        tc,
    }
}

fn submit(t: &T) -> u64 {
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(t.env.ledger().timestamp() + DUE_DATE_OFFSET),
        &DISCOUNT_RATE,
        &t.token,
        &ReferralCode::None,
    )
}

fn funded(t: &T) -> u64 {
    let id = submit(t);
    t.contract.fund_invoice(&t.lp, &id, &AMOUNT, &false);
    id
}

fn advance_rate_limit(t: &T) {
    let mut info = t.env.ledger().get();
    info.sequence_number += crate::constants::ECONOMIC_PARAM_COOLDOWN_LEDGERS as u32 + 1;
    t.env.ledger().set(info);
}

#[test]
fn defaults_to_admin_when_unset() {
    let t = setup();
    assert_eq!(t.contract.get_fee_recipient_address(), Some(t.admin.clone()));
}

#[test]
fn admin_can_configure_a_dedicated_fee_recipient() {
    let t = setup();
    let treasury = Address::generate(&t.env);

    t.contract.set_fee_recipient(&treasury);

    assert_eq!(t.contract.get_fee_recipient_address(), Some(treasury));
}

#[test]
fn mark_paid_routes_the_fee_to_the_configured_recipient_instead_of_admin() {
    let t = setup();
    t.contract.update_fee_rate(&100); // 1%
    let treasury = Address::generate(&t.env);
    advance_rate_limit(&t);
    t.contract.set_fee_recipient(&treasury);

    let id = funded(&t);
    let admin_before = t.tc.balance(&t.admin);
    let treasury_before = t.tc.balance(&treasury);

    t.contract.mark_paid(&id, &AMOUNT);

    let fee = AMOUNT / 100;
    assert_eq!(t.tc.balance(&treasury), treasury_before + fee);
    assert_eq!(
        t.tc.balance(&t.admin),
        admin_before,
        "admin must not receive the fee once a dedicated recipient is configured"
    );
}

#[test]
fn a_frozen_fee_recipient_is_escrowed_instead_of_stranding_the_fee() {
    let t = setup();
    t.contract.update_fee_rate(&100); // 1%
    let treasury = Address::generate(&t.env);
    advance_rate_limit(&t);
    t.contract.set_fee_recipient(&treasury);
    t.sac.set_authorized(&treasury, &false);

    let id = funded(&t);
    t.contract.mark_paid(&id, &AMOUNT);

    let fee = AMOUNT / 100;
    assert_eq!(t.contract.get_invoice(&id).status, InvoiceStatus::Paid);
    assert_eq!(t.contract.get_pending_payout(&treasury, &t.token), fee);
    assert_eq!(t.tc.balance(&treasury), 0);

    // Claimable once re-authorized — the fee was never stranded.
    t.sac.set_authorized(&treasury, &true);
    assert_eq!(t.contract.claim_pending_payout(&treasury, &t.token), fee);
    assert_eq!(t.tc.balance(&treasury), fee);
}

#[test]
fn only_admin_can_set_the_fee_recipient() {
    // Scoped MockAuth (not mock_all_auths) so only `imposter`'s auth is
    // satisfied — `require_admin`'s `admin.require_auth()` then fails,
    // matching the existing access-control suite's convention
    // (tests_access_control.rs).
    let env = Env::default();
    let admin = Address::generate(&env);
    let token_admin = Address::generate(&env);
    let token = env
        .register_stellar_asset_contract_v2(token_admin)
        .address();
    let xlm = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();

    let contract_id = Address::generate(&env);
    let client = InvoiceLiquidityContractClient::new(&env, &contract_id);
    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), token.clone(), token.clone(), xlm.clone(),));

    let imposter = Address::generate(&env);
    let treasury = Address::generate(&env);
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &imposter,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &client.address,
            fn_name: "set_fee_recipient",
            args: (treasury.clone(),).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    let res = client.try_set_fee_recipient(&treasury);
    assert!(res.is_err(), "set_fee_recipient should fail for a non-admin caller");
    assert_eq!(client.get_fee_recipient_address(), Some(admin));
}

#[test]
fn rejects_the_contracts_own_address_as_fee_recipient() {
    let t = setup();
    assert_eq!(
        t.contract.try_set_fee_recipient(&t.contract.address),
        Err(Ok(ContractError::InvalidFeeRecipient))
    );
    assert_eq!(t.contract.get_fee_recipient_address(), Some(t.admin));
}

#[test]
fn setting_the_fee_recipient_emits_fee_recipient_changed() {
    let t = setup();
    let treasury = Address::generate(&t.env);
    t.env.events().all();

    t.contract.set_fee_recipient(&treasury);

    let events = t.env.events().all();
    let matching: std::vec::Vec<_> = events
        .iter()
        .filter(|e| std::format!("{:?}", e).contains("fee_recipient_changed"))
        .collect();
    assert_eq!(matching.len(), 1);
    let rendered = std::format!("{:?}", matching[0]);
    assert!(rendered.contains("FeeRecipientChanged"));
}
