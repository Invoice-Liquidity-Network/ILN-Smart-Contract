#![no_std]

pub mod config;
pub mod errors;
pub mod events;
pub mod invoice;
pub mod rate_logic;
pub mod reputation;

use crate::config::{get_config, has_admin, set_admin, set_config, update_config, Config};
use crate::errors::ContractError;
use crate::events::{emit_config_set, emit_initialized};
use crate::invoice::{handle_default, mark_paid, submit_invoice, Invoice};
use crate::reputation::{read_reputation, ReputationScore};
use soroban_sdk::{contract, contractimpl, Address, Env};

#[contract]
pub struct ReputationBonusContract;

#[contractimpl]
impl ReputationBonusContract {
    /// Issue #1447: one-time initialization, run atomically with deployment.
    ///
    /// Because the constructor executes inside the same host operation that
    /// creates the contract instance, no other transaction can observe the
    /// contract un-initialized and claim the admin slot first.
    pub fn __constructor(env: Env, admin: Address) {
        Self::init_state(&env, &admin);
    }

    pub fn set_config(env: Env, config: Config) -> Result<(), ContractError> {
        set_config(&env, &config).map_err(|_| ContractError::ConfigErrorUnauthorized)?;
        emit_config_set(
            &env,
            config.high_rep_threshold,
            config.bonus_bps,
            config.min_discount_rate_bps,
        );
        Ok(())
    }

    pub fn get_config(env: Env) -> Result<Config, ContractError> {
        get_config(&env).map_err(|_| ContractError::ConfigErrorUnauthorized)
    }

    pub fn update_config(
        env: Env,
        caller: Address,
        high_rep_threshold: u32,
        bonus_bps: u32,
        min_discount_rate_bps: u32,
    ) -> Result<(), ContractError> {
        update_config(
            &env,
            &caller,
            high_rep_threshold,
            bonus_bps,
            min_discount_rate_bps,
        )
        .map_err(|_| ContractError::ConfigErrorUnauthorized)
    }

    pub fn get_reputation(env: Env, address: Address) -> ReputationScore {
        read_reputation(&env, &address)
    }

    pub fn submit_invoice(
        env: Env,
        freelancer: Address,
        payer: Address,
        amount: i128,
        due_date: u64,
        base_discount_rate_bps: u32,
    ) -> Result<Invoice, ContractError> {
        submit_invoice(
            &env,
            &freelancer,
            &payer,
            amount,
            due_date,
            base_discount_rate_bps,
        )
    }

    pub fn mark_paid(env: Env, invoice_id: u64) -> Result<(), ContractError> {
        mark_paid(&env, invoice_id)
    }

    pub fn handle_default(env: Env, invoice_id: u64) -> Result<(), ContractError> {
        handle_default(&env, invoice_id)
    }
}

impl ReputationBonusContract {
    fn init_state(env: &Env, admin: &Address) {
        set_admin(env, admin);
        emit_initialized(env, admin);
    }
}

/// Testnet-only (Issue #1447): the pre-constructor `init` entry point, kept
/// so instances deployed before constructors existed can still be brought
/// up. Compiled only with `--features legacy-init`; never ship it to
/// mainnet. Rejected once an admin is set, including by `__constructor`.
#[cfg(feature = "legacy-init")]
#[contractimpl]
impl ReputationBonusContract {
    pub fn init(env: Env, admin: Address) -> Result<(), ContractError> {
        if has_admin(&env) {
            return Err(ContractError::AlreadyInitialized);
        }
        Self::init_state(&env, &admin);
        Ok(())
    }
}
