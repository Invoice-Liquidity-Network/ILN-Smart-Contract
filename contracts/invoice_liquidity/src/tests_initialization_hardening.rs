#![cfg(test)]

//! Issues #1162 / #1166 / #1447 — initialization hardening.
//!
//! `__constructor` runs inside the deploy operation, so the original threat
//! (a first-come caller naming itself admin between deployment and
//! `initialize`) no longer exists. These tests pin what still matters:
//!
//! * INV-INIT2/INIT4 — the marker and every legacy signal block a repeat.
//! * INV-INIT3 — a competing `initialize` never mutates stored state.
//! * INV-INIT6 — construction commits authority *and* fully registered
//!   bootstrap tokens together; `consistent` is then `true`.

use super::*;
use soroban_sdk::{testutils::Address as _, Address, Env, IntoVal};

fn deployed() -> (Env, Address, Address, InvoiceLiquidityContractClient<'static>) {
    // Auth is deliberately not mocked: the constructor needs none.
    let env = Env::default();
    let admin = Address::generate(&env);
    let token = Address::generate(&env);
    let id = env.register(
        InvoiceLiquidityContract,
        (admin.clone(), token.clone(), token.clone(), token.clone()),
    );
    let client = InvoiceLiquidityContractClient::new(&env, &id);
    (env, admin, token, client)
}

fn init_again(env: &Env, contract: &Address, admin: &Address, token: &Address) -> Result<(), ContractError> {
    env.as_contract(contract, || {
        InvoiceLiquidityContract::init_state(
            env,
            admin.clone(),
            token.clone(),
            token.clone(),
            token.clone(),
        )
    })
}

/// Drop authority state, leaving only the instance keys the caller re-adds.
fn wipe_authority(env: &Env, contract: &Address) {
    env.as_contract(contract, || {
        let i = env.storage().instance();
        for k in [
            DataKey::Initialized,
            DataKey::Admin,
            DataKey::Config,
            DataKey::NextInvoiceId,
        ] {
            i.remove(&k);
        }
        env.storage().persistent().remove(&DataKey::TokenList);
    });
}

#[test]
#[should_panic]
fn deploy_without_constructor_args_is_rejected() {
    Env::default().register(InvoiceLiquidityContract, ());
}

#[test]
fn constructor_commits_complete_consistent_state() {
    let (env, admin, token, client) = deployed();

    // INV-INIT6: authority and bootstrap-token state landed together.
    env.as_contract(&client.address, || {
        let instance = env.storage().instance();
        assert!(instance.has(&DataKey::Initialized));
        assert_eq!(
            instance.get::<DataKey, Address>(&DataKey::Admin).unwrap(),
            admin
        );
        assert_eq!(instance.get::<DataKey, u32>(&DataKey::FeeRate).unwrap(), 0);
        assert_eq!(
            instance.get::<DataKey, u32>(&DataKey::MaxDiscountRate).unwrap(),
            5000
        );

        let config: Config = instance.get(&DataKey::Config).unwrap();
        assert_eq!(config.usdc_sac_address, token);
        assert_eq!(config.eurc_sac_address, token);
        assert_eq!(config.xlm_sac_address, token);

        let persistent = env.storage().persistent();
        assert!(
            persistent
                .get::<DataKey, bool>(&DataKey::ApprovedToken(token.clone()))
                .unwrap_or(false),
            "bootstrap token must be approved"
        );
        assert!(
            persistent.has(&DataKey::TokenDecimals(token.clone())),
            "bootstrap token must have registered decimals"
        );
    });

    let state = client.get_initialization_state();
    assert!(state.initialized && state.marker_set && state.admin_set && state.config_set);
    assert_eq!(state.token_list_len, 3);
    assert!(state.consistent, "a completed initialize must be consistent");
}

#[test]
fn every_initialization_signal_blocks_reinitialization() {
    let (env, admin, token, client) = deployed();
    for key in [
        DataKey::Initialized,
        DataKey::Admin,
        DataKey::Config,
        DataKey::NextInvoiceId,
        DataKey::InvoiceCount,
    ] {
        wipe_authority(&env, &client.address);
        env.as_contract(&client.address, || {
            env.storage().instance().set(&key, &true);
        });
        assert_eq!(
            init_again(&env, &client.address, &admin, &token),
            Err(ContractError::AlreadyInitialized)
        );
        env.as_contract(&client.address, || env.storage().instance().remove(&key));
    }
}

#[test]
fn initialization_state_view_detects_partial_setup() {
    let (env, _admin, _token, client) = deployed();
    wipe_authority(&env, &client.address);
    env.as_contract(&client.address, || {
        env.storage().instance().set(&DataKey::Initialized, &true);
    });

    let state = client.get_initialization_state();
    assert!(state.initialized && state.marker_set);
    assert!(!state.admin_set && !state.config_set);
    assert_eq!(state.token_list_len, 0);
    assert!(!state.consistent);
}

#[test]
fn competing_initialize_leaves_authority_and_token_state_intact() {
    let (env, admin, token, client) = deployed();
    env.mock_all_auths();
    let before = client.get_initialization_state();
    let attacker = Address::generate(&env);

    // Through the public interface: absent in the default build,
    // `AlreadyInitialized` under `legacy-init`.
    let v = |a: &Address| a.into_val(&env);
    let res = env.try_invoke_contract::<(), soroban_sdk::Error>(
        &client.address,
        &Symbol::new(&env, "initialize"),
        soroban_sdk::vec![&env, v(&attacker), v(&token), v(&token), v(&token)],
    );
    assert!(res.is_err());
    // And directly against the shared guard.
    assert_eq!(
        init_again(&env, &client.address, &attacker, &token),
        Err(ContractError::AlreadyInitialized)
    );

    assert_eq!(before, client.get_initialization_state());
    env.as_contract(&client.address, || {
        let stored: Address = env.storage().instance().get(&DataKey::Admin).unwrap();
        assert_eq!(stored, admin);
    });
}
