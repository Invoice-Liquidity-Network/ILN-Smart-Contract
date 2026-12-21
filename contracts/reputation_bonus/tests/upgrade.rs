#![cfg(test)]

//! Issue #1444: reputation_bonus is upgradeable by its admin, which is the
//! governance contract in production (ADR-015).

use reputation_bonus::config::{Config, ConfigKey, CURRENT_STORAGE_VERSION};
use reputation_bonus::invoice::{Invoice, InvoiceKey, InvoiceStatus};
use reputation_bonus::{ReputationBonusContract, ReputationBonusContractClient};
use soroban_sdk::testutils::{Address as _, MockAuth, MockAuthInvoke};
use soroban_sdk::{vec, Address, Env, IntoVal, Symbol, Val, Vec};

/// Throwaway WASM (contracts/tests/upgrade_probe) that tests upgrade onto.
const UPGRADE_PROBE_WASM: &[u8] = include_bytes!("../../tests/fixtures/upgrade_probe.wasm");

fn setup() -> (Env, ReputationBonusContractClient<'static>, Address) {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let id = env.register(ReputationBonusContract, (admin.clone(),));
    let client = ReputationBonusContractClient::new(&env, &id);
    client.set_config(&Config {
        high_rep_threshold: 80,
        bonus_bps: 200,
        min_discount_rate_bps: 100,
    });
    (env, client, admin)
}

fn auth_only(env: &Env, contract: &Address, who: &Address, fn_name: &str, args: Vec<Val>) {
    env.mock_auths(&[MockAuth {
        address: who,
        invoke: &MockAuthInvoke {
            contract,
            fn_name,
            args,
            sub_invokes: &[],
        },
    }]);
}

#[test]
fn upgrade_storage_version_and_authority_set_by_constructor() {
    let (_env, client, admin) = setup();
    assert_eq!(client.get_storage_version(), CURRENT_STORAGE_VERSION);
    assert_eq!(client.get_upgrade_authority(), admin);
    assert_eq!(client.migrate(), CURRENT_STORAGE_VERSION);
}

#[test]
fn upgrade_rejects_callers_other_than_admin() {
    let (env, client, _admin) = setup();
    let hash = env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM);
    let attacker = Address::generate(&env);
    auth_only(&env, &client.address, &attacker, "upgrade", vec![&env, hash.into_val(&env)]);
    assert!(client.try_upgrade(&hash).is_err());
    assert_eq!(client.get_config().bonus_bps, 200, "old code still running");
}

#[test]
fn upgrade_by_admin_preserves_config_and_reputation() {
    let (env, client, admin) = setup();
    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let invoice = client.submit_invoice(&freelancer, &payer, &1_000, &1_800_000_000, &500);
    client.mark_paid(&invoice.id);

    let hash = env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM);
    auth_only(&env, &client.address, &admin, "upgrade", vec![&env, hash.into_val(&env)]);
    client.upgrade(&hash);

    let version: u32 = env.invoke_contract(
        &client.address,
        &Symbol::new(&env, "probe_version"),
        vec![&env],
    );
    assert_eq!(version, 2);
    let config: Option<Config> = env.invoke_contract(
        &client.address,
        &Symbol::new(&env, "instance_get"),
        vec![&env, ConfigKey::Config.into_val(&env)],
    );
    assert_eq!(config.map(|c| c.bonus_bps), Some(200));
    let stored_admin: Option<Address> = env.invoke_contract(
        &client.address,
        &Symbol::new(&env, "instance_get"),
        vec![&env, ConfigKey::Admin.into_val(&env)],
    );
    assert_eq!(stored_admin, Some(admin));
    let stored_invoice: Option<Invoice> = env.invoke_contract(
        &client.address,
        &Symbol::new(&env, "persistent_get"),
        vec![&env, InvoiceKey::Invoice(invoice.id).into_val(&env)],
    );
    assert_eq!(stored_invoice.map(|i| i.status), Some(InvoiceStatus::Paid));
}
