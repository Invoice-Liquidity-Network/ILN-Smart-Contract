#![cfg(test)]

//! Issue #1447: initialization runs in `__constructor`, atomically with
//! deployment, so no front-runner can claim the admin slot.

use super::*;
use crate::test::{register_iln, setup};
use soroban_sdk::{testutils::Address as _, vec, Address, Env, IntoVal};

/// A deployment that does not supply constructor arguments is rejected, so
/// no instance can exist without an admin for someone else to claim.
#[test]
fn test_deploy_without_constructor_args_is_rejected() {
    let env = Env::default();
    env.mock_all_auths();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        env.register(InvoiceLiquidityContract, ());
    }));
    assert!(res.is_err());
}

/// The constructor writes the same state the old `initialize` did.
#[test]
fn test_constructor_sets_admin_config_and_tokens() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let usdc = env.register_stellar_asset_contract_v2(Address::generate(&env)).address();
    let eurc = env.register_stellar_asset_contract_v2(Address::generate(&env)).address();
    let xlm = env.register_stellar_asset_contract_v2(Address::generate(&env)).address();
    let id = env.register(
        InvoiceLiquidityContract,
        (admin.clone(), usdc.clone(), eurc.clone(), xlm.clone()),
    );
    let client = InvoiceLiquidityContractClient::new(&env, &id);

    assert_eq!(client.get_protocol_status().admin, admin);
    let config = client.get_config();
    assert_eq!(config.usdc_sac_address, usdc);
    assert_eq!(config.eurc_sac_address, eurc);
    assert_eq!(config.xlm_sac_address, xlm);
    assert_eq!(client.get_invoice_count(), 0);
}

/// After constructor deployment the old `initialize` entry point is absent
/// (default build) or returns `AlreadyInitialized` (`legacy-init` build);
/// either way the admin cannot be replaced.
#[test]
fn test_initialize_cannot_run_after_constructor() {
    let t = setup();
    let admin_before = t.contract.get_protocol_status().admin;
    let attacker = Address::generate(&t.env);
    let res = t.env.try_invoke_contract::<(), soroban_sdk::Error>(
        &t.contract.address,
        &Symbol::new(&t.env, "initialize"),
        vec![
            &t.env,
            attacker.into_val(&t.env),
            attacker.into_val(&t.env),
            attacker.into_val(&t.env),
            attacker.into_val(&t.env),
        ],
    );
    assert!(res.is_err());
    assert_eq!(t.contract.get_protocol_status().admin, admin_before);
}

/// The fresh-instance helper used by storage-context tests goes through
/// the constructor too.
#[test]
fn test_register_iln_helper_runs_constructor() {
    let env = Env::default();
    let id = register_iln(&env);
    let client = InvoiceLiquidityContractClient::new(&env, &id);
    assert!(client.try_get_config().is_ok());
}
