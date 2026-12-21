#![no_std]

//! Issue #1444: upgrade target used by the upgrade tests.
//!
//! After a contract is upgraded onto this WASM, the tests call
//! `probe_version` to prove the new code is running, then read the
//! predecessor's storage back by its original key to prove the state
//! survived the upgrade.

use soroban_sdk::{contract, contractimpl, Env, Val};

#[contract]
pub struct UpgradeProbe;

#[contractimpl]
impl UpgradeProbe {
    /// Marker that this WASM, not the original contract, is executing.
    pub fn probe_version(_env: Env) -> u32 {
        2
    }

    /// Governance runs `migrate` right after `upgrade`, so every upgrade
    /// target must export it. Nothing to migrate here.
    pub fn migrate(_env: Env) -> u32 {
        2
    }

    /// Instance-storage value stored under `key` by the previous code.
    pub fn instance_get(env: Env, key: Val) -> Option<Val> {
        env.storage().instance().get(&key)
    }

    /// Persistent-storage value stored under `key` by the previous code.
    pub fn persistent_get(env: Env, key: Val) -> Option<Val> {
        env.storage().persistent().get(&key)
    }
}
