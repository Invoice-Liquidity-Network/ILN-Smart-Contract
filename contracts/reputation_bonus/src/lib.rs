#![no_std]

pub mod config;
pub mod errors;
pub mod events;
pub mod invoice;
pub mod rate_logic;
pub mod reputation;

#[cfg(feature = "legacy-init")]
use crate::config::has_admin;
use crate::config::{
    get_admin, get_config, get_storage_version, require_admin, set_admin, set_config,
    set_storage_version, update_config, Config, CURRENT_STORAGE_VERSION,
};
use crate::errors::ContractError;
use crate::events::{emit_config_set, emit_initialized, ContractUpgraded, StorageMigrated};
use crate::invoice::{handle_default, mark_paid, submit_invoice, Invoice};
use crate::reputation::{read_reputation, ReputationScore};
use soroban_sdk::{contract, contractimpl, Address, BytesN, ContractExecutable, Env};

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

    // ── Issue #1444: governed upgrade path (ADR-015) ──────────────

    /// Replace this contract's WASM. Only the admin may call it; in
    /// production the admin is the governance contract, so an upgrade needs
    /// a passed, timelocked proposal. Storage is untouched; call `migrate`
    /// afterwards to apply any schema change shipped with the new code.
    pub fn upgrade(env: Env, new_wasm_hash: BytesN<32>) -> Result<(), ContractError> {
        let authority = Self::get_upgrade_authority(env.clone())?;
        authority.require_auth();
        ContractUpgraded {
            authority,
            new_wasm_hash: new_wasm_hash.clone(),
            storage_version: get_storage_version(&env),
        }
        .publish(&env);
        env.deployer()
            .update_current_contract(ContractExecutable::Wasm(new_wasm_hash));
        Ok(())
    }

    /// Move storage forward to `CURRENT_STORAGE_VERSION` of the running
    /// code. Idempotent and argument-free, so it is safe for anyone to
    /// call: it can only apply the migration that governance approved by
    /// approving the WASM. Returns the resulting version.
    pub fn migrate(env: Env) -> u32 {
        let from_version = get_storage_version(&env);
        if from_version >= CURRENT_STORAGE_VERSION {
            return from_version;
        }
        // Add per-version migration steps here as the schema evolves.
        set_storage_version(&env, CURRENT_STORAGE_VERSION);
        StorageMigrated {
            from_version,
            to_version: CURRENT_STORAGE_VERSION,
        }
        .publish(&env);
        CURRENT_STORAGE_VERSION
    }

    /// Storage schema version of this instance. Instances created before
    /// Issue #1444 have no version key and report 1.
    pub fn get_storage_version(env: Env) -> u32 {
        get_storage_version(&env)
    }

    /// The address allowed to call `upgrade`: the admin.
    pub fn get_upgrade_authority(env: Env) -> Result<Address, ContractError> {
        get_admin(&env).map_err(|_| ContractError::ConfigErrorUnauthorized)
    }

    /// Replaces the full bonus config. Requires the stored admin's signature.
    ///
    /// # Arguments
    /// * `env` — host environment
    /// * `config` — new config; bounds are validated before it is stored
    ///
    /// # Returns
    /// * `Ok(())` once the config is stored and `config_set` is emitted
    ///
    /// # Errors
    /// * `ConfigErrorUnauthorized` before `init`
    /// * `ConfigErrorInvalidHighRepThreshold`, `ConfigErrorInvalidBonusBps`,
    ///   `ConfigErrorInvalidMinDiscountRate` for out-of-range fields
    ///
    /// Access: Admin only
    pub fn set_config(env: Env, config: Config) -> Result<(), ContractError> {
        require_admin(&env).map_err(|_| ContractError::ConfigErrorUnauthorized)?;
        set_config(&env, &config).map_err(|e| match e {
            crate::config::ConfigError::InvalidHighRepThreshold => ContractError::ConfigErrorInvalidHighRepThreshold,
            crate::config::ConfigError::InvalidBonusBps => ContractError::ConfigErrorInvalidBonusBps,
            crate::config::ConfigError::InvalidMinDiscountRate => ContractError::ConfigErrorInvalidMinDiscountRate,
            crate::config::ConfigError::Unauthorized => ContractError::ConfigErrorUnauthorized,
        })?;
        emit_config_set(
            &env,
            config.high_rep_threshold,
            config.bonus_bps,
            config.min_discount_rate_bps,
        );
        Ok(())
    }

    /// `get_config` contract entry point.
///
/// Access: Anyone
pub fn get_config(env: Env) -> Result<Config, ContractError> {
        get_config(&env).map_err(|_| ContractError::ConfigErrorUnauthorized)
    }

    /// Updates the bonus config. `caller` must sign and equal the stored admin.
    ///
    /// Access: Admin only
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
        .map_err(|e| match e {
            crate::config::ConfigError::InvalidHighRepThreshold => ContractError::ConfigErrorInvalidHighRepThreshold,
            crate::config::ConfigError::InvalidBonusBps => ContractError::ConfigErrorInvalidBonusBps,
            crate::config::ConfigError::InvalidMinDiscountRate => ContractError::ConfigErrorInvalidMinDiscountRate,
            crate::config::ConfigError::Unauthorized => ContractError::ConfigErrorUnauthorized,
        })
    }

    /// `get_reputation` contract entry point.
///
/// Access: Anyone
pub fn get_reputation(env: Env, address: Address) -> ReputationScore {
        read_reputation(&env, &address)
    }

    /// Records an invoice. Requires the freelancer's signature.
    ///
    /// Access: Freelancer only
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

    /// Marks an invoice paid. Requires the invoice payer's signature.
    ///
    /// Access: Payer only
    pub fn mark_paid(env: Env, invoice_id: u64) -> Result<(), ContractError> {
        mark_paid(&env, invoice_id)
    }

    /// Marks an overdue invoice as defaulted. Permissionless, but fails with
    /// `InvoiceNotOverdue` until the ledger timestamp is past `due_date`.
    ///
    /// Access: Anyone
    pub fn handle_default(env: Env, invoice_id: u64) -> Result<(), ContractError> {
        handle_default(&env, invoice_id)
    }
}

impl ReputationBonusContract {
    fn init_state(env: &Env, admin: &Address) {
        set_admin(env, admin);
        set_storage_version(env, CURRENT_STORAGE_VERSION);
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
