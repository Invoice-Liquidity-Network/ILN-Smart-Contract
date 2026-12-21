//! Tests for Issue #pause-checks — expire_invoice and appeal_default pause guards
//!
//! Scenarios covered:
//!  - expire_invoice returns ContractPaused when contract is paused
//!  - expire_invoice succeeds when contract is unpaused
//!  - appeal_default returns ContractPaused when contract is paused
//!  - appeal_default succeeds when contract is unpaused
//!  - Pausing and then unpausing restores normal operation for both functions
//!
//! Issue #1381 additionally covers the pause guard on the *cross-contract*
//! distribution hooks: while paused, `fund_invoice` / `mark_paid` must return
//! `ContractPaused`, make ZERO calls into the configured distribution contract,
//! and leave the invoice state unchanged; the unpaused controls must reach the
//! hook and produce exactly one accounting update.

#![cfg(test)]

use super::*;
use soroban_sdk::{
    contract, contractimpl, contracttype,
    testutils::{Address as _, Ledger},
    token::{Client as TokenClient, StellarAssetClient},
    Address, BytesN, Env,
};

/// Issue #1381: a distribution mock that counts how many times each hook was
/// invoked and records the last amount it was credited, so a test can prove the
/// pause guard skips the cross-contract call entirely.
#[contracttype]
enum DistKey {
    LpVolume,
    LpCalls,
    SettlementCalls,
    LastSettledOnTime,
}

#[contract]
struct CountingDistribution;

#[contractimpl]
impl CountingDistribution {
    pub fn interface_version(_env: Env) -> u32 {
        crate::SUPPORTED_DISTRIBUTION_INTERFACE_VERSION
    }

    pub fn accrue_lp(env: Env, _lp: Address, amount_usdc_equivalent: i128) {
        let volume: i128 = env
            .storage()
            .persistent()
            .get(&DistKey::LpVolume)
            .unwrap_or(0);
        env.storage()
            .persistent()
            .set(&DistKey::LpVolume, &(volume + amount_usdc_equivalent));
        let calls: u32 = env
            .storage()
            .persistent()
            .get(&DistKey::LpCalls)
            .unwrap_or(0);
        env.storage()
            .persistent()
            .set(&DistKey::LpCalls, &(calls + 1));
    }

    pub fn accrue_settlement(
        env: Env,
        _freelancer: Address,
        _payer: Address,
        settled_on_time: bool,
    ) {
        let calls: u32 = env
            .storage()
            .persistent()
            .get(&DistKey::SettlementCalls)
            .unwrap_or(0);
        env.storage()
            .persistent()
            .set(&DistKey::SettlementCalls, &(calls + 1));
        env.storage()
            .persistent()
            .set(&DistKey::LastSettledOnTime, &settled_on_time);
    }

    pub fn lp_volume(env: Env) -> i128 {
        env.storage()
            .persistent()
            .get(&DistKey::LpVolume)
            .unwrap_or(0)
    }

    pub fn lp_calls(env: Env) -> u32 {
        env.storage()
            .persistent()
            .get(&DistKey::LpCalls)
            .unwrap_or(0)
    }

    pub fn settlement_calls(env: Env) -> u32 {
        env.storage()
            .persistent()
            .get(&DistKey::SettlementCalls)
            .unwrap_or(0)
    }

    pub fn last_settled_on_time(env: Env) -> bool {
        env.storage()
            .persistent()
            .get(&DistKey::LastSettledOnTime)
            .unwrap_or(false)
    }
}

const INVOICE_AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30; // 30 days

struct PauseTestEnv {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    token: TokenClient<'static>,
    admin: Address,
    freelancer: Address,
    payer: Address,
    funder: Address,
}

fn setup_pause() -> PauseTestEnv {
    let env = Env::default();
    env.mock_all_auths();

    let usdc_admin = Address::generate(&env);
    let usdc_id = env.register_stellar_asset_contract_v2(usdc_admin.clone());
    let usdc_addr = usdc_id.address();

    let token = TokenClient::new(&env, &usdc_addr);
    let token_admin = StellarAssetClient::new(&env, &usdc_addr);

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let funder = Address::generate(&env);

    token_admin.mint(&funder, &(INVOICE_AMOUNT * 10));
    token_admin.mint(&payer, &(INVOICE_AMOUNT * 10));

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);
    token_admin.mint(&contract.address, &(INVOICE_AMOUNT * 100));

    let xlm_admin = Address::generate(&env);
    let xlm_id = env.register_stellar_asset_contract_v2(xlm_admin);
    let xlm_addr = xlm_id.address();
    let eurc_addr = Address::generate(&env);

    env.register_at(
        &contract_id,
        InvoiceLiquidityContract,
        (usdc_admin.clone(), usdc_addr.clone(), eurc_addr.clone(), xlm_addr.clone()),
    );

    let mut ledger = env.ledger().get();
    ledger.timestamp = 1_700_000_000;
    env.ledger().set(ledger);

    PauseTestEnv {
        env,
        contract,
        token,
        admin: usdc_admin,
        freelancer,
        payer,
        funder,
    }
}

fn submit_invoice_pause(t: &PauseTestEnv) -> u64 {
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    )
}

/// Submit an invoice, fund it, then advance time past due_date so it can be
/// claimed as a default. Returns the invoice id.
fn make_defaulted_invoice(t: &PauseTestEnv) -> u64 {
    let id = submit_invoice_pause(t);

    // Fund the invoice.
    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    // Advance past the due date.
    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    // Claim the default.
    t.contract.claim_default(&t.funder, &id);

    id
}

fn evidence_hash(env: &Env) -> BytesN<32> {
    BytesN::from_array(env, &[1u8; 32])
}

// ── expire_invoice pause check ────────────────────────────────────────────────

#[test]
fn test_expire_invoice_fails_when_paused() {
    let t = setup_pause();
    let id = submit_invoice_pause(&t);

    // Advance past due date so expiry would otherwise succeed.
    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    // Pause the contract.
    t.contract.pause();

    let result = t.contract.try_expire_invoice(&id);
    assert_eq!(
        result,
        Err(Ok(ContractError::ContractPaused)),
        "expire_invoice must return ContractPaused when contract is paused"
    );
}

#[test]
fn test_expire_invoice_succeeds_when_not_paused() {
    let t = setup_pause();
    let id = submit_invoice_pause(&t);

    // Advance past due date.
    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    // Contract is NOT paused — must succeed.
    let result = t.contract.try_expire_invoice(&id);
    assert!(
        result.is_ok(),
        "expire_invoice should succeed when not paused"
    );

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Expired);
}

#[test]
fn test_expire_invoice_succeeds_after_unpause() {
    let t = setup_pause();
    let id = submit_invoice_pause(&t);

    // Advance past due date.
    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    // Pause then unpause.
    t.contract.pause();
    let paused_result = t.contract.try_expire_invoice(&id);
    assert_eq!(paused_result, Err(Ok(ContractError::ContractPaused)));

    t.contract.unpause();
    let unpaused_result = t.contract.try_expire_invoice(&id);
    assert!(
        unpaused_result.is_ok(),
        "expire_invoice should work again after unpause"
    );
}

// ── appeal_default pause check ────────────────────────────────────────────────

#[test]
fn test_appeal_default_fails_when_paused() {
    let t = setup_pause();
    let id = make_defaulted_invoice(&t);

    // Pause the contract.
    t.contract.pause();

    let result = t.contract.try_appeal_default(&id, &evidence_hash(&t.env));
    assert_eq!(
        result,
        Err(Ok(ContractError::ContractPaused)),
        "appeal_default must return ContractPaused when contract is paused"
    );
}

#[test]
fn test_appeal_default_succeeds_when_not_paused() {
    let t = setup_pause();
    let id = make_defaulted_invoice(&t);

    // Contract is NOT paused — must succeed.
    let result = t.contract.try_appeal_default(&id, &evidence_hash(&t.env));
    assert!(
        result.is_ok(),
        "appeal_default should succeed when not paused"
    );

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Appealed);
}

#[test]
fn test_appeal_default_succeeds_after_unpause() {
    let t = setup_pause();
    let id = make_defaulted_invoice(&t);

    // Pause then unpause.
    t.contract.pause();
    let paused_result = t.contract.try_appeal_default(&id, &evidence_hash(&t.env));
    assert_eq!(paused_result, Err(Ok(ContractError::ContractPaused)));

    t.contract.unpause();
    let unpaused_result = t.contract.try_appeal_default(&id, &evidence_hash(&t.env));
    assert!(
        unpaused_result.is_ok(),
        "appeal_default should work again after unpause"
    );
}

// ── Both checks together ──────────────────────────────────────────────────────

#[test]
fn test_pause_blocks_both_expire_and_appeal_simultaneously() {
    let t = setup_pause();

    // Prepare an invoice that can be expired (not funded, past due_date).
    let expire_id = submit_invoice_pause(&t);

    // Prepare an invoice that can be appealed (funded, defaulted).
    let appeal_id = make_defaulted_invoice(&t);

    // Advance time to make expire_id expirable.
    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 2;
    t.env.ledger().set(ledger);

    // Pause the contract.
    t.contract.pause();

    // Both must be blocked.
    let expire_result = t.contract.try_expire_invoice(&expire_id);
    let appeal_result = t
        .contract
        .try_appeal_default(&appeal_id, &evidence_hash(&t.env));

    assert_eq!(expire_result, Err(Ok(ContractError::ContractPaused)));
    assert_eq!(appeal_result, Err(Ok(ContractError::ContractPaused)));
}

// ── Issue #1381: pause guards on the distribution cross-contract hooks ────────

/// While paused, `fund_invoice` must return `ContractPaused` *before* reaching
/// the distribution hook, leaving the invoice state unchanged.
#[test]
fn test_paused_funding_skips_distribution_hook_and_leaves_state_unchanged() {
    let t = setup_pause();
    let dist_id = t.env.register_contract(None, CountingDistribution);
    let dist = CountingDistributionClient::new(&t.env, &dist_id);
    t.contract.set_distribution_contract(&dist_id);

    let id = submit_invoice_pause(&t);
    t.contract.pause();

    let res = t.contract.try_fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    assert_eq!(res, Err(Ok(ContractError::ContractPaused)));

    // No downstream hook call at all.
    assert_eq!(
        dist.lp_calls(),
        0,
        "paused funding must not reach the distribution hook"
    );
    assert_eq!(dist.lp_volume(), 0);

    // And the invoice is untouched.
    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Pending);
    assert_eq!(invoice.amount_funded, 0);
}

/// Unpaused control: funding reaches the distribution hook exactly once with
/// the expected accounting update.
#[test]
fn test_unpaused_funding_reaches_distribution_hook_once() {
    let t = setup_pause();
    let dist_id = t.env.register_contract(None, CountingDistribution);
    let dist = CountingDistributionClient::new(&t.env, &dist_id);
    t.contract.set_distribution_contract(&dist_id);

    let id = submit_invoice_pause(&t);
    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    assert_eq!(dist.lp_calls(), 1, "funding must invoke the hook exactly once");
    assert_eq!(dist.lp_volume(), INVOICE_AMOUNT);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Funded);
    assert_eq!(invoice.amount_funded, INVOICE_AMOUNT);
}

/// While paused, `mark_paid` must return `ContractPaused` before reaching the
/// settlement hook, leaving the funded invoice unchanged.
#[test]
fn test_paused_settlement_skips_distribution_hook_and_leaves_state_unchanged() {
    let t = setup_pause();
    let dist_id = t.env.register_contract(None, CountingDistribution);
    let dist = CountingDistributionClient::new(&t.env, &dist_id);
    t.contract.set_distribution_contract(&dist_id);

    let id = submit_invoice_pause(&t);
    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    // Funding already reached the hook once; settlement must add nothing.
    assert_eq!(dist.lp_calls(), 1);

    t.contract.pause();

    let res = t.contract.try_mark_paid(&id, &INVOICE_AMOUNT);
    assert_eq!(res, Err(Ok(ContractError::ContractPaused)));

    assert_eq!(
        dist.settlement_calls(),
        0,
        "paused settlement must not reach the distribution hook"
    );

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Funded);
    assert_eq!(invoice.amount_paid, 0);
}

/// Unpaused control: settlement reaches the distribution hook exactly once.
#[test]
fn test_unpaused_settlement_reaches_distribution_hook_once() {
    let t = setup_pause();
    let dist_id = t.env.register_contract(None, CountingDistribution);
    let dist = CountingDistributionClient::new(&t.env, &dist_id);
    t.contract.set_distribution_contract(&dist_id);

    let id = submit_invoice_pause(&t);
    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);

    assert_eq!(
        dist.settlement_calls(),
        1,
        "settlement must invoke the hook exactly once"
    );
    // Paid before the due date, so reported as on-time.
    assert!(dist.last_settled_on_time());

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Paid);
}
