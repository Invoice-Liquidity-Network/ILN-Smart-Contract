#![cfg(test)]

//! Issue #1447: the admin is set by `__constructor`, atomically with
//! deployment, so nobody can claim the admin slot before the deployer.

use reputation_bonus::config::Config;
use reputation_bonus::{ReputationBonusContract, ReputationBonusContractClient};
use soroban_sdk::{testutils::Address as _, vec, Address, Env, IntoVal, Symbol};

#[test]
fn test_deploy_without_constructor_args_is_rejected() {
    let env = Env::default();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        env.register(ReputationBonusContract, ());
    }));
    assert!(res.is_err());
}

/// After constructor deployment the old `init` entry point is absent
/// (default build) or returns `AlreadyInitialized` (`legacy-init` build).
/// The constructor-chosen admin stays in control of `update_config`.
#[test]
fn test_init_cannot_run_after_constructor() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let id = env.register(ReputationBonusContract, (admin.clone(),));
    let client = ReputationBonusContractClient::new(&env, &id);

    let attacker = Address::generate(&env);
    let res = env.try_invoke_contract::<(), soroban_sdk::Error>(
        &id,
        &Symbol::new(&env, "init"),
        vec![&env, attacker.into_val(&env)],
    );
    assert!(res.is_err());

    client.set_config(&Config {
        high_rep_threshold: 80,
        bonus_bps: 200,
        min_discount_rate_bps: 100,
    });
    assert!(client.try_update_config(&attacker, &70, &100, &100).is_err());
    assert!(client.try_update_config(&admin, &70, &100, &100).is_ok());
}
