#![cfg(test)]

use super::*;
use soroban_sdk::{
    contract, contractimpl, contracttype,
    testutils::{Address as _, Ledger, MockAuth, MockAuthInvoke},
    token::{Client as TokenClient, StellarAssetClient},
    Address, Env, IntoVal,
};

const INVOICE_AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

#[contracttype]
enum DistDataKey {
    Lp(Address),
}

#[contract]
struct MockDistribution;

#[contractimpl]
impl MockDistribution {
    /// Issue #1385: advertises a compatible interface version so
    /// `set_distribution_contract` accepts this mock.
    pub fn interface_version(_env: Env) -> u32 {
        1
    }

    pub fn accrue_lp(env: Env, lp: Address, amount_usdc_equivalent: i128) {
        let key = DistDataKey::Lp(lp);
        let current: i128 = env.storage().persistent().get(&key).unwrap_or(0);
        env.storage()
            .persistent()
            .set(&key, &(current + amount_usdc_equivalent));
    }

    pub fn lp_volume(env: Env, lp: Address) -> i128 {
        env.storage()
            .persistent()
            .get(&DistDataKey::Lp(lp))
            .unwrap_or(0)
    }
}

/// Issue #1385: a distribution mock that reports an *incompatible* interface
/// version (2); the handshake must reject it so it is never wired in.
#[contract]
struct IncompatibleVersionDistribution;

#[contractimpl]
impl IncompatibleVersionDistribution {
    pub fn interface_version(_env: Env) -> u32 {
        2
    }

    pub fn accrue_lp(_env: Env, _lp: Address, _amount_usdc_equivalent: i128) {}
}

/// Issue #1385: a distribution mock that exposes no `interface_version` method
/// at all — the handshake must treat the missing method as incompatible.
#[contract]
struct MissingVersionDistribution;

#[contractimpl]
impl MissingVersionDistribution {
    pub fn accrue_lp(_env: Env, _lp: Address, _amount_usdc_equivalent: i128) {}
}

struct DistTestEnv {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    token: TokenClient<'static>,
    freelancer: Address,
    payer: Address,
    funder: Address,
}

fn setup() -> DistTestEnv {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);

    let usdc_admin = Address::generate(&env);
    let usdc_contract_id = env.register_stellar_asset_contract_v2(usdc_admin.clone());
    let usdc_address = usdc_contract_id.address();
    let token = TokenClient::new(&env, &usdc_address);
    let token_admin = StellarAssetClient::new(&env, &usdc_address);

    let eurc_admin = Address::generate(&env);
    let eurc_contract_id = env.register_stellar_asset_contract_v2(eurc_admin);
    let eurc_address = eurc_contract_id.address();

    let xlm_admin = Address::generate(&env);
    let xlm_contract_id = env.register_stellar_asset_contract_v2(xlm_admin);
    let xlm_address = xlm_contract_id.address();

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let funder = Address::generate(&env);

    token_admin.mint(&funder, &(INVOICE_AMOUNT * 10));
    token_admin.mint(&payer, &(INVOICE_AMOUNT * 10));

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);
    token_admin.mint(&contract.address, &(INVOICE_AMOUNT * 100));

    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), usdc_address.clone(), eurc_address.clone(), xlm_address.clone(),));

    let mut ledger_info = env.ledger().get();
    ledger_info.timestamp = 1_700_000_000;
    env.ledger().set(ledger_info);

    DistTestEnv {
        env,
        contract,
        token,
        freelancer,
        payer,
        funder,
    }
}

#[test]
fn test_set_distribution_contract_succeeds_as_admin() {
    let t = setup();
    let dist_id = t.env.register_contract(None, MockDistribution);

    let result = t.contract.try_set_distribution_contract(&dist_id);
    assert!(result.is_ok());
}

#[test]
fn test_set_distribution_contract_rejects_non_admin() {
    let t = setup();
    let dist_id = t.env.register_contract(None, MockDistribution);
    let imposter = Address::generate(&t.env);

    t.env.mock_auths(&[MockAuth {
        address: &imposter,
        invoke: &MockAuthInvoke {
            contract: &t.contract.address,
            fn_name: "set_distribution_contract",
            args: (dist_id.clone(),).into_val(&t.env),
            sub_invokes: &[],
        },
    }]);

    let result = t.contract.try_set_distribution_contract(&dist_id);
    assert!(result.is_err());
}

#[test]
fn test_notify_distribution_funding_called_during_funding() {
    let t = setup();
    let dist_id = t.env.register_contract(None, MockDistribution);
    let dist = MockDistributionClient::new(&t.env, &dist_id);

    t.contract.set_distribution_contract(&dist_id);

    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let invoice_id = t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    t.contract
        .fund_invoice(&t.funder, &invoice_id, &INVOICE_AMOUNT, &false);

    assert_eq!(dist.lp_volume(&t.funder), INVOICE_AMOUNT);
}

#[test]
fn test_funding_succeeds_without_distribution_contract_set() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let invoice_id = t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    let result = t
        .contract
        .try_fund_invoice(&t.funder, &invoice_id, &INVOICE_AMOUNT, &false);
    assert!(result.is_ok());
}

// ── Issue #1385: distribution interface-version handshake ────────────────────

/// Advance the ledger past the `set_distribution_contract` rate-limit cooldown
/// so a subsequent configuration call reaches the version handshake instead of
/// returning early with `RateLimited`.
fn advance_rate_limit(env: &Env) {
    let mut info = env.ledger().get();
    info.sequence_number += 5000;
    env.ledger().set(info);
}

fn stored_distribution_contract(env: &Env) -> Option<Address> {
    env.storage()
        .instance()
        .get(&crate::storage::DataKey::DistributionContract)
}

/// A compatible mock (interface_version == 1) configures successfully and the
/// address is stored, so a later funding call reaches it.
#[test]
fn test_compatible_distribution_version_is_stored_and_used() {
    let t = setup();
    let dist_id = t.env.register_contract(None, MockDistribution);
    let dist = MockDistributionClient::new(&t.env, &dist_id);

    t.contract.set_distribution_contract(&dist_id);

    // The address was actually persisted.
    assert_eq!(
        t.env
            .as_contract(&t.contract.address, || stored_distribution_contract(&t.env)),
        Some(dist_id.clone())
    );

    // ...and a follow-up funding call reaches that mock.
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let invoice_id = t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );
    t.contract
        .fund_invoice(&t.funder, &invoice_id, &INVOICE_AMOUNT, &false);
    assert_eq!(dist.lp_volume(&t.funder), INVOICE_AMOUNT);
}

/// An incompatible mock (interface_version == 2) is rejected and the
/// previously configured address is left unchanged.
#[test]
fn test_incompatible_distribution_version_rejected_and_previous_preserved() {
    let t = setup();

    let good_id = t.env.register_contract(None, MockDistribution);
    t.contract.set_distribution_contract(&good_id);

    advance_rate_limit(&t.env);
    let bad_id = t.env.register_contract(None, IncompatibleVersionDistribution);
    let result = t.contract.try_set_distribution_contract(&bad_id);
    assert_eq!(result, Err(Ok(ContractError::IncompatibleInterfaceVersion)));

    // The previously configured (compatible) address is still in effect.
    assert_eq!(
        t.env
            .as_contract(&t.contract.address, || stored_distribution_contract(&t.env)),
        Some(good_id)
    );
}

/// A mock with no `interface_version` method is rejected with the same error,
/// and nothing is stored when no address was configured before.
#[test]
fn test_distribution_without_interface_version_rejected() {
    let t = setup();
    let no_version_id = t.env.register_contract(None, MissingVersionDistribution);

    let result = t.contract.try_set_distribution_contract(&no_version_id);
    assert_eq!(result, Err(Ok(ContractError::IncompatibleInterfaceVersion)));

    assert_eq!(
        t.env
            .as_contract(&t.contract.address, || stored_distribution_contract(&t.env)),
        None
    );
}
