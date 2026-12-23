#![no_std]
// Soroban's contractimpl/contractargs macros generate client functions that
// mirror the contract's public interface — these may exceed the 7-argument
// threshold when the source function itself has many arguments.
#![allow(clippy::too_many_arguments)]

#[cfg(test)]
extern crate std;

pub mod access;
pub mod config;
pub mod errors;
pub mod events;
pub mod invoice;
pub mod multisig;
pub mod nft;
pub mod rate_logic;
pub mod storage;
pub mod top_payers;
pub mod twap_accumulator;
use access::*;
use access::{check_rate_limit, with_reentrancy_lock};
pub mod constants;
use constants::{
    ADMIN_CHANGE_COOLDOWN_LEDGERS, ADMIN_TRANSFER_EXPIRY_LEDGERS, DEFAULT_PENALTY_SCORE,
    DEFAULT_RATE_LIMIT_LEDGERS, ECONOMIC_PARAM_COOLDOWN_LEDGERS, MAX_DISCOUNT_RATE,
    MAX_FEE_TIERS, MAX_PROTOCOL_FEE_BPS, QUEUE_DELAY_LEDGERS,
    SUPPORTED_DISTRIBUTION_INTERFACE_VERSION, UPGRADE_COOLDOWN_LEDGERS,
};
pub mod oracle_interface;
pub mod oracle_registry;
pub mod token_safety;
pub mod twap;
/// The pool's client interface, compiled from its single definition. Linking the
/// `insurance_pool` crate instead would pull its exported entry points into this
/// contract's WASM, where `__constructor` and `upgrade` clash with ours.
#[path = "../../insurance_pool/src/insurance_interface.rs"]
mod insurance_interface;
use insurance_interface::InsurancePoolInterfaceClient;
use oracle_registry::OracleFeedType;
use twap_accumulator::{get_twap, record_observation, TWAPError};

pub use crate::invoice::{
    AppealRecord, CheckOutcome, EvidenceRecord, EvidenceStatus, FundQueueTtlMargins,
    FunderYieldBreakdown, Invoice, InvoiceEvidenceView, InvoiceParams, InvoiceStatus,
    InvoiceSubmissionQuote, LpFundRequest, ReferralCode, ReputationProfile, ReputationScore,
    TopPayerEntry,
};
pub use crate::nft::InvoiceNftMetadata;
pub use crate::storage::{
    DataKey, InitializationState, LegacyFieldStatus, MigrationStatus, SchemaVersionStatus,
};
pub use config::{Config, ConfigError};
pub use errors::ContractError;
pub use events::RollbackRehearsalReport;
use soroban_sdk::{
    contract, contractimpl, token::Client as TokenClient, vec, Address, BytesN, Env, IntoVal,
    Symbol, Vec,
};

use crate::storage::{
    clear_pending_admin, get_admin, get_default_penalty_applied, get_fee_recipient,
    get_invoice_defaulted_at, get_pending_admin as read_pending_admin,
    get_pending_admin_expiry as read_pending_admin_expiry, record_invoice_defaulted_if_absent,
    save_default_penalty_applied, set_fee_recipient as store_fee_recipient,
    set_pending_admin as write_pending_admin,
};
use events::*;
use invoice::get_last_pause_timestamp;
use invoice::{
    add_invoice_to_lp, add_invoice_to_payer, add_invoice_to_submitter, add_volume, get_appeal,
    get_contract_stats,
    get_dispute, get_evidence, get_evidence_commitment, get_fund_queue, get_fund_queue_opened_at,
    get_invoice_funders, get_lp_invoices, get_payer_invoices,
    get_lp_score, get_max_invoice_amount, get_min_payer_reputation, get_payer_score,
    get_pre_default_payer_score, get_queue_resolution, get_reputation, get_submitter_invoices,
    get_token_volume, get_token_volume_cap, increment_invoices_defaulted, increment_invoices_paid,
    increment_invoices_submitted, increment_total_funded, increment_total_invoices,
    increment_total_paid, invoice_exists, is_paused, next_invoice_id,
    remove_evidence_commitment, remove_invoice_from_lp, remove_invoice_from_submitter, save_appeal,
    save_dispute, save_evidence, save_evidence_commitment,
    save_fund_queue, save_invoice, save_invoice_funders, save_pre_default_payer_score,
    save_queue_resolution, set_lp_score, set_max_invoice_amount, set_min_payer_reputation,
    set_paused, set_payer_score, set_reputation, set_token_volume_cap, try_load_invoice,
    try_set_fund_queue_opened_at, clear_fund_queue_state, get_queue_resolved_at,
    reopen_fund_queue, ContractStats, DisputeRecord, LateSettlementParams, ProtocolStatus,
    StorageKey,
};
// 30-day window in seconds for a payer to file an appeal after a default.
const APPEAL_WINDOW_SECONDS: u64 = 30 * 24 * 60 * 60;

/// True when a 32-byte evidence commitment digest is all zeroes — i.e. it
/// commits to nothing and must be rejected (Issue #1165).
fn is_zero_digest(env: &Env, digest: &BytesN<32>) -> bool {
    digest == &BytesN::from_array(env, &[0u8; 32])
}

// ----------------------------------------------------------------
// CONSTANTS
// ----------------------------------------------------------------

/// Minimum invoice duration: 24 hours (in seconds)
const MIN_INVOICE_DURATION: u64 = 24 * 60 * 60;

/// Maximum invoice duration: 365 days (in seconds)
const MAX_INVOICE_DURATION: u64 = 365 * 24 * 60 * 60;

/// Default oracle freshness window: ~24 hours at one ledger per 5 seconds.
/// Governance can override this per-contract via set_max_oracle_age().
pub const DEFAULT_MAX_ORACLE_AGE_LEDGERS: u64 = 17_280;

// ----------------------------------------------------------------
// ORACLE TYPES (Issue #93)
// ----------------------------------------------------------------

use soroban_sdk::contracttype;

/// Response returned by the oracle's get_payer_data() entry point.
/// Combines identity verification with a freshness timestamp so the
/// contract can reject stale data without a second round-trip.
#[contracttype]
#[derive(Clone, Debug)]
pub struct OracleVerificationResponse {
    /// Whether the payer has passed oracle identity/creditworthiness checks.
    pub is_verified: bool,
    /// Ledger sequence number at which this data was last updated by the oracle.
    /// fund_invoice() rejects responses where current_ledger - timestamp ≥ max_oracle_age_ledgers.
    pub timestamp: u32,
}

// ----------------------------------------------------------------
// CONTRACT
// ----------------------------------------------------------------

#[contract]
pub struct InvoiceLiquidityContract;

#[allow(clippy::too_many_arguments)]
#[contractimpl]
impl InvoiceLiquidityContract {
    // ------------------------------------------------------------
    // __constructor (multi-token aware) — Issue #1447
    // ------------------------------------------------------------
    /// One-time initialization, run atomically with deployment so no
    /// front-runner can choose the admin or the token set.
    ///
    /// Access: the deployer (runs once, inside the deploy operation)
    pub fn __constructor(
        env: Env,
        admin: Address,
        usdc_token: Address,
        eurc_token: Address,
        xlm_token: Address,
    ) -> Result<(), ContractError> {
        Self::init_state(&env, admin, usdc_token, eurc_token, xlm_token)
    }

    // ------------------------------------------------------------
    // Initialization state view (Issue #1166)
    // ------------------------------------------------------------
    /// Access: Anyone
    ///
    /// Read-only snapshot of the initialization signals, so operators and
    /// indexers can verify an instance is not left in a partial state. See
    /// [`crate::storage::InitializationState`].
    pub fn get_initialization_state(
        env: Env,
    ) -> crate::storage::InitializationState {
        crate::storage::get_initialization_state(&env)
    }

    // ------------------------------------------------------------
    // Migration status view (Issue #1371)
    // ------------------------------------------------------------
    /// Access: Anyone
    ///
    /// Read-only migration preflight for deployment tooling: the deployed
    /// schema version, the next supported migration (if any), and whether
    /// the v3 `TokenDecimals` backfill has completed. Never writes storage
    /// and never calls `migrate()`. See [`crate::storage::MigrationStatus`].
    pub fn get_migration_status(env: Env) -> crate::storage::MigrationStatus {
        crate::storage::get_migration_status(&env)
    }

    // ------------------------------------------------------------
    // Version view
    // ------------------------------------------------------------
    /// Access: Anyone
    pub fn get_version(env: Env) -> soroban_sdk::String {
        soroban_sdk::String::from_str(&env, crate::constants::CONTRACT_VERSION)
    }

    // ------------------------------------------------------------
    // Issue #1435: two-step admin handoff (propose → accept)
    // ------------------------------------------------------------
    /// Propose a new contract administrator.
    ///
    /// **Proposing does not change the admin** — `get_admin()` keeps returning
    /// the current admin until the pending address calls [`Self::accept_admin`],
    /// which proves it can authorize a transaction before control moves. A
    /// proposal expires [`ADMIN_TRANSFER_EXPIRY_LEDGERS`] ledgers after it is
    /// staged and can never be accepted afterwards.
    ///
    /// Rate-limited in the same cooldown bucket as the deprecated
    /// [`Self::set_admin`] alias, so the alias cannot bypass the limit.
    /// Access: Admin only
    pub fn propose_admin(env: Env, new_admin: Address) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(&env, "set_admin", ADMIN_CHANGE_COOLDOWN_LEDGERS)?;
        record_admin_action(&env, "propose_admin");

        let proposed_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        let expires_at_ledger = env
            .ledger()
            .sequence()
            .saturating_add(ADMIN_TRANSFER_EXPIRY_LEDGERS);
        write_pending_admin(&env, &new_admin, expires_at_ledger);

        crate::events::AdminTransferProposedEvent {
            data: AdminTransferProposed {
                proposed_by,
                new_admin,
                expires_at_ledger,
                proposed_at: env.ledger().timestamp(),
            },
        }
        .publish(&env);
        Ok(())
    }

    /// Accept a pending admin transfer.
    ///
    /// Only the pending address may call this, and it must be the *direct
    /// invoker*: `Address::require_auth` on a contract address (e.g. the
    /// governance contract from ADR-012) succeeds exactly when that contract
    /// is the invoker. This is what makes a typo'd or non-signing address
    /// harmless — control only moves once the recipient has demonstrated it
    /// can authorize.
    /// Access: pending admin only
    pub fn accept_admin(env: Env) -> Result<(), ContractError> {
        let pending = read_pending_admin(&env).ok_or(ContractError::NoPendingAdminTransfer)?;
        let expires_at_ledger = read_pending_admin_expiry(&env).unwrap_or(0);
        if env.ledger().sequence() > expires_at_ledger {
            return Err(ContractError::AdminTransferExpired);
        }
        // Authorize *before* mutating: a wrong caller never touches storage.
        pending.require_auth();

        record_admin_action(&env, "accept_admin");
        let old_admin: Address = env
            .storage()
            .instance()
            .get(&StorageKey::Admin)
            .ok_or(ContractError::Unauthorized)?;
        env.storage().instance().set(&StorageKey::Admin, &pending);
        clear_pending_admin(&env);

        crate::events::AdminChangedEvent {
            data: AdminChanged {
                old_admin,
                new_admin: pending,
                timestamp: env.ledger().timestamp(),
            },
        }
        .publish(&env);
        Ok(())
    }

    /// Withdraw a pending admin transfer proposal. Works even after the
    /// proposal expired, so operators can clean up a stale entry.
    /// Access: Admin only
    pub fn cancel_admin_transfer(env: Env) -> Result<(), ContractError> {
        require_admin(&env)?;
        if read_pending_admin(&env).is_none() {
            return Err(ContractError::NoPendingAdminTransfer);
        }
        record_admin_action(&env, "cancel_admin_transfer");
        let cancelled_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        clear_pending_admin(&env);

        crate::events::AdminTransferCancelledEvent {
            data: AdminTransferCancelled {
                cancelled_by,
                timestamp: env.ledger().timestamp(),
            },
        }
        .publish(&env);
        Ok(())
    }

    /// The in-flight admin transfer proposal as `(new_admin,
    /// expires_at_ledger)`, or `None` when nothing is pending **or the
    /// proposal has already expired** (an expired proposal is reported as
    /// absent because it can never be accepted).
    /// Access: Anyone
    pub fn get_pending_admin(env: Env) -> Option<(Address, u32)> {
        let new_admin = read_pending_admin(&env)?;
        let expires_at_ledger = read_pending_admin_expiry(&env)?;
        if env.ledger().sequence() > expires_at_ledger {
            return None;
        }
        Some((new_admin, expires_at_ledger))
    }

    /// **Deprecated:** thin alias for [`Self::propose_admin`].
    ///
    /// It no longer writes the admin directly — it only stages a proposal
    /// that the new address must accept — so existing SDK/CLI wrappers keep
    /// working while the single-step write becomes impossible. Use
    /// `propose_admin` in new code.
    /// Access: Admin only
    pub fn set_admin(env: Env, new_admin: Address) -> Result<(), ContractError> {
        Self::propose_admin(env, new_admin)
    }

/// `update_fee_rate` contract entry point.
///
/// # Arguments
/// * `env` — host environment
/// * `rate` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn update_fee_rate(env: Env, rate: u32) -> Result<(), ContractError> {
        require_admin(&env)?;
        validate_fee_rate(rate)?;
        check_rate_limit(&env, "update_fee_rate", ECONOMIC_PARAM_COOLDOWN_LEDGERS)?;
        record_admin_action(&env, "update_fee_rate");

        let old_rate: u32 = env
            .storage()
            .instance()
            .get(&StorageKey::FeeRate)
            .unwrap_or(0);
        env.storage().instance().set(&StorageKey::FeeRate, &rate);
        let updated_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        let pn = Symbol::new(&env, "protocol_fee_rate_bps");
        ParameterUpdatedEvent {
            param_name: pn.clone(),
            updated_by: updated_by.clone(),
            data: ParameterUpdated {
                param_name: pn,
                old_value: old_rate as i128,
                new_value: rate as i128,
                updated_by,
            },
        }
        .publish(&env);
        Ok(())
    }

/// `set_fee_recipient` contract entry point (Issue #1390).
///
/// Configures a dedicated protocol-fee recipient, separate from Admin. This
/// matters once governance becomes the admin: a governance contract has no
/// path to withdraw an arbitrary payment token, so fees sent to it would be
/// stranded even though settlement succeeds. `mark_paid` resolves the fee
/// destination through [`resolve_fee_recipient`], which prefers this value
/// and falls back to Admin when it is unset — existing deployments keep
/// working with no migration required.
///
/// # Authorization
/// Admin only (`require_admin`), matching every other economic-parameter
/// setter in this contract.
///
/// # Errors
/// * `Unauthorized` — caller is not the current admin.
/// * `InvalidFeeRecipient` — `recipient` is the contract's own address,
///   which can never move funds out as a fee.
///
/// Access: Admin only
pub fn set_fee_recipient(env: Env, recipient: Address) -> Result<(), ContractError> {
        require_admin(&env)?;
        if recipient == env.current_contract_address() {
            return Err(ContractError::InvalidFeeRecipient);
        }
        check_rate_limit(&env, "set_fee_recipient", ECONOMIC_PARAM_COOLDOWN_LEDGERS)?;
        record_admin_action(&env, "set_fee_recipient");

        let old_recipient = get_fee_recipient(&env);
        store_fee_recipient(&env, &recipient);
        let updated_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        crate::events::FeeRecipientChangedEvent {
data: FeeRecipientChanged {
                old_recipient,
                new_recipient: recipient,
                updated_by,
                timestamp: env.ledger().timestamp(),
            },
}
.publish(&env);
        Ok(())
    }

/// View: the fee destination `mark_paid` will actually use — the configured
/// `FeeRecipient` if one has been set, otherwise Admin (Issue #1390).
///
/// Access: Anyone
pub fn get_fee_recipient_address(env: Env) -> Option<Address> {
        get_fee_recipient(&env).or_else(|| get_admin(&env))
    }

/// `update_max_discount` contract entry point.
///
/// # Arguments
/// * `env` — host environment
/// * `rate` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn update_max_discount(env: Env, rate: u32) -> Result<(), ContractError> {
        require_admin(&env)?;
        validate_max_discount(rate)?;
        check_rate_limit(&env, "update_max_discount", ECONOMIC_PARAM_COOLDOWN_LEDGERS)?;
        record_admin_action(&env, "update_max_discount");

        let old_rate: u32 = env
            .storage()
            .instance()
            .get(&StorageKey::MaxDiscountRate)
            .unwrap_or(0);
        env.storage()
            .instance()
            .set(&StorageKey::MaxDiscountRate, &rate);
        let updated_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        let pn = Symbol::new(&env, "max_discount_rate_bps");
        ParameterUpdatedEvent {
            param_name: pn.clone(),
            updated_by: updated_by.clone(),
            data: ParameterUpdated {
                param_name: pn,
                old_value: old_rate as i128,
                new_value: rate as i128,
                updated_by,
            },
        }
        .publish(&env);
        Ok(())
    }

/// Update reputation decay parameters. Admin or governance only.
///
/// # Arguments
/// * `env` — host environment
/// * `rate_bps` — see signature
/// * `period_ledgers` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn update_decay_params(
        env: Env,
        rate_bps: u32,
        period_ledgers: u64,
    ) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(&env, "update_decay_params", ECONOMIC_PARAM_COOLDOWN_LEDGERS)?;
        record_admin_action(&env, "update_decay_params");
        let admin = get_admin(&env).ok_or(ContractError::Unauthorized)?;

        let mut config = crate::storage::get_config(&env).ok_or(ContractError::Unauthorized)?;
        let old_rate = config.decay_rate_bps;
        let old_period = config.decay_period_ledgers;

        config.decay_rate_bps = rate_bps;
        config.decay_period_ledgers = period_ledgers;
        crate::storage::set_config(&env, &config);

        let pn_rate = Symbol::new(&env, "decay_rate_bps");
        ParameterUpdatedEvent {
            param_name: pn_rate.clone(),
            updated_by: admin.clone(),
            data: ParameterUpdated {
                param_name: pn_rate,
                old_value: old_rate as i128,
                new_value: rate_bps as i128,
                updated_by: admin.clone(),
            },
        }
        .publish(&env);

        let pn_period = Symbol::new(&env, "decay_period_ledgers");
        ParameterUpdatedEvent {
            param_name: pn_period.clone(),
            updated_by: admin.clone(),
            data: ParameterUpdated {
                param_name: pn_period,
                old_value: old_period as i128,
                new_value: period_ledgers as i128,
                updated_by: admin,
            },
        }
        .publish(&env);

        Ok(())
    }

/// `set_distribution_contract` contract entry point.
///
/// # Arguments
/// * `env` — host environment
/// * `distribution_contract` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
/// * `IncompatibleInterfaceVersion` if the candidate contract does not answer
///   `interface_version()` with `SUPPORTED_DISTRIBUTION_INTERFACE_VERSION`.
///
/// # Behavior
/// * Performs an interface-version handshake against the candidate contract
///   BEFORE storing it: the address is only recorded once the handshake
///   succeeds, so an incompatible/missing version leaves any previously
///   configured distribution address unchanged.
///
/// Access: Admin only
pub fn set_distribution_contract(
        env: Env,
        distribution_contract: Address,
    ) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(
            &env,
            "set_distribution_contract",
            DEFAULT_RATE_LIMIT_LEDGERS,
        )?;
        record_admin_action(&env, "set_distribution_contract");

        // Issue #1385: interface-version handshake. Query the candidate via a
        // raw, non-panicking cross-contract invoke (the distribution crate is
        // only a dev-dependency here, so there is no generated client). A
        // missing method, a failing call, or a mismatched version is rejected
        // BEFORE the storage write so a previously configured address is
        // preserved.
        let version = env.try_invoke_contract::<u32, soroban_sdk::Error>(
            &distribution_contract,
            &Symbol::new(&env, "interface_version"),
            Vec::new(&env),
        );
        let reported_version = match version {
            Ok(Ok(v)) => v,
            _ => return Err(ContractError::IncompatibleInterfaceVersion),
        };
        if reported_version != SUPPORTED_DISTRIBUTION_INTERFACE_VERSION {
            return Err(ContractError::IncompatibleInterfaceVersion);
        }

        let old_distribution_contract: Option<Address> = env
            .storage()
            .instance()
            .get(&StorageKey::DistributionContract);
        env.storage()
            .instance()
            .set(&StorageKey::DistributionContract, &distribution_contract);

        let updated_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        DistributionContractUpdatedEvent {
            updated_by: updated_by.clone(),
            data: DistributionContractUpdated {
                old_distribution_contract,
                new_distribution_contract: distribution_contract,
                updated_by,
            },
        }
        .publish(&env);
        Ok(())
    }

/// `set_price_oracle` contract entry point.
///
/// # Arguments
/// * `env` — host environment
/// * `oracle` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn set_price_oracle(env: Env, oracle: Address) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(&env, "set_price_oracle", DEFAULT_RATE_LIMIT_LEDGERS)?;
        record_admin_action(&env, "set_price_oracle");
        let admin = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        let old_oracle = crate::storage::get_config(&env).and_then(|c| c.price_oracle);
        crate::config::set_price_oracle(&env, &admin, oracle.clone())
            .map_err(|_| ContractError::Unauthorized)?;

        PriceOracleUpdatedEvent {
            updated_by: admin.clone(),
            data: PriceOracleUpdated {
                old_oracle,
                new_oracle: oracle,
                updated_by: admin,
            },
        }
        .publish(&env);
        Ok(())
    }

    /// Access: Anyone
    pub fn get_price_oracle(env: Env) -> Option<Address> {
        crate::storage::get_config(&env).and_then(|config| config.price_oracle)
    }

/// Update the maximum oracle data age in ledgers. Admin / governance only.
///
/// # Arguments
/// * `env` — host environment
/// * `max_age_ledgers` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn set_max_oracle_age(env: Env, max_age_ledgers: u64) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(&env, "set_max_oracle_age", DEFAULT_RATE_LIMIT_LEDGERS)?;
        record_admin_action(&env, "set_max_oracle_age");
        let admin = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        let old_max_age = crate::storage::get_config(&env)
            .map(|c| c.max_oracle_age_ledgers)
            .unwrap_or(DEFAULT_MAX_ORACLE_AGE_LEDGERS);
        crate::config::set_max_oracle_age(&env, &admin, max_age_ledgers)
            .map_err(|_| ContractError::Unauthorized)?;

        let pn = Symbol::new(&env, "max_oracle_age_ledgers");
        ParameterUpdatedEvent {
            param_name: pn.clone(),
            updated_by: admin.clone(),
            data: ParameterUpdated {
                param_name: pn,
                old_value: old_max_age as i128,
                new_value: max_age_ledgers as i128,
                updated_by: admin,
            },
        }
        .publish(&env);
        Ok(())
    }

    /// Return the configured maximum oracle data age in ledgers.
    /// Access: Anyone
    pub fn get_max_oracle_age(env: Env) -> u64 {
        crate::storage::get_config(&env)
            .map(|c| c.max_oracle_age_ledgers)
            .unwrap_or(DEFAULT_MAX_ORACLE_AGE_LEDGERS)
    }

    // ── Issue #532: governance-controlled oracle registry ─────────

    /// Register (or update) the default oracle for `feed_type`, applying to
    /// every token without a more specific per-token override.
    /// Access: Admin only (governance-controlled via cross-contract proposal
    /// execution, same pattern as `update_fee_rate` / `add_token`).
    pub fn register_oracle(
        env: Env,
        feed_type: OracleFeedType,
        oracle: Address,
    ) -> Result<(), ContractError> {
        oracle_registry::register_oracle(&env, feed_type, oracle)
    }

    /// Remove the default oracle for `feed_type`.
    /// Access: Admin only.
    pub fn remove_oracle(env: Env, feed_type: OracleFeedType) -> Result<(), ContractError> {
        oracle_registry::remove_oracle(&env, feed_type)
    }

    /// Register (or update) a per-token override oracle for `feed_type`.
    /// Access: Admin only.
    pub fn register_token_oracle(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
        oracle: Address,
    ) -> Result<(), ContractError> {
        oracle_registry::register_token_oracle(&env, feed_type, token, oracle)
    }

    /// Remove a per-token override oracle for `feed_type`.
    /// Access: Admin only.
    pub fn remove_token_oracle(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
    ) -> Result<(), ContractError> {
        oracle_registry::remove_token_oracle(&env, feed_type, token)
    }

    /// Resolve the oracle address that would be queried for `feed_type` +
    /// `token` (per-token override, then feed-type default, then — for
    /// `Identity` only — the legacy `price_oracle` config field).
    /// Access: Anyone
    pub fn get_oracle_for_token(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
    ) -> Option<Address> {
        oracle_registry::get_oracle_for_token(env, feed_type, token)
    }

    /// Return the last recorded health snapshot for `feed_type` + `token`,
    /// or `None` if that oracle has never been queried.
    /// Access: Anyone
    pub fn get_oracle_health(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
    ) -> Option<oracle_registry::OracleHealthStatus> {
        oracle_registry::get_oracle_health(env, feed_type, token)
    }

    /// Actively query the oracle resolved for `feed_type` + `token` (using
    /// `payer`'s record) and record + return its current health status.
    /// Unlike `fund_invoice`'s inline check, this never errors on stale or
    /// unverified data — it only reports the observation — making it safe
    /// for off-chain monitors/keepers to poll independent of funding activity.
    /// It also drives Issue #1048's half-open circuit-breaker auto-recovery:
    /// each healthy observation from a tripped oracle advances its recovery
    /// streak (a `fund_invoice` call cannot, since it rejects before querying
    /// while the breaker is open).
    /// Access: Anyone
    pub fn check_oracle_health(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
        payer: Address,
    ) -> Option<oracle_registry::OracleHealthStatus> {
        oracle_registry::check_oracle_health(env, feed_type, token, payer)
    }

    /// Issue #1049: permissionless, never-erroring diagnostic for the Identity
    /// verification gate. It runs the *same* shared decision logic as
    /// `fund_invoice` (multi-oracle quorum, then the legacy single-oracle
    /// path: circuit breaker, timestamp monotonicity, duplicate-update cap,
    /// ledger freshness, verified flag) — but reports the outcome instead of
    /// erroring, so its side effects actually commit: the
    /// `oracle_stale_data_rejected` and `oracle_feeder_disagreement` failure
    /// events and the recorded oracle health. `fund_invoice` still returns
    /// `Err` on every failing outcome, and Soroban rolls back events for an
    /// `Err`-returning invocation, which is why those failures need this
    /// committed diagnostic to be observable on chain.
    ///
    /// Returns `IdentityVerificationOutcome::Verified` when the payer passes
    /// the gate (or when no oracle is resolvable — the historical fail-open).
    /// The recorded health also drives Issue #1048's half-open circuit-breaker
    /// auto-recovery, exactly like `check_oracle_health`.
    /// Access: Anyone
    pub fn check_oracle_verification(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
        payer: Address,
    ) -> oracle_registry::IdentityVerificationOutcome {
        oracle_registry::check_oracle_verification(env, feed_type, token, payer)
    }

    /// Issue #1055: the whole recorded oracle configuration + health state for
    /// `feed_type` + `token` in a single call — the resolved oracle, the last
    /// health snapshot, the circuit-breaker flag, in-progress recovery, the
    /// registered Identity quorum + threshold, and the registered price
    /// sources. This is the one call an off-chain `/health` probe should use to
    /// answer "is this feed's oracle gating healthy?".
    ///
    /// Cheap by construction: it makes **no** cross-contract calls and writes
    /// nothing — every field is a local read of already-recorded state — so it
    /// is safe to poll frequently and while the contract is paused. For the
    /// *live* per-feeder health of a multi-oracle Identity quorum (which the
    /// single-oracle health snapshot never records), use
    /// `check_identity_quorum_health`.
    /// Access: Anyone
    pub fn get_oracle_status(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
    ) -> oracle_registry::OracleStatusView {
        oracle_registry::get_oracle_status(env, feed_type, token)
    }

    /// Whether the oracle circuit breaker for `feed_type` + `token` is
    /// currently tripped (from `MAX_CONSECUTIVE_STALE_QUERIES` consecutive
    /// stale responses) and therefore excluded from `fund_invoice`'s
    /// oracle-gated resolution. A tripped breaker is cleared either by
    /// governance's `reset_oracle_circuit` fast path or automatically once
    /// the tripping oracle demonstrates a sustained run of healthy
    /// observations (Issue #1048).
    /// Access: Anyone
    pub fn is_oracle_circuit_tripped(env: Env, feed_type: OracleFeedType, token: Address) -> bool {
        oracle_registry::is_oracle_circuit_tripped(&env, feed_type, &token)
    }

    /// Issue #1048: the in-progress half-open recovery of a tripped breaker
    /// for `feed_type` + `token` — the tripping oracle plus the length and
    /// start ledger of its current healthy-observation streak — or `None`
    /// when nothing is recovering. Lets operators observe whether a breaker
    /// is on track to auto-recover or is stuck (feeding the
    /// `oracle_circuit_recovered` event).
    /// Access: Anyone
    pub fn get_circuit_recovery_state(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
    ) -> Option<oracle_registry::CircuitRecoveryState> {
        oracle_registry::get_circuit_recovery_state(env, feed_type, token)
    }

    /// Reset a tripped oracle circuit breaker for `feed_type` + `token`. This
    /// explicit, governance-gated call is the fast path; a breaker also
    /// auto-recovers (Issue #1048) once the tripping oracle serves a sustained
    /// run of fresh, advancing responses — never on a single fresh query, so
    /// a flapping oracle can't quietly resume being trusted.
    /// Access: Admin only (governance-controlled via cross-contract proposal
    /// execution, same pattern as `register_oracle` / `remove_oracle`).
    pub fn reset_oracle_circuit(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
    ) -> Result<(), ContractError> {
        oracle_registry::reset_oracle_circuit(&env, feed_type, token)
    }

    // ── Issue #price-deviation: multi-source price deviation checking ──

    /// Register `oracle` as an additional price source for `feed_type`.
    /// Distinct from `register_oracle`/`register_token_oracle` (the
    /// single-oracle model for boolean payer verification): multiple price
    /// sources can be registered per feed type so `get_verified_price` can
    /// cross-check them against each other.
    /// Access: Admin only (governance-controlled via cross-contract proposal
    /// execution, same pattern as `register_oracle`).
    pub fn add_price_source(
        env: Env,
        feed_type: OracleFeedType,
        oracle: Address,
    ) -> Result<(), ContractError> {
        oracle_registry::add_price_source(&env, feed_type, oracle)
    }

    /// Remove `oracle` from `feed_type`'s price source list.
    /// Access: Admin only.
    pub fn remove_price_source(
        env: Env,
        feed_type: OracleFeedType,
        oracle: Address,
    ) -> Result<(), ContractError> {
        oracle_registry::remove_price_source(&env, feed_type, oracle)
    }

    /// The currently registered price sources for `feed_type`.
    /// Access: Anyone
    pub fn get_price_sources(env: Env, feed_type: OracleFeedType) -> soroban_sdk::Vec<Address> {
        oracle_registry::get_price_sources(env, feed_type)
    }

    /// Update the governance-configurable maximum deviation (basis points)
    /// a price source may differ from the cross-source median before being
    /// rejected as an outlier. Default is
    /// [`oracle_registry::DEFAULT_MAX_PRICE_DEVIATION_BPS`] (5%) until set.
    /// Access: Admin only.
    pub fn set_max_price_deviation_bps(env: Env, bps: u32) -> Result<(), ContractError> {
        oracle_registry::set_max_price_deviation_bps(&env, bps)
    }

    /// The currently configured maximum price deviation, in basis points.
    /// Access: Anyone
    pub fn get_max_price_deviation_bps(env: Env) -> u32 {
        oracle_registry::get_max_price_deviation_bps(env)
    }

    // ── Issue #1047: multi-oracle Identity quorum ──────────────────────

    /// Register `oracle` as an Identity feeder in `feed_type`'s multi-oracle
    /// quorum list. When the list is non-empty, `fund_invoice`'s
    /// oracle-gated path queries every registered feeder and requires the
    /// configured quorum (`set_identity_quorum`) to agree the payer is
    /// verified; disagreement fails closed. An empty list preserves the
    /// prior single-oracle behavior.
    /// Access: Admin only (governance-controlled via cross-contract proposal
    /// execution, same pattern as `register_oracle` / `add_price_source`).
    pub fn add_identity_oracle(
        env: Env,
        feed_type: OracleFeedType,
        oracle: Address,
    ) -> Result<(), ContractError> {
        oracle_registry::add_identity_oracle(&env, feed_type, oracle)
    }

    /// Remove `oracle` from `feed_type`'s Identity-oracle quorum list.
    /// Access: Admin only.
    pub fn remove_identity_oracle(
        env: Env,
        feed_type: OracleFeedType,
        oracle: Address,
    ) -> Result<(), ContractError> {
        oracle_registry::remove_identity_oracle(&env, feed_type, oracle)
    }

    /// The currently registered Identity oracles for `feed_type`.
    /// Access: Anyone
    pub fn get_identity_oracles(env: Env, feed_type: OracleFeedType) -> soroban_sdk::Vec<Address> {
        oracle_registry::get_identity_oracles(env, feed_type)
    }

    /// Set the number of registered Identity oracles that must agree the payer
    /// is verified before oracle-gated funding proceeds (the `N` in `N`-of-`M`).
    /// Must be in `[1, MAX_IDENTITY_ORACLES_PER_FEED]`.
    /// Access: Admin only.
    pub fn set_identity_quorum(env: Env, quorum: u32) -> Result<(), ContractError> {
        oracle_registry::set_identity_quorum(&env, quorum)
    }

    /// The currently configured Identity verification quorum. Defaults to
    /// [`oracle_registry::DEFAULT_IDENTITY_QUORUM`] (1) until set.
    /// Access: Anyone
    pub fn get_identity_quorum(env: Env) -> u32 {
        oracle_registry::get_identity_quorum(env)
    }

    /// Issue #1055: the *live* health of the registered Identity quorum for
    /// `feed_type` + `token` — one `FeederHealth` observation per registered
    /// feeder (index-aligned with `feeders`), the count that agreed, the
    /// configured threshold, and whether the quorum is currently met.
    ///
    /// This fills the observability gap the single-oracle health snapshot
    /// leaves: the quorum path never writes `OracleHealth`, so `get_oracle_health`
    /// (and `get_oracle_status`) report `None` in quorum mode no matter how
    /// often verification runs. Here each feeder is probed and reported as
    /// `Verified` / `Unverified` / `Stale` / `Unreachable`, using the **same**
    /// predicate the funding gate applies, so a silently degraded feeder is
    /// visible before it makes funding fail closed.
    ///
    /// Permissionless and never-erroring — an unreachable feeder is reported,
    /// not propagated. Writes and emits nothing; the fan-out is bounded by
    /// `MAX_IDENTITY_ORACLES_PER_FEED`. When no feeder is registered the list
    /// is empty and `quorum_met` is `false` (the single-oracle chain governs).
    /// Access: Anyone
    pub fn check_identity_quorum_health(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
        payer: Address,
    ) -> oracle_registry::IdentityQuorumHealth {
        oracle_registry::check_identity_quorum_health(env, feed_type, token, payer)
    }

    /// Query every registered price source for `feed_type` + `token` and
    /// return a cross-validated price. With zero sources, errors; with
    /// exactly one, returns it unchecked (documented single-source risk —
    /// see `oracle_registry`'s module docs); with two or more, rejects any
    /// source deviating from the cross-source median beyond
    /// `get_max_price_deviation_bps()` and returns the median of the
    /// survivors.
    ///
    /// Issue #816: when TWAP is enabled for `feed_type` (see
    /// `set_twap_enabled`) and enough in-window samples exist, returns the
    /// windowed TWAP average instead of the spot median. Disabled by
    /// default, preserving existing behavior.
    /// Access: Anyone
    pub fn get_verified_price(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
    ) -> Result<i128, ContractError> {
        oracle_registry::get_verified_price(env, feed_type, token)
    }

    /// Issue #1365: `get_verified_price`, plus provenance for the returned
    /// price — selected source IDs, direct-vs-TWAP mode, observation
    /// ledger/time, and the deviation rule applied (if any). See
    /// `oracle_registry::VerifiedPriceProvenance`. Returns the exact same
    /// price/errors as `get_verified_price` for the same inputs.
    ///
    /// Access: Anyone
    pub fn get_price_provenance(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
    ) -> Result<oracle_registry::VerifiedPriceProvenance, ContractError> {
        oracle_registry::get_verified_price_with_provenance(env, feed_type, token)
    }

    /// Issue #1366: per-source diagnostic (reachable, stale, invalid, or
    /// excluded) for every registered `Price` source for `feed_type` +
    /// `token`, plus the median it would currently produce. Companion to
    /// the aggregate quorum health from #1055 (`get_oracle_status`); see
    /// `oracle_registry::OraclePriceSourceHealth`. Never errors.
    ///
    /// Access: Anyone
    pub fn get_oracle_price_source_health(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
    ) -> oracle_registry::OraclePriceSourceHealth {
        oracle_registry::get_oracle_price_source_health(env, feed_type, token)
    }

    // ── Issues #815/#816/#817: TWAP accumulator + per-feed opt-in ──

    /// Whether `feed_type` routes `Price` reads through the TWAP windowed
    /// average (`true`) or raw spot (`false`, default).
    /// Access: Anyone
    pub fn is_twap_enabled(env: Env, feed_type: OracleFeedType) -> bool {
        oracle_registry::is_twap_enabled(&env, feed_type)
    }

    /// Enable or disable the TWAP path for `feed_type`. Disabled by default
    /// so existing feeds behave exactly as before until explicitly opted in.
    /// Access: Admin only.
    pub fn set_twap_enabled(
        env: Env,
        feed_type: OracleFeedType,
        enabled: bool,
    ) -> Result<(), ContractError> {
        oracle_registry::set_twap_enabled(&env, feed_type, enabled)
    }

    /// The currently configured TWAP window in ledgers (default 720 ≈ 1h).
    /// Access: Anyone
    pub fn get_twap_window(env: Env) -> u64 {
        oracle_registry::get_twap_window_ledgers(&env)
    }

    /// Update the TWAP window, rejecting values outside
    /// `[MIN_TWAP_WINDOW_LEDGERS, MAX_TWAP_WINDOW_LEDGERS]` with
    /// `ContractError::InvalidTwapWindow` (Issue #817).
    /// Access: Admin only.
    pub fn set_twap_window(env: Env, window_ledgers: u64) -> Result<(), ContractError> {
        oracle_registry::set_twap_window_ledgers(&env, window_ledgers)
    }

    /// Record a price observation for `feed_type` + `token` at the current
    /// ledger timestamp.
    /// Access: Admin only.
    pub fn record_twap_sample(
        env: Env,
        feed_type: OracleFeedType,
        token: Address,
        price: i128,
    ) -> Result<(), ContractError> {
        oracle_registry::record_twap_sample(&env, feed_type, token, price)
    }

    /// Windowed TWAP average for `feed_type` + `token`, or `None` when
    /// fewer than two in-window samples exist.
    /// Access: Anyone
    pub fn get_twap_price(env: Env, feed_type: OracleFeedType, token: Address) -> Option<i128> {
        oracle_registry::get_twap_price(&env, feed_type, &token)
    }

    // ── Issue #529: insurance pool integration ────────────────────

/// Configure the deployed insurance pool contract address consulted by
///
/// # Arguments
/// * `env` — host environment
/// * `pool` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn set_insurance_pool(env: Env, pool: Address) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(&env, "set_insurance_pool", DEFAULT_RATE_LIMIT_LEDGERS)?;
        record_admin_action(&env, "set_insurance_pool");
        crate::storage::set_insurance_pool(&env, &pool);
        Ok(())
    }

    /// Return the configured insurance pool contract address, if any.
    /// Access: Anyone
    pub fn get_insurance_pool(env: Env) -> Option<Address> {
        crate::storage::get_insurance_pool(&env)
    }

/// `add_token` contract entry point.
///
/// # Arguments
/// * `env` — host environment
/// * `token` — see signature
/// * `decimals` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn add_token(env: Env, token: Address, decimals: u32) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(&env, "add_token", DEFAULT_RATE_LIMIT_LEDGERS)?;
        record_admin_action(&env, "add_token");

        // Issue #1167: resolve the admin via the checked helper so a missing
        // Admin key returns `Unauthorized` instead of trapping the host.
        let admin_address: Address = get_admin(&env).ok_or(ContractError::Unauthorized)?;

        // Issue #1070: the declared precision must match the token's own
        // `decimals()`; tokens that cannot report decimals are rejected.
        token_safety::validate_token_decimals(&env, &token, decimals)?;
        // Issue #1073: the token must expose SAC authorization flags, and
        // this contract and the admin must be authorized holders.
        token_safety::validate_sac_authorization(&env, &token, &admin_address)?;

        let token_client = token_client(&env, &token);
        let contract_address = env.current_contract_address();
        let test_amount: i128 = 1_000_000;
        let before_balance = token_client.balance(&contract_address);

        token_client.transfer(&admin_address, &contract_address, &test_amount);

        let after_balance = token_client.balance(&contract_address);
        let received = after_balance.checked_sub(before_balance).unwrap_or(0);
        if received != test_amount {
            if received > 0 {
                token_client.transfer(&contract_address, &admin_address, &received);
            }
            return Err(ContractError::FeeOnTransferToken);
        }

        // Return the exact test amount to the admin account after verification.
        token_client.transfer(&contract_address, &admin_address, &test_amount);

        env.storage().persistent().set(
            &crate::storage::DataKey::ApprovedToken(token.clone()),
            &true,
        );

        // Store the decimal precision for this token so amount comparisons and
        // minimum-amount checks can be scaled correctly (Issue #23).
        env.storage().persistent().set(
            &crate::storage::DataKey::TokenDecimals(token.clone()),
            &decimals,
        );

        let mut list: Vec<Address> = env
            .storage()
            .persistent()
            .get(&crate::storage::DataKey::TokenList)
            .unwrap_or(Vec::new(&env));
        if !list.contains(&token) {
            list.push_back(token.clone());
            env.storage()
                .persistent()
                .set(&crate::storage::DataKey::TokenList, &list);
        }

        TokenAddedEvent {
            token: token.clone(),
            data: TokenAdded { token, decimals },
        }
        .publish(&env);
        Ok(())
    }

/// `remove_token` contract entry point.
///
/// # Arguments
/// * `env` — host environment
/// * `token` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn remove_token(env: Env, token: Address) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(&env, "remove_token", DEFAULT_RATE_LIMIT_LEDGERS)?;
        record_admin_action(&env, "remove_token");

        env.storage()
            .persistent()
            .set(&StorageKey::ApprovedToken(token.clone()), &false);

        // Keep the allowlist Vec in sync with the ApprovedToken flag.
        let list: Vec<Address> = env
            .storage()
            .persistent()
            .get(&crate::storage::DataKey::TokenList)
            .unwrap_or(Vec::new(&env));
        let mut pruned: Vec<Address> = Vec::new(&env);
        for t in list.iter() {
            if t != token {
                pruned.push_back(t);
            }
        }
        env.storage()
            .persistent()
            .set(&crate::storage::DataKey::TokenList, &pruned);

        TokenRemovedEvent {
            token: token.clone(),
            data: TokenRemoved { token },
        }
        .publish(&env);
        Ok(())
    }

    /// Return the registered decimal precision for a token.
    ///
    /// Returns `None` when the token has never been registered via
    /// `add_token` or `initialize`. The bootstrap tokens (USDC and EURC at
    /// 6 decimals, XLM at 7) are set automatically during `initialize`;
    /// legacy deployments are backfilled by `migrate` (Issue #1070).
    ///
    /// Access: Anyone
    pub fn get_token_decimals(env: Env, token: Address) -> Option<u32> {
        env.storage()
            .persistent()
            .get(&crate::storage::DataKey::TokenDecimals(token))
    }

    /// Issue #1069: compare `token`'s registered decimals against what it
    /// reports via `decimals()` right now. `initialize`'s bootstrap tokens
    /// (USDC, EURC at 6; XLM at 7) are registered without ever being
    /// checked against the token itself — unlike `add_token`, which always
    /// validates. On Stellar Mainnet, classic-asset SACs (including real
    /// USDC/EURC) report 7 decimals, so a real deployment is likely already
    /// diverged for USDC/EURC specifically; see docs/token-safety.md's
    /// "Known limitations". This lets any off-chain monitor detect that
    /// divergence instead of it being silently assumed away. A `None` in
    /// either field of the result means that side couldn't be determined
    /// (not approved yet, or the token can't currently answer `decimals()`)
    /// — it does not by itself indicate a mismatch.
    ///
    /// Access: Anyone
    pub fn audit_token_decimals(env: Env, token: Address) -> token_safety::TokenDecimalsAudit {
        token_safety::audit_token_decimals(&env, &token)
    }

    /// Issue #1069: correct an *already-approved* token's registered
    /// decimals to match a value re-validated against the token's own
    /// `decimals()` — the same check `add_token` applies when a token is
    /// first approved. Exists for tokens approved before that validation
    /// existed, most notably `initialize`'s bootstrap tokens (see
    /// `audit_token_decimals` above for why those are likely wrong on a
    /// real deployment). Does not approve a new token, move any funds, or
    /// retroactively change any existing invoice's stored `amount` — it
    /// only changes the minimum-amount validation applied to invoices
    /// submitted *after* this call, in `token`.
    ///
    /// # Errors
    /// * `Unauthorized` if caller is not admin, or if `token` is not
    ///   currently approved.
    /// * `TokenDecimalsUnavailable` / `InvalidTokenDecimals` if `decimals`
    ///   does not match what the token itself reports.
    ///
    /// Access: Admin only
    pub fn correct_token_decimals(
        env: Env,
        token: Address,
        decimals: u32,
    ) -> Result<(), ContractError> {
        require_admin(&env)?;
        if !is_approved_token(&env, &token) {
            return Err(ContractError::Unauthorized);
        }
        check_rate_limit(&env, "correct_token_decimals", DEFAULT_RATE_LIMIT_LEDGERS)?;
        token_safety::validate_token_decimals(&env, &token, decimals)?;

        let old_decimals = env
            .storage()
            .persistent()
            .get(&crate::storage::DataKey::TokenDecimals(token.clone()));

        record_admin_action(&env, "correct_token_decimals");
        env.storage().persistent().set(
            &crate::storage::DataKey::TokenDecimals(token.clone()),
            &decimals,
        );

        let updated_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        crate::events::TokenDecimalsCorrectedEvent {
token: token.clone(),
data: TokenDecimalsCorrected {
                token,
                old_decimals: old_decimals.unwrap_or(decimals),
                new_decimals: decimals,
                updated_by,
            },
}
.publish(&env);
        Ok(())
    }

    /// Issue #1072: amount of `token` escrowed for `recipient` because their
    /// trustline was frozen when a payout or refund was due.
    ///
    /// Access: Anyone
    pub fn get_pending_payout(env: Env, recipient: Address, token: Address) -> i128 {
        token_safety::pending_payout(&env, &recipient, &token)
    }

    /// Issue #1364: why `(recipient, token)`'s pending payout (if any) is
    /// owed, broken down by reason. Sums to `get_pending_payout(recipient,
    /// token)` exactly; `get_pending_payout`/`claim_pending_payout` are
    /// unchanged by this view. An empty `Vec` means nothing is pending for
    /// this pair. Bounded (at most 5 reasons exist); never mutates storage.
    ///
    /// Access: Anyone
    pub fn get_pending_refund_breakdown(
        env: Env,
        recipient: Address,
        token: Address,
    ) -> Vec<(token_safety::PayoutReason, i128)> {
        token_safety::pending_payout_breakdown(&env, &recipient, &token)
    }

    /// Issue #1072: withdraw an escrowed payout once `recipient`'s trustline
    /// is authorized again.
    ///
    /// # Arguments
    /// * `env` — host environment
    /// * `recipient` — address the payout was escrowed for
    /// * `token` — token the payout is denominated in
    ///
    /// # Returns
    /// * `Ok(amount)` — the amount transferred to `recipient`
    ///
    /// # Errors
    /// * `NothingToClaim` if nothing is escrowed for `(recipient, token)`
    /// * `AccountFrozen` while `recipient` is still deauthorized
    /// * `InsufficientContractBalance` if an issuer clawback left the
    ///   contract unable to cover it
    /// * `ContractPaused` / `Reentrancy`
    ///
    /// The escrow entry is left intact on every error path.
    ///
    /// Access: `recipient` (require_auth)
    pub fn claim_pending_payout(
        env: Env,
        recipient: Address,
        token: Address,
    ) -> Result<i128, ContractError> {
        with_reentrancy_lock(&env, || {
            if is_paused(&env) {
                return Err(ContractError::ContractPaused);
            }
            recipient.require_auth();
            let amount = token_safety::claim_pending(&env, &recipient, &token)?;
            Ok(amount)
        })
    }

    // ------------------------------------------------------------
    // pause / unpause (emergency controls)
    // ------------------------------------------------------------
/// `pause` contract entry point.
///
/// # Arguments
/// * `env` — host environment
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn pause(env: Env) -> Result<(), ContractError> {
        require_admin(&env)?;
        record_admin_action(&env, "pause");

        set_paused(&env, true);
        ContractPausedEvent {
            data: ContractPaused {
                timestamp: env.ledger().timestamp(),
            },
        }
        .publish(&env);
        Ok(())
    }

/// `unpause` contract entry point.
///
/// # Arguments
/// * `env` — host environment
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn unpause(env: Env) -> Result<(), ContractError> {
        require_admin(&env)?;
        record_admin_action(&env, "unpause");

        set_paused(&env, false);
        ContractUnpausedEvent {
            data: ContractUnpaused {
                timestamp: env.ledger().timestamp(),
            },
        }
        .publish(&env);
        Ok(())
    }

    // ------------------------------------------------------------
    // Multi-sig admin (Issue #124 / #641)
    // ------------------------------------------------------------
    // Threshold-gated alternative to the single-admin pause/unpause/
    // remove_token/update_fee_rate/update_max_discount calls above: once
    // bootstrapped, critical admin actions can instead be routed through
    // propose_*/sign_proposal/execute_proposal, requiring `threshold`
    // distinct signers to agree. The existing single-admin entry points
    // above are unaffected — this is an additive authorization path.

    /// Bootstrap the multisig admin signer set and approval threshold.
    /// Access: Admin only (one-time; see `multisig::initialize`)
    pub fn initialize_multisig_admin(
        env: Env,
        signers: Vec<Address>,
        threshold: u32,
    ) -> Result<(), ContractError> {
        multisig::initialize(&env, signers, threshold)
    }

    /// Returns the configured multisig admin signer set / threshold, if bootstrapped.
    /// Access: Anyone
    pub fn get_multisig_admin(env: Env) -> Option<multisig::MultisigAdmin> {
        env.storage().instance().get(&DataKey::MultisigAdmin)
    }

    /// Returns a stored multisig proposal by id, if any.
    /// Access: Anyone
    pub fn get_multisig_proposal(env: Env, proposal_id: u64) -> Option<multisig::MultisigProposal> {
        env.storage()
            .persistent()
            .get(&DataKey::MultisigProposal(proposal_id))
    }

    /// Propose pausing the contract via the multisig flow.
    /// Access: configured multisig signer only
    pub fn propose_pause(env: Env, proposer: Address) -> Result<u64, ContractError> {
        multisig::propose(&env, &proposer, multisig::AdminAction::Pause)
    }

    /// Propose unpausing the contract via the multisig flow.
    /// Access: configured multisig signer only
    pub fn propose_unpause(env: Env, proposer: Address) -> Result<u64, ContractError> {
        multisig::propose(&env, &proposer, multisig::AdminAction::Unpause)
    }

    /// Propose removing a token from the approved-token allowlist via the multisig flow.
    /// Access: configured multisig signer only
    pub fn propose_remove_token(
        env: Env,
        proposer: Address,
        token: Address,
    ) -> Result<u64, ContractError> {
        multisig::propose(&env, &proposer, multisig::AdminAction::RemoveToken(token))
    }

    /// Propose a new protocol fee rate via the multisig flow.
    /// Access: configured multisig signer only
    pub fn propose_set_fee_rate(
        env: Env,
        proposer: Address,
        rate: u32,
    ) -> Result<u64, ContractError> {
        validate_fee_rate(rate)?;
        multisig::propose(&env, &proposer, multisig::AdminAction::SetFeeRate(rate))
    }

    /// Propose a new maximum discount rate via the multisig flow.
    /// Access: configured multisig signer only
    pub fn propose_set_max_discount(
        env: Env,
        proposer: Address,
        rate: u32,
    ) -> Result<u64, ContractError> {
        validate_max_discount(rate)?;
        multisig::propose(&env, &proposer, multisig::AdminAction::SetMaxDiscount(rate))
    }

    /// Propose replacing the multisig signer set / threshold via the multisig flow.
    /// Access: configured multisig signer only
    pub fn propose_update_multisig(
        env: Env,
        proposer: Address,
        new_signers: Vec<Address>,
        new_threshold: u32,
    ) -> Result<u64, ContractError> {
        multisig::propose(
            &env,
            &proposer,
            multisig::AdminAction::UpdateMultisig(new_signers, new_threshold),
        )
    }

    /// Propose rotating `old_signer` out for `new_signer` via the multisig
    /// flow. Executing this proposal schedules the swap behind a timelock
    /// (see `finalize_signer_rotation`) rather than applying it
    /// immediately (Issue #640).
    /// Access: configured multisig signer only
    pub fn propose_rotate_signer(
        env: Env,
        proposer: Address,
        old_signer: Address,
        new_signer: Address,
    ) -> Result<u64, ContractError> {
        multisig::propose(
            &env,
            &proposer,
            multisig::AdminAction::RotateSigner(old_signer, new_signer),
        )
    }

    /// Returns the currently scheduled signer rotation, if any (Issue #640).
    /// Access: Anyone
    pub fn get_pending_signer_rotation(env: Env) -> Option<multisig::PendingRotation> {
        env.storage()
            .instance()
            .get(&DataKey::PendingSignerRotation)
    }

    /// Finalize a scheduled signer rotation once its timelock has elapsed,
    /// swapping a compromised or departing signer's key in the multisig
    /// signer set without a contract upgrade (Issue #640).
    /// Access: configured multisig signer only
    pub fn finalize_signer_rotation(env: Env, caller: Address) -> Result<(), ContractError> {
        let rotation = multisig::finalize_rotation(&env, &caller)?;
        SignerRotationFinalizedEvent {
            data: SignerRotationFinalized {
                old_signer: rotation.old_signer,
                new_signer: rotation.new_signer,
            },
        }
        .publish(&env);
        Ok(())
    }

    /// Cancel a pending signer rotation before it takes effect — the
    /// reaction mechanism the timelock exists to enable if a scheduled
    /// rotation looks malicious or mistaken (Issue #640).
    /// Access: configured multisig signer only
    pub fn cancel_signer_rotation(env: Env, caller: Address) -> Result<(), ContractError> {
        let rotation = multisig::cancel_rotation(&env, &caller)?;
        SignerRotationCancelledEvent {
            data: SignerRotationCancelled {
                old_signer: rotation.old_signer,
                new_signer: rotation.new_signer,
            },
        }
        .publish(&env);
        Ok(())
    }

    /// Approve a pending multisig proposal.
    /// Access: configured multisig signer only
    pub fn sign_proposal(env: Env, signer: Address, proposal_id: u64) -> Result<(), ContractError> {
        multisig::sign(&env, &signer, proposal_id)
    }

    /// Execute a multisig proposal once its approval threshold has been
    /// met, applying the action it authorized.
    /// Access: configured multisig signer only
    pub fn execute_proposal(
        env: Env,
        caller: Address,
        proposal_id: u64,
    ) -> Result<(), ContractError> {
        let action = multisig::execute(&env, &caller, proposal_id)?;
        // Issue #1439: counted before the action runs — `UpdateMultisig`
        // replaces the signer set the count is taken against.
        let signer_count = multisig::counted_approvals(&env, proposal_id);
        let log = |name: &str| {
            record_multisig_admin_action(&env, name, proposal_id, &caller, signer_count)
        };
        match action {
            // Issue #1439: pause/unpause are exempt from cooldowns on both
            // paths (see the rate-limiting notes in access.rs) but are logged.
            multisig::AdminAction::Pause => {
                log("pause");
                set_paused(&env, true);
                ContractPausedEvent {
                    data: ContractPaused {
                        timestamp: env.ledger().timestamp(),
                    },
                }
                .publish(&env);
            }
            multisig::AdminAction::Unpause => {
                log("unpause");
                set_paused(&env, false);
                ContractUnpausedEvent {
                    data: ContractUnpaused {
                        timestamp: env.ledger().timestamp(),
                    },
                }
                .publish(&env);
            }
            multisig::AdminAction::RemoveToken(token) => {
                // Issue #1439: same cooldown key as direct `remove_token`.
                check_rate_limit(&env, "remove_token", DEFAULT_RATE_LIMIT_LEDGERS)?;
                log("remove_token");
                env.storage()
                    .persistent()
                    .set(&StorageKey::ApprovedToken(token.clone()), &false);
                let list: Vec<Address> = env
                    .storage()
                    .persistent()
                    .get(&DataKey::TokenList)
                    .unwrap_or(Vec::new(&env));
                let mut pruned: Vec<Address> = Vec::new(&env);
                for t in list.iter() {
                    if t != token {
                        pruned.push_back(t);
                    }
                }
                env.storage().persistent().set(&DataKey::TokenList, &pruned);
                TokenRemovedEvent {
                    token: token.clone(),
                    data: TokenRemoved { token },
                }
                .publish(&env);
            }
            multisig::AdminAction::SetFeeRate(rate) => {
                validate_fee_rate(rate)?;
                // Issue #1439: same cooldown key as direct `update_fee_rate`.
                check_rate_limit(&env, "update_fee_rate", ECONOMIC_PARAM_COOLDOWN_LEDGERS)?;
                log("update_fee_rate");
                let old_rate: u32 = env
                    .storage()
                    .instance()
                    .get(&StorageKey::FeeRate)
                    .unwrap_or(0);
                env.storage().instance().set(&StorageKey::FeeRate, &rate);
                let pn = Symbol::new(&env, "protocol_fee_rate_bps");
                ParameterUpdatedEvent {
                    param_name: pn.clone(),
                    updated_by: caller.clone(),
                    data: ParameterUpdated {
                        param_name: pn,
                        old_value: old_rate as i128,
                        new_value: rate as i128,
                        updated_by: caller.clone(),
                    },
                }
                .publish(&env);
            }
            multisig::AdminAction::SetMaxDiscount(rate) => {
                validate_max_discount(rate)?;
                // Issue #1439: same cooldown key as direct `update_max_discount`.
                check_rate_limit(
                    &env,
                    "update_max_discount",
                    ECONOMIC_PARAM_COOLDOWN_LEDGERS,
                )?;
                log("update_max_discount");
                let old_rate: u32 = env
                    .storage()
                    .instance()
                    .get(&StorageKey::MaxDiscountRate)
                    .unwrap_or(0);
                env.storage()
                    .instance()
                    .set(&StorageKey::MaxDiscountRate, &rate);
                let pn = Symbol::new(&env, "max_discount_rate_bps");
                ParameterUpdatedEvent {
                    param_name: pn.clone(),
                    updated_by: caller.clone(),
                    data: ParameterUpdated {
                        param_name: pn,
                        old_value: old_rate as i128,
                        new_value: rate as i128,
                        updated_by: caller.clone(),
                    },
                }
                .publish(&env);
            }
            multisig::AdminAction::UpdateMultisig(new_signers, new_threshold) => {
                if !multisig::is_valid_config(&new_signers, new_threshold) {
                    return Err(ContractError::InvalidMultisigConfig);
                }
                // No direct-admin equivalent: logged, not cooldown-gated (a
                // signer-set change already needs the current threshold).
                log("update_multisig");
                let updated = multisig::MultisigAdmin {
                    signers: new_signers,
                    threshold: new_threshold,
                };
                env.storage()
                    .instance()
                    .set(&DataKey::MultisigAdmin, &updated);
            }
            multisig::AdminAction::RotateSigner(old_signer, new_signer) => {
                let rotation =
                    multisig::schedule_rotation(&env, old_signer.clone(), new_signer.clone())?;
                // No direct-admin equivalent: logged, not cooldown-gated (the
                // swap itself sits behind the rotation timelock).
                log("rotate_signer");
                SignerRotationScheduledEvent {
                    data: SignerRotationScheduled {
                        old_signer,
                        new_signer,
                        effective_at: rotation.effective_at,
                    },
                }
                .publish(&env);
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------
    // upgrade (Issue #48, #539)
    // ------------------------------------------------------------
/// Upgrade the contract to a new WASM hash.
///
/// # Arguments
/// * `env` — host environment
/// * `new_wasm_hash` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn upgrade(env: Env, new_wasm_hash: BytesN<32>) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(&env, "upgrade", UPGRADE_COOLDOWN_LEDGERS)?;
        record_admin_action(&env, "upgrade");

        let admin = get_admin(&env).ok_or(ContractError::Unauthorized)?;

        // Issue #1082: Reject the upgrade if any live persistent storage entry
        // that carries TTL-managed data (InvoiceCore, InvoiceMetadata, FundQueue,
        // FundQueueOpenedAt, QueueResolution) has a remaining TTL below the
        // minimum safety threshold.  This prevents an upgrade from silently
        // proceeding while critical data is on the verge of expiry, which would
        // cause data loss in the new WASM without any on-chain indication.
        crate::storage::validate_ttl_fields_pre_upgrade(&env)?;

        // Issue #539 / #1444: perform the upgrade via the Soroban deployer.
        env.deployer().update_current_contract(soroban_sdk::ContractExecutable::Wasm(
            new_wasm_hash.clone(),
        ));

        ContractUpgradedEvent {
            admin: admin.clone(),
            data: ContractUpgraded {
                admin,
                new_wasm_hash,
                timestamp: env.ledger().timestamp(),
            },
        }
        .publish(&env);

        Ok(())
    }

    /// Return up to `limit` most recent executed admin actions, newest
    /// first, so admin activity can be reviewed on-chain (e.g. by SCF
    /// reviewers or the community) without replaying the full event log
    /// (Issue #645). Capped at `ADMIN_ACTION_LOG_CAPACITY` entries.
    /// Access: Anyone
    pub fn get_recent_admin_actions(env: Env, limit: u32) -> Vec<AdminActionRecord> {
        access::get_recent_admin_actions(&env, limit)
    }

    /// Issue #1439: for the admin action log entry `seq`, the multisig
    /// proposal id, executing signer and counted approvals if it was
    /// executed via `execute_proposal`; `None` for a direct-admin action or
    /// an entry no longer in the ring buffer.
    /// Access: Anyone
    pub fn get_admin_action_origin(env: Env, seq: u64) -> Option<MultisigActionOrigin> {
        access::get_admin_action_origin(&env, seq)
    }

    /// Issue #1444: the address allowed to call `upgrade` (the admin), so
    /// tooling can read every contract's upgrade authority the same way.
    /// Access: Anyone
    pub fn get_upgrade_authority(env: Env) -> Result<Address, ContractError> {
        get_admin(&env).ok_or(ContractError::Unauthorized)
    }

    // Issue #539: Return the current on-chain storage schema version.
    /// `get_storage_version` contract entry point.
///
/// Access: Anyone
pub fn get_storage_version(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&crate::storage::DataKey::StorageVersion)
            .unwrap_or(1)
    }

    // Issue #539: Migrate storage from an older schema version to the current
    // version. Can only be called by admin. This allows incremental storage
    // layout changes to be applied atomically after an upgrade.
    //
    // Issue #859 documented exemption (no rate limit): storage migrations are
    // one-shot, version-gated (a second call at the current version is a
    // no-op) ops that typically must run *immediately* after an upgrade —
    // clamping them to the upgrade cooldown would block time-critical
    // post-upgrade repairs. Every call is already audited via
    // `record_admin_action` and gated by `require_admin`.
    pub fn migrate(env: Env) -> Result<u32, ContractError> {
        require_admin(&env)?;
        record_admin_action(&env, "migrate");

        let current: u32 = env
            .storage()
            .instance()
            .get(&crate::storage::DataKey::StorageVersion)
            .unwrap_or(1);

        if current >= crate::constants::CURRENT_STORAGE_VERSION {
            return Ok(current);
        }

        // Add migration steps here as the storage schema evolves.
        // Example for v1 → v2:
        // if current < 2 {
        //     // migrate from v1 to v2
        // }

        // v3 (Issue #1070): submit/batch/convert no longer fall back to 6
        // decimals. Backfill the bootstrap tokens with the precision they
        // were effectively using so legacy deployments keep working. Only
        // missing entries are written; existing values are never changed.
        if current < 3 {
            if let Some(config) = crate::storage::get_config(&env) {
                for (token, decimals) in [
                    (config.usdc_sac_address, 6_u32),
                    (config.eurc_sac_address, 6_u32),
                    (config.xlm_sac_address, 7_u32),
                ] {
                    let key = crate::storage::DataKey::TokenDecimals(token);
                    if !env.storage().persistent().has(&key) {
                        env.storage().persistent().set(&key, &decimals);
                    }
                }
            }
        }

        env.storage().instance().set(
            &crate::storage::DataKey::StorageVersion,
            &crate::constants::CURRENT_STORAGE_VERSION,
        );

        crate::events::StorageMigrated {
            from_version: current,
            to_version: crate::constants::CURRENT_STORAGE_VERSION,
            timestamp: env.ledger().timestamp(),
        }
        .publish(&env);

        Ok(crate::constants::CURRENT_STORAGE_VERSION)
    }

    // ------------------------------------------------------------
    // rehearse_rollback (Issue #1083)
    // ------------------------------------------------------------
    /// Dry-run rollback-safety rehearsal for the invoice storage layout.
    ///
    /// Samples the most-recent `ROLLBACK_SAMPLE_SIZE` invoice IDs and
    /// verifies that each one satisfies the *rollback-safe invariant*:
    ///
    /// ```text
    /// Invoice(id) present  OR  (InvoiceCore(id) AND InvoiceMetadata(id)) both present
    /// ```
    ///
    /// An invoice with only one half of the split format (orphaned entry)
    /// would be invisible to a v1 (pre-split) WASM after rollback.  This
    /// function detects such entries **before** a rollback is executed so
    /// the admin can repair them first.
    ///
    /// The function is **read-only** — it never modifies storage.  Calling
    /// it is safe at any time; there are no side-effects other than the
    /// emitted event.
    ///
    /// # Returns
    ///
    /// * `Ok(RollbackRehearsalReport)` — all sampled invoices satisfy the
    ///   invariant; a rollback is safe from a storage-completeness
    ///   perspective.
    /// * `Err(RollbackUnsafe)` — at least one orphaned entry was found;
    ///   **do not roll back** until entries are repaired.
    ///
    /// # Access
    ///
    /// Admin only (not rate-limited — this is a read-only diagnostic that
    /// must be callable immediately before a rollback without cooldown
    /// friction, similar to `migrate`).
    pub fn rehearse_rollback(
        env: Env,
    ) -> Result<crate::events::RollbackRehearsalReport, ContractError> {
        require_admin(&env)?;
        record_admin_action(&env, "rehearse_rollback");

        let admin = get_admin(&env).ok_or(ContractError::Unauthorized)?;

        // Run the pure storage-completeness check.
        let report = crate::storage::check_rollback_safety(&env)?;

        // Emit an auditable on-chain event regardless of outcome.
        // (check_rollback_safety only returns Ok when rollback_safe==true,
        //  so if we reach here the rehearsal passed.)
        crate::events::RollbackRehearsalCompletedEvent {
admin: admin.clone(),
data: RollbackRehearsalCompleted {
                admin,
                report: report.clone(),
                timestamp: env.ledger().timestamp(),
            },
}
.publish(&env);

        Ok(report)
    }

/// Update the fee tier configuration. Admin or governance only.
///
/// # Arguments
/// * `env` — host environment
/// * `tiers` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn update_fee_tiers(env: Env, tiers: Vec<(i128, u32)>) -> Result<(), ContractError> {
        require_admin(&env)?;
        // Issue #1061: reject a tier configuration larger than the declared
        // budget before it is stored. `effective_fee_rate` walks the whole list
        // on every settlement, so this keeps `mark_paid`'s per-invocation cost
        // bounded regardless of what governance supplies. Checked after
        // `require_admin` so authorization still takes precedence.
        if tiers.len() > MAX_FEE_TIERS {
            return Err(ContractError::TooManyFeeTiers);
        }
        for (_, rate) in tiers.iter() {
            validate_fee_rate(rate)?;
        }
        check_rate_limit(&env, "update_fee_tiers", ECONOMIC_PARAM_COOLDOWN_LEDGERS)?;
        record_admin_action(&env, "update_fee_tiers");
        let admin = get_admin(&env).ok_or(ContractError::Unauthorized)?;

        env.storage().instance().set(&StorageKey::FeeTiers, &tiers);

        crate::events::FeeTiersUpdated {
            admin: admin.clone(),
            tier_count: tiers.len(),
        }
        .publish(&env);

        Ok(())
    }

    /// Return the configured fee tiers.
    /// Access: Anyone
    pub fn get_fee_tiers(env: Env) -> Vec<(i128, u32)> {
        env.storage()
            .instance()
            .get(&StorageKey::FeeTiers)
            .unwrap_or(Vec::new(&env))
    }

    /// Compute the effective fee rate (in basis points) for a given invoice amount.
    /// Falls back to the flat FeeRate when no tiers are configured.
    fn effective_fee_rate(env: &Env, invoice_amount: i128) -> u32 {
        let tiers: Vec<(i128, u32)> = env
            .storage()
            .instance()
            .get(&StorageKey::FeeTiers)
            .unwrap_or(Vec::new(env));

        if !tiers.is_empty() {
            // Tiers are stored sorted ascending by min_amount.
            // Walk backwards to find the last tier whose min_amount <= invoice_amount.
            let mut best_rate: u32 = 0;
            for i in 0..tiers.len() {
                let (min_amount, rate) = tiers.get(i).unwrap();
                if invoice_amount >= min_amount {
                    best_rate = rate;
                }
            }
            best_rate
        } else {
            env.storage()
                .instance()
                .get(&StorageKey::FeeRate)
                .unwrap_or(0)
        }
    }

    // ------------------------------------------------------------
    // get_contract_stats (read-only view)
    // ------------------------------------------------------------
    /// Access: Anyone
    pub fn get_contract_stats(env: Env) -> ContractStats {
        get_contract_stats(&env)
    }

    // ------------------------------------------------------------
    // get_outstanding_principal (read-only view)
    // ------------------------------------------------------------
    /// Issue #1363: current outstanding principal for `token` — funded
    /// capital extended to invoices in that token that has not yet been
    /// repaid or refunded. Returns `0` for a token that has never been
    /// funded (explicit empty-token default; this never traps).
    ///
    /// Access: Anyone
    pub fn get_outstanding_principal(env: Env, token: Address) -> i128 {
        invoice::get_outstanding_principal(&env, &token)
    }

    // ------------------------------------------------------------
    // Pause state (read-only view)
    // ------------------------------------------------------------
    /// Whether the contract is currently paused. Complements
    /// `get_protocol_status` for callers that only need the flag.
    /// Access: Anyone
    pub fn is_paused(env: Env) -> bool {
        crate::invoice::is_paused(&env)
    }

    // ------------------------------------------------------------
    // get_protocol_status (read-only view — Issue #775)
    // ------------------------------------------------------------
    /// Operationally-relevant protocol state in one call, for public
    /// incident transparency ("is it paused, and why"). Safe to expose
    /// publicly; the indexer mirrors this at `GET /protocol-status`.
    ///
    /// Access: Anyone
    pub fn get_protocol_status(env: Env) -> ProtocolStatus {
        let admin = get_admin(&env).unwrap_or_else(|| env.current_contract_address());

        let multisig: Option<multisig::MultisigAdmin> =
            env.storage().instance().get(&DataKey::MultisigAdmin);
        let (multisig_configured, multisig_threshold, multisig_signer_count) = match multisig {
            Some(m) => (true, m.threshold, m.signers.len()),
            None => (false, 0u32, 0u32),
        };

        // Count tripped oracle circuit breakers across every feed type and
        // every allowlisted token. `is_oracle_circuit_tripped` is a plain
        // storage read (sticky flag), so this stays a cheap, non-erroring view.
        let tokens: Vec<Address> = env
            .storage()
            .persistent()
            .get(&DataKey::TokenList)
            .unwrap_or_else(|| Vec::new(&env));
        let feed_types = [
            OracleFeedType::Price,
            OracleFeedType::Identity,
            OracleFeedType::Credit,
        ];
        let mut oracle_circuits_tripped: u32 = 0;
        for feed_type in feed_types.iter() {
            for token in tokens.iter() {
                if oracle_registry::is_oracle_circuit_tripped(&env, *feed_type, &token) {
                    oracle_circuits_tripped += 1;
                }
            }
        }

        ProtocolStatus {
            paused: is_paused(&env),
            last_pause_timestamp: get_last_pause_timestamp(&env),
            admin,
            multisig_configured,
            multisig_threshold,
            multisig_signer_count,
            oracle_circuit_tripped: oracle_circuits_tripped > 0,
            oracle_circuits_tripped,
        }
    }

    // ------------------------------------------------------------
    // list_invoices_by_submitter (Paginated)
    // ------------------------------------------------------------
    /// Access: Anyone
    pub fn list_invoices_by_submitter(
        env: Env,
        submitter: Address,
        page: u32,
        page_size: u32,
    ) -> Vec<Invoice> {
        let page_size = page_size.min(50);
        let invoice_ids = get_submitter_invoices(&env, &submitter);
        let total_invoices = invoice_ids.len();

        let start = page.saturating_mul(page_size);
        if start >= total_invoices {
            return Vec::new(&env);
        }

        let end = start.saturating_add(page_size).min(total_invoices);
        let mut result = Vec::new(&env);

        for i in start..end {
            if let Some(id) = invoice_ids.get(i) {
                // Issue #1167: skip a dangling index entry rather than trapping
                // the whole read-only query via load_invoice's
                // `expect("invoice not found")`. The paginated views cannot
                // surface a ContractError, so skipping is the fail-soft path.
                if let Some(invoice) = try_load_invoice(&env, id) {
                    result.push_back(invoice);
                }
            }
        }

        result
    }

    // ------------------------------------------------------------
    // list_invoices_by_payer (Paginated) — Issue #1354
    // ------------------------------------------------------------
    /// Payer-scoped counterpart to `list_invoices_by_submitter`/
    /// `list_invoices_by_lp`, backed by the `PayerInvoices` index
    /// maintained atomically alongside the invoice record in
    /// `submit_invoice`/`submit_invoices_batch`. Same page-size cap (50)
    /// and ordering (creation order, oldest first) as the other two —
    /// adjacent pages over an unchanged ledger never skip or repeat an
    /// id, since both read the same stable, append-only index. A missing
    /// index (payer never submitted-to) returns an explicit empty page,
    /// and a malformed `page_size` of 0 does too, rather than looping
    /// forever or erroring.
    ///
    /// Read-only: performs no writes.
    ///
    /// Access: Anyone
    pub fn list_invoices_by_payer(
        env: Env,
        payer: Address,
        page: u32,
        page_size: u32,
    ) -> Vec<Invoice> {
        let page_size = page_size.min(50);
        let invoice_ids = get_payer_invoices(&env, &payer);
        let total_invoices = invoice_ids.len();

        let start = page.saturating_mul(page_size);
        if start >= total_invoices {
            return Vec::new(&env);
        }

        let end = start.saturating_add(page_size).min(total_invoices);
        let mut result = Vec::new(&env);

        for i in start..end {
            if let Some(id) = invoice_ids.get(i) {
                if let Some(invoice) = try_load_invoice(&env, id) {
                    result.push_back(invoice);
                }
            }
        }

        result
    }

    // ------------------------------------------------------------
    // list_invoices_by_lp (Paginated)
    // ------------------------------------------------------------
    /// Access: Anyone
    pub fn list_invoices_by_lp(env: Env, lp: Address, page: u32, page_size: u32) -> Vec<Invoice> {
        let page_size = page_size.min(50);
        let invoice_ids = get_lp_invoices(&env, &lp);
        let total_invoices = invoice_ids.len();

        let start = page.saturating_mul(page_size);
        if start >= total_invoices {
            return Vec::new(&env);
        }

        let end = start.saturating_add(page_size).min(total_invoices);
        let mut result = Vec::new(&env);

        for i in start..end {
            if let Some(id) = invoice_ids.get(i) {
                // Issue #1167: skip a dangling index entry rather than trapping
                // the whole read-only query via load_invoice's
                // `expect("invoice not found")`. The paginated views cannot
                // surface a ContractError, so skipping is the fail-soft path.
                if let Some(invoice) = try_load_invoice(&env, id) {
                    result.push_back(invoice);
                }
            }
        }

        result
    }

    // ------------------------------------------------------------
    // list_invoices_by_lp_cursor (cursor-paginated alternative)
    // ------------------------------------------------------------
    /// Cursor-paginated alternative to `list_invoices_by_lp` (Issue #1355):
    /// see `invoice::list_invoices_by_lp_cursor` for the full continuation
    /// and staleness semantics. `list_invoices_by_lp` is unchanged and
    /// remains ABI-compatible for existing callers.
    ///
    /// Access: Anyone
    pub fn list_invoices_by_lp_cursor(
        env: Env,
        lp: Address,
        cursor: Option<invoice::LpInvoiceCursor>,
        page_size: u32,
    ) -> Result<invoice::LpInvoicePage, ContractError> {
        invoice::list_invoices_by_lp_cursor(&env, &lp, cursor, page_size)
    }

    // ------------------------------------------------------------
    // submit_invoice (NOW TOKEN-AWARE)
    // ------------------------------------------------------------
    /// Access: Submitter only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// Starts the lifecycle in `Pending` with `amount_funded == amount_paid == 0` [ST-1].
    pub fn submit_invoice(
        env: Env,
        freelancer: Address,
        payer: Address,
        amount: i128,
        due_date: u64,
        discount_rate: u32,
        token: Address,
        referral_code: ReferralCode,
    ) -> Result<u64, ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        require_submitter(&env, &freelancer)?;

        validate_parties(&freelancer, &payer)?;

        if discount_rate == 0 || discount_rate > crate::constants::MAX_DISCOUNT_RATE {
            return Err(ContractError::InvalidDiscountRate);
        }

        // Issue #655: staged mainnet rollout — reject invoices above the
        // governance-configured per-invoice cap. 0 = uncapped (default).
        let max_invoice_amount = get_max_invoice_amount(&env);
        if max_invoice_amount > 0 && amount > max_invoice_amount {
            return Err(ContractError::MaxInvoiceAmountExceeded);
        }

        // token validation
        if !is_approved_token(&env, &token) {
            return Err(ContractError::Unauthorized);
        }

        // Issue #1051: the amount floor is enforced solely through the token's
        // *registered* decimal precision, which fails closed with
        // `TokenDecimalsNotConfigured` when absent. The former decimals-blind
        // pre-check (`validate_invoice_terms`, hardcoded 6-decimal floor) has
        // been removed: it compared the amount against an assumed scale and so
        // weakened precision — for a 7-decimal asset it under-enforced the
        // floor by 10x — had it ever run without this token-aware check after it.
        validate_invoice_terms_with_token(&env, amount, due_date, discount_rate, &token)?;

        let id = next_invoice_id(&env)?;

        // Capture the freelancer's reputation score at submission time
        let submitter_reputation = get_payer_score(&env, &freelancer);

        let invoice = Invoice {
            id,
            freelancer: freelancer.clone(),
            payer,
            token,
            amount,
            due_date: due_date.try_into().unwrap(),
            discount_rate,
            status: InvoiceStatus::Pending,
            funder: None,
            funded_at: None,
            amount_funded: 0,
            amount_paid: 0,
            referral_code: referral_code.clone(),
            submitter_reputation,
        };

        save_invoice(&env, &invoice);

        // Issue #1360: lifecycle timestamp — recorded once, on this
        // freshly allocated id.
        invoice::record_invoice_submitted(&env, id, env.ledger().timestamp());

        // Update submitter index
        add_invoice_to_submitter(&env, &freelancer, id);

        // Issue #1354: payer-scoped index, maintained atomically alongside
        // the invoice record and the submitter index above.
        add_invoice_to_payer(&env, &invoice.payer, id);

        // Increment total invoices counter
        increment_total_invoices(&env);

        // Increment detailed reputation invoices_submitted count
        increment_invoices_submitted(&env, &freelancer);

        InvoiceSubmittedEvent {
            invoice_id: invoice.id,
            freelancer: invoice.freelancer.clone(),
            payer: invoice.payer.clone(),
            data: InvoiceSubmitted {
                invoice_id: invoice.id,
                freelancer: invoice.freelancer.clone(),
                payer: invoice.payer.clone(),
                token: invoice.token.clone(),
                amount: invoice.amount,
                due_date: u64::from(invoice.due_date),
                discount_rate: invoice.discount_rate,
                referral_code: referral_code.clone(),
                status: invoice.status.clone(),
                timestamp: env.ledger().timestamp(),
            },
        }
        .publish(&env);

        // Track referral count if provided
        record_referral(&env, &referral_code)?;

        Ok(id)
    }

    // ------------------------------------------------------------
    // quote_invoice_submission (read-only preflight)
    // ------------------------------------------------------------
    /// Issue #1357: validates the exact terms `submit_invoice` would
    /// receive, without allocating an id, reserving volume, or writing any
    /// storage. `terms_check` delegates to the *same*
    /// `validate_invoice_terms_with_token` helper `submit_invoice` calls,
    /// so the two can never silently drift on the amount/date/
    /// governance-discount-cap rules — only the independent, one-line
    /// checks (self-invoice, the constant discount cap, the per-invoice
    /// volume cap, token approval) are necessarily re-expressed here, since
    /// `submit_invoice` inlines them rather than calling a shared helper.
    ///
    /// `payer_reputation` is informational, not a pass/fail gate:
    /// `submit_invoice` records this score on the invoice but does not
    /// reject based on it. Advisory across ledger changes — governance
    /// parameters, token approval, or the volume cap can all change
    /// between this call and a later `submit_invoice`.
    ///
    /// Deliberately does not call `require_auth()` anywhere — a pure
    /// public validation must never require authorization.
    ///
    /// Access: Anyone
    pub fn quote_invoice_submission(
        env: Env,
        freelancer: Address,
        payer: Address,
        amount: i128,
        due_date: u64,
        discount_rate: u32,
        token: Address,
        referral_code: ReferralCode,
    ) -> InvoiceSubmissionQuote {
        let self_invoice_check = match validate_parties(&freelancer, &payer) {
            Ok(()) => CheckOutcome::Ok,
            Err(e) => CheckOutcome::Failed(e as u32),
        };

        let discount_check = if discount_rate == 0
            || discount_rate > crate::constants::MAX_DISCOUNT_RATE
        {
            CheckOutcome::Failed(ContractError::InvalidDiscountRate as u32)
        } else {
            CheckOutcome::Ok
        };

        let volume_check = {
            let max_invoice_amount = get_max_invoice_amount(&env);
            if max_invoice_amount > 0 && amount > max_invoice_amount {
                CheckOutcome::Failed(ContractError::MaxInvoiceAmountExceeded as u32)
            } else {
                CheckOutcome::Ok
            }
        };

        let token_check = if !is_approved_token(&env, &token) {
            CheckOutcome::Failed(ContractError::Unauthorized as u32)
        } else {
            CheckOutcome::Ok
        };

        let terms_check = match validate_invoice_terms_with_token(
            &env,
            amount,
            due_date,
            discount_rate,
            &token,
        ) {
            Ok(()) => CheckOutcome::Ok,
            Err(e) => CheckOutcome::Failed(e as u32),
        };

        let payer_reputation = get_payer_score(&env, &freelancer);

        let all_ok = matches!(self_invoice_check, CheckOutcome::Ok)
            && matches!(discount_check, CheckOutcome::Ok)
            && matches!(volume_check, CheckOutcome::Ok)
            && matches!(token_check, CheckOutcome::Ok)
            && matches!(terms_check, CheckOutcome::Ok);

        let accepted_terms = if all_ok {
            Some(InvoiceParams {
                freelancer,
                payer,
                amount,
                due_date,
                discount_rate,
                token,
                referral_code,
            })
        } else {
            None
        };

        InvoiceSubmissionQuote {
            self_invoice_check,
            discount_check,
            volume_check,
            token_check,
            terms_check,
            payer_reputation,
            accepted_terms: accepted_terms.into(),
        }
    }

    // ------------------------------------------------------------
    // update_invoice
    // ------------------------------------------------------------
    /// Access: Submitter only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Pending -> Pending` only; terms can change only while nothing is funded [ST-1]. The
    /// `Expired` write on the error path is rolled back [NE-4].
    pub fn update_invoice(
        env: Env,
        freelancer: Address,
        invoice_id: u64,
        amount: i128,
        due_date: u64,
        discount_rate: u32,
    ) -> Result<(), ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;
        require_submitter_by_id(&env, &freelancer, invoice_id)?;

        // Issue #1430: refuse only. Writing `Expired` here would be rolled back
        // with the Err anyway; `expire_invoice` is the path to `Expired`.
        if invoice.status == InvoiceStatus::Pending
            && env.ledger().timestamp() >= u64::from(invoice.due_date)
        {
            return Err(ContractError::InvoiceExpired);
        }

        match invoice.status {
            InvoiceStatus::Pending => {}
            InvoiceStatus::PartiallyFunded | InvoiceStatus::Funded => {
                return Err(ContractError::AlreadyFunded)
            }
            InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
            InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
            InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
            InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
            InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
            InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
        }

        // Issue #489 / #1051: validate with token-aware minimum so updating
        // cannot push the amount below the token-specific floor (e.g. XLM).
        // The former decimals-blind pre-check (`validate_invoice_terms`, a
        // hardcoded 6-decimal floor) has been removed: it weakened precision
        // by comparing the amount against an assumed scale instead of the
        // token's registered decimals, which fail closed.
        validate_invoice_terms_with_token(&env, amount, due_date, discount_rate, &invoice.token)?;

        invoice.amount = amount;
        invoice.due_date = due_date.try_into().unwrap();
        invoice.discount_rate = discount_rate;

        save_invoice(&env, &invoice);

        InvoiceUpdatedEvent {
            invoice_id: invoice.id,
            freelancer: invoice.freelancer.clone(),
            payer: invoice.payer.clone(),
            data: InvoiceUpdated {
                invoice_id: invoice.id,
                freelancer: invoice.freelancer.clone(),
                payer: invoice.payer.clone(),
                token: invoice.token.clone(),
                amount: invoice.amount,
                due_date: u64::from(invoice.due_date),
                discount_rate: invoice.discount_rate,
                status: invoice.status.clone(),
            },
        }
        .publish(&env);

        Ok(())
    }

    // ------------------------------------------------------------
    // convert_invoice_token
    // ------------------------------------------------------------
    /// Access: Submitter only
    pub fn convert_invoice_token(
        env: Env,
        freelancer: Address,
        invoice_id: u64,
        new_token: Address,
    ) -> Result<(), ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;
        require_submitter_by_id(&env, &freelancer, invoice_id)?;

        // Only allowed in Pending state
        if invoice.status != InvoiceStatus::Pending {
            match invoice.status {
                InvoiceStatus::PartiallyFunded | InvoiceStatus::Funded => {
                    return Err(ContractError::AlreadyFunded)
                }
                InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
                _ => return Err(ContractError::Unauthorized), // Generic unauthorized for other states
            }
        }

        // Check if invoice is expired (mirroring update_invoice logic).
        // Issue #1430: refuse only; `expire_invoice` is the path to `Expired`.
        if env.ledger().timestamp() >= u64::from(invoice.due_date) {
            return Err(ContractError::InvoiceExpired);
        }

        // New token must be in the allowlist
        if !is_approved_token(&env, &new_token) {
            return Err(ContractError::Unauthorized);
        }
        // Issue #1070: and must have registered decimals.
        token_safety::registered_token_decimals(&env, &new_token)?;

        let old_token = invoice.token.clone();
        invoice.token = new_token.clone();

        save_invoice(&env, &invoice);

        InvoiceTokenChangedEvent {
            invoice_id: invoice_id,
            data: InvoiceTokenChanged {
                invoice_id,
                old_token,
                new_token,
            },
        }
        .publish(&env);

        Ok(())
    }

    // ------------------------------------------------------------
    // preview_token_conversion (read-only view)
    // ------------------------------------------------------------
    /// Issue #1361: previews `convert_invoice_token(invoice_id, new_token)`
    /// without performing it — no storage write, no event, no auth check.
    ///
    /// Invoice-level blockers (not found, paused, not `Pending`, or a
    /// `Pending` invoice that is already past its due date) are surfaced as
    /// the exact same typed `Err` the real call would return, since those
    /// make the invoice itself unpreviewable, independent of which token is
    /// proposed. Neither this preview nor `convert_invoice_token` writes
    /// `Expired` (Issue #1430); `expire_invoice` does.
    ///
    /// Token-level outcomes (the proposed token missing from the governance
    /// allowlist, or missing registered decimals) do not error — they are
    /// reported via `eligible: false` / `destination_decimals: None` on the
    /// returned preview, since inspecting an unsupported destination token
    /// without an authenticated transaction is this preview's whole point.
    ///
    /// # Errors
    /// * `ContractPaused`, `InvoiceNotFound`, `AlreadyFunded`, `AlreadyPaid`,
    ///   `Unauthorized` (other terminal statuses), `InvoiceExpired` — mirror
    ///   `convert_invoice_token`'s own invoice-level errors exactly.
    ///
    /// Access: Anyone
    pub fn preview_token_conversion(
        env: Env,
        invoice_id: u64,
        new_token: Address,
    ) -> Result<invoice::ConversionPreview, ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        let invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        if invoice.status != InvoiceStatus::Pending {
            return match invoice.status {
                InvoiceStatus::PartiallyFunded | InvoiceStatus::Funded => {
                    Err(ContractError::AlreadyFunded)
                }
                InvoiceStatus::Paid => Err(ContractError::AlreadyPaid),
                _ => Err(ContractError::Unauthorized),
            };
        }

        if env.ledger().timestamp() >= u64::from(invoice.due_date) {
            return Err(ContractError::InvoiceExpired);
        }

        let destination_decimals = if is_approved_token(&env, &new_token) {
            token_safety::registered_token_decimals(&env, &new_token).ok()
        } else {
            None
        };

        Ok(invoice::ConversionPreview {
            invoice_id,
            current_token: invoice.token.clone(),
            proposed_token: new_token,
            eligible: destination_decimals.is_some(),
            destination_decimals,
            face_value: invoice.amount,
        })
    }

    // ------------------------------------------------------------
    // submit_invoices_batch
    // ------------------------------------------------------------
    /// Access: Submitter only (every distinct `freelancer` in the batch must authorize)
    ///
    /// # Atomicity (audited, Issue: batch partial-failure)
    /// The batch is **all-or-nothing**. Any `Err` returned from this function
    /// makes the whole contract invocation fail, and the Soroban host discards
    /// every storage write and event made earlier in the same invocation. So a
    /// failure on invoice N leaves no invoice, submitter-index entry,
    /// `total_invoices`/`invoices_submitted` increment, referral count or ID
    /// allocation from invoices `0..N`. There is no partial-success result:
    /// the call returns either one ID per input invoice (in input order) or an
    /// error. Callers must not parse a failed call for "which succeeded".
    ///
    /// # Per-invoice validation
    /// Each entry is held to the same rules as [`Self::submit_invoice`]:
    /// self-invoice, discount-rate cap, governance `max_invoice_amount` cap,
    /// approved token, token-decimals-aware amount floor, and due-date window.
    /// Errors are those of `submit_invoice`, plus `BatchTooLarge` (> 10
    /// entries) and `ContractPaused`. An empty batch is a no-op returning `[]`.
    pub fn submit_invoices_batch(
        env: Env,
        invoices: Vec<InvoiceParams>,
    ) -> Result<Vec<u64>, ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        if invoices.len() > 10 {
            return Err(ContractError::BatchTooLarge);
        }

        // Read once; the cap cannot change mid-invocation.
        let max_invoice_amount = get_max_invoice_amount(&env);

        let mut authenticated_freelancers: Vec<Address> = Vec::new(&env);
        let mut ids = Vec::new(&env);
        for params in invoices.iter() {
            if !authenticated_freelancers.contains(&params.freelancer) {
                require_submitter(&env, &params.freelancer)?;
                authenticated_freelancers.push_back(params.freelancer.clone());
            }

            // Parity with `submit_invoice`: these checks were previously
            // missing from the batch path, letting a batch bypass them.
            validate_parties(&params.freelancer, &params.payer)?;

            if params.discount_rate == 0 || params.discount_rate > crate::constants::MAX_DISCOUNT_RATE
            {
                return Err(ContractError::InvalidDiscountRate);
            }

            // Issue #655: governance per-invoice cap (0 = uncapped).
            if max_invoice_amount > 0 && params.amount > max_invoice_amount {
                return Err(ContractError::MaxInvoiceAmountExceeded);
            }

            if !is_approved_token(&env, &params.token) {
                return Err(ContractError::Unauthorized);
            }

            // Issue #1051: enforce the amount floor solely through the token's
            // registered decimal precision (fails closed). The former
            // decimals-blind pre-check (`validate_invoice_terms`, hardcoded
            // 6-decimal floor) weakened precision for non-6-decimal assets.
            validate_invoice_terms_with_token(
                &env,
                params.amount,
                params.due_date,
                params.discount_rate,
                &params.token,
            )?;

            let id = next_invoice_id(&env)?;

            // Capture the freelancer's reputation score at submission time
            let submitter_reputation = get_payer_score(&env, &params.freelancer);

            let invoice = Invoice {
                id,
                freelancer: params.freelancer.clone(),
                payer: params.payer,
                token: params.token,
                amount: params.amount,
                due_date: params.due_date.try_into().unwrap(),
                discount_rate: params.discount_rate,
                status: InvoiceStatus::Pending,
                funder: None,
                funded_at: None,
                amount_funded: 0,
                amount_paid: 0,
                referral_code: params.referral_code.clone(),
                submitter_reputation,
            };

            save_invoice(&env, &invoice);

            // Update submitter index
            add_invoice_to_submitter(&env, &params.freelancer, id);

            // Issue #1354: payer-scoped index — mirrors the same call in
            // submit_invoice so a batch-submitted invoice is discoverable
            // by its payer exactly like a singly-submitted one.
            add_invoice_to_payer(&env, &invoice.payer, id);

            // Increment total invoices counter
            increment_total_invoices(&env);

            // Increment detailed reputation invoices_submitted count
            // (mirrors the same call in submit_invoice so batch submission
            // does not unfairly penalise high-volume freelancers).
            increment_invoices_submitted(&env, &params.freelancer);

            InvoiceSubmittedEvent {
                invoice_id: invoice.id,
                freelancer: invoice.freelancer.clone(),
                payer: invoice.payer.clone(),
                data: InvoiceSubmitted {
                    invoice_id: invoice.id,
                    freelancer: invoice.freelancer.clone(),
                    payer: invoice.payer.clone(),
                    token: invoice.token.clone(),
                    amount: invoice.amount,
                    due_date: u64::from(invoice.due_date),
                    discount_rate: invoice.discount_rate,
                    referral_code: params.referral_code.clone(),
                    status: invoice.status.clone(),
                    timestamp: env.ledger().timestamp(),
                },
            }
            .publish(&env);

            // Track referral count if provided
            record_referral(&env, &params.referral_code)?;

            ids.push_back(id);
        }

        Ok(ids)
    }

    /// Access: Anyone
    pub fn get_referral_stats(env: Env, code: BytesN<32>) -> u64 {
        env.storage()
            .persistent()
            .get(&DataKey::ReferralCount(code))
            .unwrap_or(0)
    }

    // ================================================================
    // Issue #34: LP Priority Queue
    //
    // Design:
    //  1. Any LP calls `join_fund_queue(lp, invoice_id)` to register intent.
    //     Their current LP reputation score is snapshotted.
    //  2. Anyone can call `resolve_fund_queue(invoice_id)` to lock in the
    //     highest-score LP as the approved funder.
    //  3. `fund_invoice` checks: if a QueueResolution exists for this invoice,
    //     only the approved LP may fund it.
    //  If no LP ever joins the queue the existing first-come-first-served
    //  behaviour is preserved unchanged.
    // ================================================================

    /// Register an LP's intent to fund an invoice.
    /// The LP's current reputation score is snapshotted for ordering.
    /// Queue is kept sorted by score (descending) for O(1) resolution.
    /// Access: LP only
    pub fn join_fund_queue(env: Env, lp: Address, invoice_id: u64) -> Result<(), ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        require_lp(&env, &lp)?;

        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        // Queue resolution already happened — too late to join.
        if get_queue_resolution(&env, invoice_id).is_some() {
            return Err(ContractError::NotApprovedFunder);
        }

        let invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;
        match invoice.status {
            InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded => {}
            InvoiceStatus::Funded => return Err(ContractError::AlreadyFunded),
            InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
            InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
            InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
            InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
            InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
            InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
        }
        // Issue #1021: a Pending invoice past its due date is effectively
        // expired even before `expire_invoice` is called; do not queue on it.
        if env.ledger().timestamp() > u64::from(invoice.due_date) {
            return Err(ContractError::InvoiceExpired);
        }

        let mut queue = get_fund_queue(&env, invoice_id);

        // Prevent duplicate entries.
        for i in 0..queue.len() {
            if queue.get(i).unwrap().lp == lp {
                return Err(ContractError::AlreadyInQueue);
            }
        }

        let score = get_lp_score(&env, &lp);
        let new_request = LpFundRequest {
            lp: lp.clone(),
            score,
        };

        // Insert in sorted position (descending score).
        // This maintains the invariant: queue[0] always has the highest score.
        let mut insert_pos = queue.len();
        for i in 0..queue.len() {
            if queue.get(i).unwrap().score < score {
                insert_pos = i;
                break;
            }
        }

        // Issues #1022/#1095: the queue is bounded. When full, a joiner must strictly
        // outscore the lowest-scored entry (the tail, since the queue is sorted
        // descending) and displaces it; otherwise the join is rejected.
        if queue.len() >= crate::constants::MAX_FUND_QUEUE_LEN {
            let tail = queue.last().ok_or(ContractError::QueueFull)?;
            if score <= tail.score {
                return Err(ContractError::QueueFull);
            }
            queue.pop_back();
            crate::events::FundQueueEntryDisplacedEvent {
invoice_id: invoice_id,
data: crate::events::FundQueueEntryDisplaced {
                    invoice_id,
                    displaced_lp: tail.lp,
                    displaced_score: tail.score,
                    new_lp: lp.clone(),
                    new_score: score,
                },
}
.publish(&env);
        }

        queue.insert(insert_pos, new_request);
        save_fund_queue(&env, invoice_id, &queue);

        // MEV mitigation (Issue #MEV-1): record the ledger when the first LP
        // joins so that `resolve_fund_queue` can enforce a minimum maturity
        // delay before locking in the winner.
        try_set_fund_queue_opened_at(&env, invoice_id);

        FundRequestedEvent {
            invoice_id: invoice_id,
            lp: lp.clone(),
            data: FundRequested {
                invoice_id,
                lp,
                score,
            },
        }
        .publish(&env);

        Ok(())
    }

    /// Select the highest-reputation LP from the queue as the approved funder.
    /// Returns the winning LP address.
    /// Can be called by anyone once at least one LP has joined the queue.
    ///
    /// **Optimization Note**: The queue is maintained in sorted order (descending score)
    /// by `join_fund_queue`, so the winning score is always at index 0. The cost is
    /// O(tied_count) rather than O(1), however: Issue #708's fairness fix scans the
    /// contiguous top-score prefix (`queue[0..tied_count]`) to pick uniformly among
    /// ties. That loop is bounded by the queue length — worst case (every entry tied)
    /// it reads all `MAX_FUND_QUEUE_LEN` entries — which the
    /// `queue_resolution_tie_fanout` entry in `storage::RESOURCE_ENVELOPE` declares
    /// and `tests_benchmarks.rs` measures (Issue #1058). Access: Anyone
    pub fn resolve_fund_queue(env: Env, invoice_id: u64) -> Result<Address, ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        // Already resolved.
        if let Some(approved) = get_queue_resolution(&env, invoice_id) {
            return Ok(approved);
        }

        // Issues #1019/#1021: resolution may happen long after LPs joined.
        // Re-validate the invoice at resolution time and never lock in a
        // winner for an invoice that can no longer be funded.
        let invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;
        Self::require_queueable(&env, &invoice)?;

        let queue = get_fund_queue(&env, invoice_id);
        if queue.is_empty() {
            return Err(ContractError::NotFunded); // no one in queue
        }

        // MEV mitigation (Issue #MEV-1): enforce a minimum maturity delay so
        // that all LPs have a fair window to join before the winner is locked.
        // The delay is measured in ledger sequences (not timestamps) because
        // ledger sequence is monotonically increasing and cannot be manipulated.
        //
        // Issue #1013: fail closed, not open, when this record is missing.
        // The queue checked above is non-empty, so `try_set_fund_queue_opened_at`
        // must have run when the first LP joined — `FundQueueOpenedAt` can only
        // be absent here if it was archived (TTL lapsed) or otherwise lost, not
        // because no delay was ever required. Previously a missing record fell
        // through this gate silently, letting the queue resolve immediately
        // with no MEV-mitigation wait at all; now it is rejected instead.
        let current = env.ledger().sequence();
        let opened_at = match get_fund_queue_opened_at(&env, invoice_id) {
            Some(opened_at) => opened_at,
            None => {
                QueueResolutionAttemptedEvent {
                    invoice_id,
                    data: FundQueueResolutionAttempted {
                        invoice_id,
                        caller_ledger: 0,
                        attempted_at_ledger: current,
                        success: false,
                    },
                }
                .publish(&env);
                return Err(ContractError::QueueStateArchived);
            }
        };
        if current < opened_at.saturating_add(QUEUE_DELAY_LEDGERS) {
            // Emit an attempt event so off-chain monitors can detect MEV
            // probing even on rejected calls.
            crate::events::QueueResolutionAttemptedEvent {
invoice_id: invoice_id,
data: FundQueueResolutionAttempted {
                    invoice_id,
                    caller_ledger: opened_at,
                    attempted_at_ledger: current,
                    success: false,
                },
}
.publish(&env);
            return Err(ContractError::QueueNotMature);
        }

        // Queue is sorted by score (descending), so the highest score is at
        // index 0 — but join_fund_queue's insertion (`score < new_score`,
        // strictly less-than) breaks ties by join order, meaning the LP who
        // joins first among equal-reputation competitors always wins
        // deterministically. That's the gameable ordering the threat model
        // (docs/threat-model.md, "Add Randomness to Queue Tie-Breaking")
        // flagged as an open recommendation (Issue #708): a would-be LP with
        // knowledge of another LP's equal reputation gains nothing from
        // reputation, only from being first to submit.
        //
        // All entries tied for the top score form a contiguous prefix
        // (queue[0..tied_count]), since the queue is sorted by score alone.
        // When there's more than one, pick uniformly among them using
        // Soroban's network-seeded PRNG instead of always taking index 0.
        //
        // Issue #1019: scores are snapshotted at join time, but resolution
        // is delayed (QUEUE_DELAY_LEDGERS and beyond), so a snapshot can be
        // stale. Re-read each LP's *current* score (queue length is capped
        // by MAX_FUND_QUEUE_LEN) and pick the winner among the current
        // maximum, so a stale high snapshot cannot win.
        let mut best_score: u32 = 0;
        for i in 0..queue.len() {
            let s = get_lp_score(&env, &queue.get(i).unwrap().lp);
            if s > best_score {
                best_score = s;
            }
        }
        let mut tied: soroban_sdk::Vec<u32> = soroban_sdk::Vec::new(&env);
        for i in 0..queue.len() {
            if get_lp_score(&env, &queue.get(i).unwrap().lp) == best_score {
                tied.push_back(i);
            }
        }
        let tied_count = tied.len();
        let winner_index: u32 = if tied_count > 1 {
            // GenRange is only implemented for u64 in this soroban-sdk
            // version — generate as u64, then narrow (safe: tied.len() is
            // bounded by MAX_FUND_QUEUE_LEN).
            tied.get(env.prng().gen_range::<u64>(0..u64::from(tied.len())) as u32)
                .unwrap()
        } else {
            tied.get(0).unwrap()
        };
        let best_entry = queue
            .get(winner_index)
            .ok_or(ContractError::QueueIndexOutOfBounds)?;
        let best_lp = best_entry.lp.clone();

        save_queue_resolution(&env, invoice_id, &best_lp);

        // Issue #1027: emit FundQueueTieBroken when the winner was drawn by
        // PRNG among two or more equally-scored LPs. Lets off-chain
        // monitors measure tie frequency and per-LP tie-win rates.
        if tied_count > 1 {
            crate::events::FundQueueTieBrokenEvent {
invoice_id: invoice_id,
data: FundQueueTieBroken {
                    invoice_id,
                    tied_count,
                    winner_index,
                    approved_lp: best_lp.clone(),
                },
}
.publish(&env);
        }

        // Emit resolution attempt event (successful).
        let current_ledger = env.ledger().sequence();
        QueueResolutionAttemptedEvent {
            invoice_id: invoice_id,
            data: FundQueueResolutionAttempted {
                invoice_id,
                caller_ledger: get_fund_queue_opened_at(&env, invoice_id).unwrap_or(0),
                attempted_at_ledger: current_ledger,
                success: true,
            },
        }
        .publish(&env);

        FundQueueResolvedEvent {
            invoice_id: invoice_id,
            approved_lp: best_lp.clone(),
            data: FundQueueResolved {
                invoice_id,
                approved_lp: best_lp.clone(),
                score: best_score,
            },
        }
        .publish(&env);

        Ok(best_lp)
    }

    /// Issues #1019/#1021: an invoice can only be queued/resolved while it is
    /// still fundable. Mirrors the `fund_invoice` status gate.
    fn require_queueable(env: &Env, invoice: &invoice::Invoice) -> Result<(), ContractError> {
        match invoice.status {
            InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded => {}
            InvoiceStatus::Funded => return Err(ContractError::AlreadyFunded),
            InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
            InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
            InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
            InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
            InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
            InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
        }
        if env.ledger().timestamp() > u64::from(invoice.due_date) {
            return Err(ContractError::InvoiceExpired);
        }
        Ok(())
    }

    /// Issues #1020/#1021: permissionless recovery for a stuck fund queue.
    ///
    /// * Invoice no longer fundable (cancelled, expired, past due, funded,
    ///   paid, …): delete all queue state for it (bounded storage) and
    ///   return `Ok(None)`.
    /// * Invoice fundable and the approved LP has not funded within
    ///   `QUEUE_RESOLUTION_TTL_LEDGERS` of resolution (shortened to
    ///   `QUEUE_DELAY_LEDGERS` when the invoice is within
    ///   `NEAR_EXPIRY_WINDOW_SECS` of its due date): evict the stalled
    ///   winner, drop the resolution and restart the maturity window for the
    ///   remaining LPs. Returns `Ok(Some(evicted_lp))`. Evicted LPs may
    ///   rejoin later.
    /// * Otherwise `QueueNotStalled`.
    ///
    /// Moves no funds and grants no privilege beyond removing the stalled
    /// winner's exclusive right to fund, so it is safe to leave callable by
    /// anyone. Access: Anyone
    pub fn recover_fund_queue(
        env: Env,
        invoice_id: u64,
    ) -> Result<Option<Address>, ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }
        let invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;
        let queue = get_fund_queue(&env, invoice_id);
        let resolution = get_queue_resolution(&env, invoice_id);

        if queue.is_empty() && resolution.is_none() {
            return Err(ContractError::QueueNotStalled);
        }

        if Self::require_queueable(&env, &invoice).is_err() {
            clear_fund_queue_state(&env, invoice_id);
            crate::events::FundQueueRecoveredEvent {
invoice_id: invoice_id,
data: FundQueueRecovered {
                    invoice_id,
                    evicted_lp: resolution.clone(),
                    remaining_lps: 0,
                    purged: true,
                },
}
.publish(&env);
            return Ok(None);
        }

        let winner = resolution.ok_or(ContractError::QueueNotStalled)?;
        let resolved_at = get_queue_resolved_at(&env, invoice_id).unwrap_or(0);
        let now_ts = env.ledger().timestamp();
        let near_expiry =
            u64::from(invoice.due_date).saturating_sub(now_ts) <= crate::constants::NEAR_EXPIRY_WINDOW_SECS;
        let grace = if near_expiry {
            QUEUE_DELAY_LEDGERS
        } else {
            crate::constants::QUEUE_RESOLUTION_TTL_LEDGERS
        };
        if env.ledger().sequence() < resolved_at.saturating_add(grace) {
            return Err(ContractError::QueueNotStalled);
        }

        let mut remaining: soroban_sdk::Vec<invoice::LpFundRequest> = soroban_sdk::Vec::new(&env);
        for i in 0..queue.len() {
            let entry = queue.get(i).unwrap();
            if entry.lp != winner {
                remaining.push_back(entry);
            }
        }
        reopen_fund_queue(&env, invoice_id, &remaining);

        crate::events::FundQueueRecoveredEvent {
invoice_id: invoice_id,
data: FundQueueRecovered {
                invoice_id,
                evicted_lp: Some(winner.clone()),
                remaining_lps: remaining.len(),
                purged: false,
            },
}
.publish(&env);
        Ok(Some(winner))
    }

    /// Issue #1015: report the current TTL (and margin above the pre-upgrade
    /// safety threshold) for `invoice_id`'s fund-queue-related persistent
    /// keys, so off-chain monitors can alert on TTL drift before it causes
    /// an upgrade rejection (Issue #1082) or a `QueueStateArchived` failure
    /// in `resolve_fund_queue` (Issue #1013).
    /// Access: Anyone
    pub fn get_fund_queue_ttl_margins(env: Env, invoice_id: u64) -> FundQueueTtlMargins {
        crate::invoice::get_fund_queue_ttl_margins(&env, invoice_id)
    }

    // ------------------------------------------------------------
    // fund_invoice (USES invoice.token) — now queue-aware
    // ------------------------------------------------------------
    /// Access: LP only
    ///
    /// `require_oracle_verification` — when `true`, the oracle stored in
    /// contract config is queried for the payer's verification status.
    /// If the oracle returns `false` (unverified), the call returns
    /// `ContractError::PayerUnverified`. When `false`, the oracle is not
    /// consulted and the existing behaviour is preserved.
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Pending|PartiallyFunded -> PartiallyFunded|Funded`. Requires the
    /// funding LP's signature [AUTH-2] and `fund_amount > 0` [ACC-4];
    /// `amount_funded` never exceeds `amount` [ACC-1] and always equals the
    /// sum of contributions [ACC-3]; `Funded` iff `amount_funded == amount`
    /// [ACC-5]. A failing transfer or distribution hook reverts everything
    /// [RB-2].
    pub fn fund_invoice(
        env: Env,
        funder: Address,
        invoice_id: u64,
        fund_amount: i128,
        require_oracle_verification: bool,
    ) -> Result<(), ContractError> {
        with_reentrancy_lock(&env, || {
            if is_paused(&env) {
                return Err(ContractError::ContractPaused);
            }

            // [ACC-4]/[ACC-5]: a non-positive tranche would move a Pending
            // invoice to PartiallyFunded with `amount_funded == 0` and record a
            // zero-amount funder (Issue #1159).
            if fund_amount <= 0 {
                return Err(ContractError::InvalidAmount);
            }

            require_lp(&env, &funder)?;

            // Issue #71: load the invoice once instead of `invoice_exists` + `load_invoice`
            // (which read the same persistent key twice on the hottest path).
            let mut invoice =
                try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

            // ── Issue #34: priority queue check ──────────────────────
            // If a queue has been resolved, only the approved LP may fund.
            if let Some(approved) = get_queue_resolution(&env, invoice_id) {
                if approved != funder {
                    return Err(ContractError::NotApprovedFunder);
                }
            }

            // Issue #19: the invoice token must still be on the governance allowlist.
            if !is_approved_token(&env, &invoice.token) {
                return Err(ContractError::Unauthorized);
            }

            // Issue #28: reject funding when the payer's reputation is below the
            // configured minimum threshold (default 0 allows everyone).
            let min_payer_reputation = get_min_payer_reputation(&env);
            if min_payer_reputation > 0 && get_payer_score(&env, &invoice.payer) < min_payer_reputation
            {
                return Err(ContractError::PayerReputationTooLow);
            }

            // Issues #92 + #93 + #532 + circuit-breaker + #1047: optional oracle
            // verification with a data-freshness guard. When
            // require_oracle_verification is true, the oracle registry is
            // consulted for the Identity feed. Two modes:
            //   * Issue #1047 (multi-oracle quorum): if governance has registered
            //     Identity feeders via `add_identity_oracle`, EVERY registered
            //     feeder is queried and the configured quorum
            //     (`set_identity_quorum`) must agree the payer is verified with
            //     fresh data. Disagreement fails closed as `PayerUnverified`.
            //   * Legacy single-oracle mode (empty quorum list): resolved per the
            //     invoice's token (per-token override, then feed-type default,
            //     then the legacy price_oracle config field) — skipping any level
            //     that's circuit-tripped from repeated staleness.
            // If nothing was ever registered, the flag is a no-op (existing
            // fail-open behavior). If everything registered is circuit-tripped,
            // funding is rejected rather than silently proceeding as if no oracle
            // existed.
            if require_oracle_verification {
                // Issue #93: the max age bound is shared by the multi-oracle quorum
                // check and the single-oracle path below.
                let max_age = crate::storage::get_config(&env)
                    .map(|c| c.max_oracle_age_ledgers)
                    .unwrap_or(DEFAULT_MAX_ORACLE_AGE_LEDGERS);

                // Issue #1049: run the *shared* identity gate. The exact same helper
                // backs the public, never-erroring `check_oracle_verification`
                // diagnostic — the only path whose stale / disagreement events can
                // survive into a ledger, because an `Err`-returning invocation rolls
                // every emitted event (and storage write) back. This block therefore
                // keeps returning the same errors as before, but the decision itself
                // — and the order it is reached in (quorum → circuit → monotonicity →
                // duplicate → health record → freshness → verified) — now lives in
                // one place so the two paths can never drift.
                match oracle_registry::evaluate_identity_verification(
                    &env,
                    OracleFeedType::Identity,
                    &invoice.token,
                    &invoice.payer,
                    max_age,
                ) {
                    oracle_registry::IdentityVerificationOutcome::Verified => {
                        // Payer is verified: either the multi-oracle quorum agreed, or
                        // the legacy single-oracle path returned fresh + verified data
                        // (or no oracle was resolvable — the historical fail-open).
                    }
                    // Issue #1047: feeders disagreed (or too few responded fresh +
                    // verified) — fail closed.
                    oracle_registry::IdentityVerificationOutcome::QuorumDisagreement => {
                        return Err(ContractError::PayerUnverified);
                    }
                    // Everything registered for this feed is circuit-tripped from
                    // repeated staleness — reject rather than silently proceeding.
                    oracle_registry::IdentityVerificationOutcome::CircuitOpen => {
                        return Err(ContractError::OracleCircuitOpen);
                    }
                    // Issue #1052: replayed / rolled-back data timestamp.
                    oracle_registry::IdentityVerificationOutcome::TimestampRegression => {
                        return Err(ContractError::OracleTimestampRegression);
                    }
                    // Issue #1053: too many consecutive identical timestamps.
                    oracle_registry::IdentityVerificationOutcome::DuplicateUpdate => {
                        return Err(ContractError::OracleDuplicateUpdate);
                    }
                    // Issue #93 / #1050: stale (or future-dated) oracle data.
                    oracle_registry::IdentityVerificationOutcome::Stale => {
                        return Err(ContractError::OracleDataStale);
                    }
                    // Issue #92: oracle reports the payer is unverified.
                    oracle_registry::IdentityVerificationOutcome::Unverified => {
                        return Err(ContractError::PayerUnverified);
                    }
                }
            }

            // Issues #1430 / #1431: the due date is the funding cutoff for both
            // Pending and PartiallyFunded invoices. Nothing is written here: an
            // Err rolls back every storage write and event, so a past-due
            // invoice only reaches `Expired` through `expire_invoice` (which
            // also refunds any partial funders).
            if matches!(
                invoice.status,
                InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded
            ) && env.ledger().timestamp() > u64::from(invoice.due_date)
            {
                return Err(ContractError::InvoiceExpired);
            }

            match invoice.status {
                InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
                InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
                InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
                InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
                InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
                InvoiceStatus::Funded => return Err(ContractError::AlreadyFunded),
                InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded => {} // all good
                InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
            }

            let prospective_funded = invoice
                .amount_funded
                .checked_add(fund_amount)
                .ok_or(ContractError::ArithmeticOverflow)?;
            if prospective_funded > invoice.amount {
                return Err(ContractError::OverfundingRejected);
            }

            // Issue #655: staged mainnet rollout — reject funding that would
            // push this token's cumulative funded volume past the
            // governance-configured cap (0 = uncapped). Checked against the
            // same `TokenVolume` counter `add_volume` maintains below, so
            // raising the cap via governance takes effect immediately without
            // any separate migration.
            let token_volume_cap = get_token_volume_cap(&env, &invoice.token);
            if token_volume_cap > 0 {
                let prospective_volume = get_token_volume(&env, &invoice.token)
                    .checked_add(fund_amount)
                    .ok_or(ContractError::ArithmeticOverflow)?;
                if prospective_volume > token_volume_cap {
                    return Err(ContractError::GlobalVolumeCapExceeded);
                }
            }

            // --- Execute transfer ---
            let token = token_client(&env, &invoice.token);
            let contract_address = env.current_contract_address();

            // Issue #1443: amounts are in the token's native precision; the
            // transfer and the accounting below both use `fund_amount`.
            // Issue #1432: both amounts this call can move are computed (and
            // overflow-checked) before any transfer or state write.
            let cost = tranche_cost(fund_amount, invoice.discount_rate)?;
            let freelancer_payout = if prospective_funded == invoice.amount {
                invoice
                    .amount
                    .checked_sub(bps_of(invoice.amount, invoice.discount_rate)?)
                    .ok_or(ContractError::ArithmeticOverflow)?
            } else {
                0
            };

            // Issue #1072: a frozen funder gets a typed error rather than an
            // opaque transfer trap. If this funding completes the invoice, the
            // freelancer must also be able to receive, so the LP never pays into
            // an invoice whose payout cannot be delivered.
            token_safety::require_authorized(&env, &invoice.token, &funder)?;
            if prospective_funded == invoice.amount {
                token_safety::require_authorized(&env, &invoice.token, &invoice.freelancer)?;
            }

            token.transfer(&funder, &contract_address, &cost);

            // --- Update contributor list ---
            let mut funders = get_invoice_funders(&env, invoice_id);
            let mut found = false;
            for i in 0..funders.len() {
                let (addr, amt) = funders
                    .get(i)
                    .ok_or(ContractError::FunderIndexOutOfBounds)?;
                if addr == funder {
                    funders.set(i, (addr, amt.saturating_add(fund_amount)));
                    found = true;
                    break;
                }
            }
            if !found {
                funders.push_back((funder.clone(), fund_amount));
            }
            save_invoice_funders(&env, invoice_id, &funders);

            // --- Update invoice state ---
            invoice.amount_funded = prospective_funded;

            // Issue #1363: this tranche's capital is now outstanding exposure
            // for `invoice.token`, whether or not it completes the funding.
            invoice::adjust_outstanding_principal(&env, &invoice.token, fund_amount)?;

            if invoice.amount_funded == invoice.amount {
                // Fully funded — pay out to freelancer (amount computed above).
                token_safety::transfer_out_strict(
                    &env,
                    &invoice.token,
                    &invoice.freelancer,
                    freelancer_payout,
                )?;

                invoice.status = InvoiceStatus::Funded;
                invoice.funded_at = Some(env.ledger().timestamp().try_into().unwrap());
                invoice.funder = Some(funder.clone());

                // Boost LP score on successful funding
                let current_lp_score = get_lp_score(&env, &funder);
                set_lp_score(&env, &funder, current_lp_score.saturating_add(1));
            } else {
                invoice.status = InvoiceStatus::PartiallyFunded;
            }

            save_invoice(&env, &invoice);
            crate::nft::sync_nft_state(&env, invoice_id)?;

            // Update LP index
            add_invoice_to_lp(&env, &funder, invoice_id);

            // Increment total funded counter if fully funded
            if invoice.status == InvoiceStatus::Funded {
                increment_total_funded(&env);
            }

            add_volume(&env, &invoice.token, fund_amount);

            notify_distribution_funding(&env, &funder, fund_amount);

            let now = env.ledger().timestamp();

            let seconds_to_due = if u64::from(invoice.due_date) > now {
                u64::from(invoice.due_date) - now
            } else {
                0
            };

            // Issue #1441: simple APR on the LP's cost over the exact seconds
            // remaining (u32::MAX when funded on/after the due date).
            let effective_yield_bps =
                rate_logic::annualized_yield_bps(invoice.discount_rate, seconds_to_due);

            InvoiceFundedEvent {
                invoice_id: invoice.id,
                lp: funder.clone(),
                data: InvoiceFunded {
                    invoice_id: invoice.id,
                    funder: funder.clone(),
                    freelancer: invoice.freelancer.clone(),
                    payer: invoice.payer.clone(),
                    token: invoice.token.clone(),
                    fund_amount,
                    amount_funded: invoice.amount_funded,
                    invoice_amount: invoice.amount,
                    due_date: u64::from(invoice.due_date),
                    discount_rate: invoice.discount_rate,
                    funded_at: invoice.funded_at.map(|ts| ts.into()),
                    status: invoice.status.clone(),

                    // NEW
                    lp: funder.clone(),
                    effective_yield_bps,
                    timestamp: now,
                },
            }
            .publish(&env);

            Ok(())
        })
    }

    // ------------------------------------------------------------
    // get_funding_allocation (read-only view)
    // ------------------------------------------------------------
    /// Issue #1362: combines the invoice's own funding totals with its
    /// recorded funder contributions (`InvoiceFunders`) so a caller doesn't
    /// have to separately query funders and reconcile them against
    /// `amount_funded`/`amount` by hand. Never mutates funding or invoice
    /// state.
    ///
    /// # Errors
    /// * `InvoiceNotFound` — no such invoice.
    ///
    /// Access: Anyone
    pub fn get_funding_allocation(
        env: Env,
        invoice_id: u64,
    ) -> Result<invoice::FundingAllocationSummary, ContractError> {
        let invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;
        let funders = get_invoice_funders(&env, invoice_id);

        // Issue #1362: the contract's canonical lead-LP tie rule — see
        // `nft.rs`'s `sync_nft_state`, which this mirrors exactly (strictly
        // greatest contribution wins; `>` not `>=`, so a later equal amount
        // never displaces an earlier funder).
        let lead_lp = if funders.is_empty() {
            None
        } else {
            let mut lead = funders.get(0).unwrap().0;
            let mut max_amt = funders.get(0).unwrap().1;
            for i in 1..funders.len() {
                let (addr, amt) = funders.get(i).unwrap();
                if amt > max_amt {
                    max_amt = amt;
                    lead = addr;
                }
            }
            Some(lead)
        };

        let truncated = funders.len() > invoice::MAX_FUNDING_ALLOCATION_ENTRIES;
        let visible_count = funders.len().min(invoice::MAX_FUNDING_ALLOCATION_ENTRIES);
        let mut contributions = Vec::new(&env);
        for i in 0..visible_count {
            contributions.push_back(funders.get(i).unwrap());
        }

        Ok(invoice::FundingAllocationSummary {
            invoice_id,
            total_funded: invoice.amount_funded,
            remaining_to_fund: invoice.amount.saturating_sub(invoice.amount_funded),
            contributions,
            lead_lp,
            truncated,
        })
    }

    // ------------------------------------------------------------
    // transfer_invoice
    // ------------------------------------------------------------
    /// Access: Submitter only
    pub fn transfer_invoice(
        env: Env,
        invoice_id: u64,
        new_freelancer: Address,
    ) -> Result<(), ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        require_submitter_by_id(&env, &invoice.freelancer, invoice_id)?;

        match invoice.status {
            InvoiceStatus::Pending => {}
            InvoiceStatus::PartiallyFunded | InvoiceStatus::Funded => {
                return Err(ContractError::AlreadyFunded)
            }
            InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
            InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
            InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
            InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
            InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
            InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
        }

        // Issue #1437: a transfer must not produce an invoice `submit_invoice`
        // would have rejected (freelancer == payer), and a transfer to the
        // current freelancer is a no-op that would still emit
        // `InvoiceTransferred` and churn the submitter index.
        if new_freelancer == invoice.freelancer {
            return Err(ContractError::TransferToCurrentFreelancer);
        }
        validate_parties(&new_freelancer, &invoice.payer)?;

        let old_freelancer = invoice.freelancer.clone();
        invoice.freelancer = new_freelancer.clone();

        save_invoice(&env, &invoice);

        // Update submitter index
        remove_invoice_from_submitter(&env, &old_freelancer, invoice_id);
        add_invoice_to_submitter(&env, &new_freelancer, invoice_id);

        InvoiceTransferredEvent {
            invoice_id: invoice_id,
            data: InvoiceTransferred {
                invoice_id,
                old_freelancer,
                new_freelancer,
                status: invoice.status.clone(),
            },
        }
        .publish(&env);

        Ok(())
    }

    // ------------------------------------------------------------
    // transfer_lp_position
    /// Access: Current LP only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Funded -> Funded`; signed by the current funder [AUTH-7]; amounts
    /// unchanged [ACC-3]. Only the completing LP's position moves [NE-8].
    pub fn transfer_lp_position(
        env: Env,
        invoice_id: u64,
        new_lp: Address,
    ) -> Result<(), ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;
        match invoice.status {
            InvoiceStatus::Funded => {}
            InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded => {
                return Err(ContractError::NotFunded)
            }
            InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
            InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
            InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
            InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
            InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
            InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
        }

        let current_lp = invoice.funder.clone().ok_or(ContractError::Unauthorized)?;

        current_lp.require_auth();

        if current_lp == new_lp {
            return Err(ContractError::Unauthorized);
        }

        let mut funders = get_invoice_funders(&env, invoice_id);
        for i in 0..funders.len() {
            let (addr, amt) = funders.get(i).unwrap();
            if addr == current_lp {
                funders.set(i, (new_lp.clone(), amt));
            }
        }
        save_invoice_funders(&env, invoice_id, &funders);

        invoice.funder = Some(new_lp.clone());
        save_invoice(&env, &invoice);
        crate::nft::sync_nft_state(&env, invoice_id)?;

        remove_invoice_from_lp(&env, &current_lp, invoice_id);
        add_invoice_to_lp(&env, &new_lp, invoice_id);

        LPPositionTransferredEvent {
            invoice_id: invoice_id,
            data: LPPositionTransferred {
                invoice_id,
                old_lp: current_lp,
                new_lp,
                status: invoice.status.clone(),
            },
        }
        .publish(&env);

        Ok(())
    }

    // ------------------------------------------------------------
    // cancel_invoice
    // ------------------------------------------------------------
    /// Access: Submitter only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Pending|PartiallyFunded -> Cancelled` (terminal) [ST-5]; freelancer
    /// only [AUTH-1]; partial funders are refunded exactly what they paid.
    /// Cumulative fields are kept as history [NE-1].
    pub fn cancel_invoice(env: Env, invoice_id: u64) -> Result<(), ContractError> {
        with_reentrancy_lock(&env, || {
            if is_paused(&env) {
                return Err(ContractError::ContractPaused);
            }

            if !invoice_exists(&env, invoice_id) {
                return Err(ContractError::InvoiceNotFound);
            }

            let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

            require_submitter_by_id(&env, &invoice.freelancer, invoice_id)?;

            match invoice.status {
                InvoiceStatus::Pending => {}
                InvoiceStatus::PartiallyFunded => {
                    // Issue #1431: same refund path as a past-due expiry.
                    close_partially_funded(&env, &mut invoice, InvoiceStatus::Cancelled)?;
                }
                InvoiceStatus::Funded => return Err(ContractError::AlreadyFunded),
                InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
                InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
                InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
                InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
                InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
                InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
            }

            invoice.status = InvoiceStatus::Cancelled;

            save_invoice(&env, &invoice);

            InvoiceCancelledEvent {
                invoice_id: invoice_id,
                data: InvoiceCancelled {
                    invoice_id,
                    freelancer: invoice.freelancer.clone(),
                    status: invoice.status.clone(),
                },
            }
            .publish(&env);

            Ok(())
        })
    }

    // ------------------------------------------------------------
    // expire_invoice
    // ------------------------------------------------------------
    /// Access: Anyone
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Pending|PartiallyFunded -> Expired` (terminal) once `now > due_date`;
    /// permissionless but state-gated, and never applies to a fully funded
    /// invoice [ST-4]. This is the only way to reach `Expired` (Issue #1430).
    ///
    /// Issue #1431: a past-due `PartiallyFunded` invoice can no longer be
    /// funded, so expiring it refunds every partial funder exactly what it
    /// paid (the same path as `cancel_invoice`), releases the outstanding
    /// principal, burns the position NFT, clears the fund queue and emits
    /// `PartialFundingExpired` before the usual `InvoiceExpired`.
    pub fn expire_invoice(env: Env, invoice_id: u64) -> Result<(), ContractError> {
        with_reentrancy_lock(&env, || {
            if is_paused(&env) {
                return Err(ContractError::ContractPaused);
            }

            let mut invoice =
                try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

            // Status before time, so an invoice that can never expire reports
            // why (e.g. `AlreadyPaid`) rather than `NotYetDefaulted`.
            match invoice.status {
                InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded => {}
                InvoiceStatus::Funded => return Err(ContractError::AlreadyFunded),
                InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
                InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
                InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
                InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
                InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
                InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
            }

            if env.ledger().timestamp() <= u64::from(invoice.due_date) {
                return Err(ContractError::NotYetDefaulted);
            }

            if invoice.status == InvoiceStatus::PartiallyFunded {
                let (refunded_total, funder_count) =
                    close_partially_funded(&env, &mut invoice, InvoiceStatus::Expired)?;
                crate::nft::sync_nft_state(&env, invoice_id)?;
                // Same purge (and event) `recover_fund_queue` performs for a
                // terminal invoice, done inline so no queue state lingers.
                let resolution = get_queue_resolution(&env, invoice_id);
                if clear_fund_queue_state(&env, invoice_id).1 {
                    crate::events::FundQueueRecoveredEvent {
                        invoice_id,
                        data: FundQueueRecovered {
                            invoice_id,
                            evicted_lp: resolution,
                            remaining_lps: 0,
                            purged: true,
                        },
                    }
                    .publish(&env);
                }
                PartialFundingExpiredEvent {
                    invoice_id: invoice.id,
                    data: PartialFundingExpired {
                        invoice_id: invoice.id,
                        freelancer: invoice.freelancer.clone(),
                        token: invoice.token.clone(),
                        amount_funded: invoice.amount_funded,
                        refunded_total,
                        funder_count,
                    },
                }
                .publish(&env);
            } else {
                invoice.status = InvoiceStatus::Expired;
                save_invoice(&env, &invoice);
            }

            InvoiceExpiredEvent {
                invoice_id: invoice.id,
                data: InvoiceExpired {
                    invoice_id: invoice.id,
                    freelancer: invoice.freelancer.clone(),
                    status: invoice.status.clone(),
                },
            }
            .publish(&env);
            Ok(())
        })
    }

    // ------------------------------------------------------------
    // mark_paid (USES invoice.token)
    // ------------------------------------------------------------
    /// Access: Payer only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Funded -> Funded|Paid`; payer only [AUTH-3]; `amount_paid` never
    /// exceeds `amount` [ACC-2]; settlement (status `Paid`, LP payouts
    /// bounded by `amount - fee`, distribution accrual) happens exactly once
    /// [SET-1][SET-3] and is reverted atomically on any failure [RB-2].
    pub fn mark_paid(env: Env, invoice_id: u64, amount: i128) -> Result<(), ContractError> {
        with_reentrancy_lock(&env, || {
            if is_paused(&env) {
                return Err(ContractError::ContractPaused);
            }

            if amount <= 0 {
                return Err(ContractError::InvalidAmount);
            }

            // Issue #71: single load instead of `invoice_exists` + `load_invoice`.
            let mut invoice =
                try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

            require_payer_by_id(&env, invoice_id)?;

            match invoice.status {
                InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded => {
                    return Err(ContractError::NotFunded)
                }
                InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
                InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
                InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
                InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
                InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
                InvoiceStatus::Funded => {}
                InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
            }

            let remaining = invoice.amount.saturating_sub(invoice.amount_paid);
            if amount > remaining {
                return Err(ContractError::OverpaymentRejected);
            }

            let funders = get_invoice_funders(&env, invoice_id);
            if funders.is_empty() {
                return Err(ContractError::NotFunded);
            }

            // Issue #841: hoist the primary-funder lookup above all state writes
            // and external transfers so the typed error path fires before any side
            // effect, not after. The invariant (funders is non-empty, checked
            // above) makes the .ok_or branch unreachable under normal execution.
            let (primary_lp, primary_lp_funded) = funders
                .get(0)
                .ok_or(ContractError::FunderIndexOutOfBounds)?;

            // Issue #1432: on full settlement every fee and payout is computed
            // here, before the first state write or transfer, so an overflow
            // is `ArithmeticOverflow` with no side effect rather than a silent
            // zero fee / zero funder share.
            let settlement = if amount == remaining {
                Some(compute_settlement(&env, &invoice, &funders)?)
            } else {
                None
            };

            let token = token_client(&env, &invoice.token);
            let contract_address = env.current_contract_address();

            // CEI: state update before external call
            invoice.amount_paid = invoice
                .amount_paid
                .checked_add(amount)
                .ok_or(ContractError::ArithmeticOverflow)?;

            // Issue #1363: this payment (partial or completing) repays exactly
            // `amount` of the funded capital that was outstanding for this
            // token.
            invoice::adjust_outstanding_principal(&env, &invoice.token, -amount)?;

            // Issue #1072: typed error for a frozen payer.
            token_safety::require_authorized(&env, &invoice.token, &invoice.payer)?;

            // Payer sends partial/full amount to the contract
            // Issue #1443: the same `amount` recorded in `amount_paid` above.
            token.transfer(&invoice.payer, &contract_address, &amount);

            // If not fully paid, save and emit partial event
            let Some(settlement) = settlement else {
                save_invoice(&env, &invoice);
                crate::nft::sync_nft_state(&env, invoice_id)?;
                InvoicePartiallyPaidEvent {
                    invoice_id: invoice.id,
                    payer: invoice.payer.clone(),
                    data: InvoicePartiallyPaid {
                        invoice_id: invoice.id,
                        payer: invoice.payer.clone(),
                        amount_paid_now: amount,
                        total_amount_paid: invoice.amount_paid,
                        remaining_amount: invoice.amount.saturating_sub(invoice.amount_paid),
                    },
                }
                .publish(&env);
                return Ok(());
            };

            // --- FULL PAYMENT LOGIC ---
            // Protocol fee (tiered fee rate if configured) and every funder's
            // share were computed by `compute_settlement` above.
            let protocol_fee = settlement.protocol_fee;

            if protocol_fee > 0 {
                // Issue #1390: the dedicated FeeRecipient if one is configured,
                // otherwise Admin (Issue #1167) — resolved through the checked
                // helper so a missing destination returns `Unauthorized` instead
                // of trapping mid-settlement.
                let fee_destination: Address =
                    get_fee_recipient(&env).or_else(|| get_admin(&env)).ok_or(ContractError::Unauthorized)?;
                // Issue #1072: a frozen or otherwise unreceiving fee recipient
                // (e.g. a governance contract with no token-withdrawal path)
                // must not block settlement — it is escrowed and claimable later.
                token_safety::pay_or_escrow(
                    &env,
                    &invoice.token,
                    &fee_destination,
                    protocol_fee,
                    invoice_id,
                    token_safety::PayoutReason::SettlementFeePayout,
                )?;
            }

            // primary_lp / primary_lp_funded were hoisted above the state
            // writes at the top of this function (Issue #841). The clone here
            // preserves the previous ownership shape.
            let primary_lp = primary_lp.clone();

            // LP payout after settlement distribution. A genuine multiplication
            // overflow surfaces as an error from `compute_settlement`, never a
            // corrupting zero payout (Issues #619 / #1432).
            let primary_lp_payout = settlement.primary_lp_payout;

            // LP earnings. Protocol-fee deduction plus integer-division
            // truncation can make primary_lp_payout fall slightly below
            // primary_lp_funded when distribute_amount is close to
            // invoice.amount — use checked_sub (never a bare `-`) so this can
            // never panic in debug builds or silently wrap to an enormous value
            // in release builds. The LP simply earns zero on that edge, never a
            // negative or wrapped amount (Issue #619).
            let lp_earned = primary_lp_payout
                .checked_sub(primary_lp_funded)
                .unwrap_or(0);

            // CEI: update state before external token transfers
            // CEI: update state before external token transfers
            invoice.status = InvoiceStatus::Paid;

            save_invoice(&env, &invoice);
            // Issue #1360: lifecycle timestamp — `Paid` is terminal, so this
            // runs at most once per invoice.
            invoice::record_invoice_paid(&env, invoice_id, env.ledger().timestamp());
            crate::nft::sync_nft_state(&env, invoice_id)?;

            // Distribute proportionally to funders, using the shares computed
            // (and overflow-checked) by `compute_settlement` before any write.
            for (funder_addr, funder_share) in settlement.shares.iter() {
                // Issue #1072: one frozen funder must not block the payer or the
                // other funders; their share is escrowed instead.
                token_safety::pay_or_escrow(
                    &env,
                    &invoice.token,
                    &funder_addr,
                    funder_share,
                    invoice_id,
                    token_safety::PayoutReason::SettlementPayout,
                )?;
            }

            // Increment total paid counter
            increment_total_paid(&env);

            let paid_at = env.ledger().timestamp();
            let due_date = u64::from(invoice.due_date);
            let paid_on_time = paid_at <= due_date;
            notify_distribution_settlement(&env, &invoice.freelancer, &invoice.payer, paid_on_time);

            // --- Update payer reputation (Issue #1445) ---
            // On time +1, late within the grace period +0, later -penalty
            // (floored at 0). get_payer_score applies any pending lazy decay
            // first, and set_payer_score resets the decay clock, as every
            // settlement is activity (ADR-004).
            let score_delta = invoice::settlement_score_delta(
                paid_at,
                due_date,
                &invoice::get_late_settlement_params(&env),
            );
            let current_score = get_payer_score(&env, &invoice.payer);
            let new_score = if score_delta >= 0 {
                current_score.saturating_add(score_delta.unsigned_abs())
            } else {
                current_score.saturating_sub(score_delta.unsigned_abs())
            };
            set_payer_score(&env, &invoice.payer, new_score);
            let invoices_paid_late = if paid_on_time {
                invoice::get_invoices_paid_late(&env, &invoice.payer)
            } else {
                invoice::increment_invoices_paid_late(&env, &invoice.payer)
            };
            env.events().publish(
                (
                    Symbol::new(&env, "payer_settlement_scored"),
                    invoice.id,
                    invoice.payer.clone(),
                ),
                PayerSettlementScored {
                    invoice_id: invoice.id,
                    payer: invoice.payer.clone(),
                    paid_on_time,
                    seconds_late: paid_at.saturating_sub(due_date),
                    score_delta,
                    old_score: current_score,
                    new_score: get_payer_score(&env, &invoice.payer),
                    invoices_paid_late,
                },
            );

            // Increment detailed reputation invoices_paid count for both payer and freelancer
            increment_invoices_paid(&env, &invoice.payer);
            increment_invoices_paid(&env, &invoice.freelancer);

            InvoicePaidEvent {
                invoice_id: invoice.id,
                payer: invoice.payer.clone(),
                lp: primary_lp.clone(),
                data: InvoicePaid {
                    invoice_id: invoice.id,
                    payer: invoice.payer.clone(),
                    lp: primary_lp,
                    freelancer: invoice.freelancer.clone(),
                    token: invoice.token.clone(),
                    amount_paid: invoice.amount,
                    lp_earned,
                    lp_payout: primary_lp_payout,
                    settlement_timestamp: env.ledger().timestamp(),
                    paid_on_time,
                    status: invoice.status.clone(),
                },
            }
            .publish(&env);

            Ok(())
        })
    }

    // ----------------------------------------------------------------
    // quote_settlement (read-only view)
    // ----------------------------------------------------------------
    /// Issue #1358: previews what `mark_paid(invoice_id, amount)` would do,
    /// using the exact same validation order, tiered-fee-rate lookup
    /// (`effective_fee_rate`), and rounding as the real settlement path —
    /// no arithmetic is duplicated. Purely a read: no storage write, no
    /// token transfer, no reentrancy lock needed.
    ///
    /// # Errors
    /// * `InvalidAmount` — `amount` is not positive.
    /// * `InvoiceNotFound` — no such invoice.
    /// * `NotFunded` / `AlreadyPaid` / `InvoiceDefaulted` / `InvoiceAppealed`
    ///   / `InvoiceDisputed` / `InvoiceExpired` / `AlreadyCancelled` — the
    ///   invoice's current status does not accept a payment, mirroring
    ///   `mark_paid`'s own status match exactly.
    /// * `OverpaymentRejected` — `amount` exceeds what is still owed.
    /// * `ArithmeticOverflow` — the fee or a funder share would overflow, so
    ///   `mark_paid` would fail the same way (Issue #1432).
    ///
    /// Access: Anyone
    pub fn quote_settlement(
        env: Env,
        invoice_id: u64,
        amount: i128,
    ) -> Result<invoice::SettlementQuote, ContractError> {
        if amount <= 0 {
            return Err(ContractError::InvalidAmount);
        }

        let invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        match invoice.status {
            InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded => {
                return Err(ContractError::NotFunded)
            }
            InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
            InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
            InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
            InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
            InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
            InvoiceStatus::Funded => {}
            InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
        }

        let remaining = invoice.amount.saturating_sub(invoice.amount_paid);
        if amount > remaining {
            return Err(ContractError::OverpaymentRejected);
        }

        let completes_invoice = amount == remaining;
        let (protocol_fee, net_payout) = if completes_invoice {
            // Issue #1432: the same computation `mark_paid` runs, so an
            // overflow is the same `ArithmeticOverflow` here.
            let funders = get_invoice_funders(&env, invoice_id);
            let fee = compute_settlement(&env, &invoice, &funders)?.protocol_fee;
            (fee, invoice.amount.saturating_sub(fee))
        } else {
            (0, 0)
        };

        Ok(invoice::SettlementQuote {
            invoice_id,
            gross_payment: amount,
            completes_invoice,
            protocol_fee,
            net_payout,
            remaining_after_payment: remaining.saturating_sub(amount),
        })
    }

    // ----------------------------------------------------------------
    // claim_yield
    // ----------------------------------------------------------------
    /// Access: LP only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// Read-only: non-zero only for a fully funded and fully paid invoice
    /// [SET-4]; signed by the current funder [AUTH-7]; moves no funds [NE-6].
    pub fn claim_yield(env: Env, invoice_id: u64) -> Result<i128, ContractError> {
        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        let invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        // Only the funder can query their own yield
        if let Some(ref funder) = invoice.funder {
            require_lp_by_id(&env, funder, invoice_id)?;
        } else {
            return Err(ContractError::NothingToClaim);
        }

        match invoice.status {
            InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded | InvoiceStatus::Funded => {
                Ok(0)
            }
            InvoiceStatus::Defaulted => Err(ContractError::InvoiceDefaulted),
            InvoiceStatus::Appealed => Err(ContractError::InvoiceAppealed),
            InvoiceStatus::Disputed => Err(ContractError::InvoiceDisputed),
            InvoiceStatus::Expired => Err(ContractError::InvoiceExpired),
            InvoiceStatus::Cancelled => Err(ContractError::AlreadyCancelled),
            InvoiceStatus::Paid => bps_of(invoice.amount, invoice.discount_rate),
        }
    }

    // ----------------------------------------------------------------
    // get_funder_yield_breakdown (read-only view)
    // ----------------------------------------------------------------
    /// Issue #1359: per-funder breakdown of `claim_yield`'s result for a
    /// multi-funder invoice, so an LP can reconcile an expected payout
    /// against their own contribution rather than only seeing one
    /// combined amount.
    ///
    /// `gross_yield` is this funder's proportional share
    /// (`fund_amt / invoice.amount`) of `claim_yield`'s own total — the
    /// *same* formula, reached the same way, so the two can never
    /// silently disagree for the same invoice/distribution state. Uses
    /// the invoice's current status exactly as `claim_yield` does: 0
    /// before `Paid`, and the proportional share of the full discount
    /// yield once `Paid` — and errors identically for every other
    /// terminal/non-terminal status `claim_yield` itself errors on.
    ///
    /// This is a pure view: no storage write, and it does not change who
    /// may call `claim_yield` or restrict it in any way.
    ///
    /// # Errors
    ///
    /// * `InvoiceNotFound` if the invoice does not exist.
    /// * `NotAFunder` if `funder` never appears in the invoice's recorded
    ///   funder list.
    /// * Any status-specific error `claim_yield` itself returns for this
    ///   invoice's current status (`InvoiceDefaulted`, `InvoiceAppealed`,
    ///   `InvoiceDisputed`, `InvoiceExpired`, `AlreadyCancelled`).
    ///
    /// Access: Anyone
    pub fn get_funder_yield_breakdown(
        env: Env,
        invoice_id: u64,
        funder: Address,
    ) -> Result<FunderYieldBreakdown, ContractError> {
        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }
        let invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        let funders = get_invoice_funders(&env, invoice_id);
        let mut principal_share: i128 = 0;
        let mut found = false;
        for i in 0..funders.len() {
            let (addr, amt) = funders.get(i).ok_or(ContractError::FunderIndexOutOfBounds)?;
            if addr == funder {
                principal_share = amt;
                found = true;
                break;
            }
        }
        if !found {
            return Err(ContractError::NotAFunder);
        }

        // Mirrors claim_yield's own status handling and total-yield
        // formula exactly — zero-position/zero-accrual and every
        // boundary status are therefore automatically consistent with it.
        let total_yield: i128 = match invoice.status {
            InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded | InvoiceStatus::Funded => 0,
            InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
            InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
            InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
            InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
            InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
            InvoiceStatus::Paid => bps_of(invoice.amount, invoice.discount_rate)?,
        };

        let (gross_yield, rounding_remainder) = if invoice.amount > 0 {
            let numerator = total_yield
                .checked_mul(principal_share)
                .ok_or(ContractError::ArithmeticOverflow)?;
            (numerator / invoice.amount, numerator % invoice.amount)
        } else {
            (0, 0)
        };

        Ok(FunderYieldBreakdown {
            funder,
            principal_share,
            gross_yield,
            fee: 0,
            rounding_remainder,
            claimable_amount: gross_yield,
        })
    }

    // ----------------------------------------------------------------
    // claim_default
    // ----------------------------------------------------------------
    /// Access: LP only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Funded -> Defaulted` at/after `due_date`; caller must be a recorded
    /// funder [AUTH-6]. Refunds and the insurance claim happen at most once
    /// [SET-2]; a failing refund reverts the default and leaves the pool
    /// untouched, a failing insurance claim is tolerated [RB-3]. Refunds are
    /// paid from ILN's pooled balance [NE-2]; partial payments are not
    /// returned [NE-3].
    pub fn claim_default(env: Env, funder: Address, invoice_id: u64) -> Result<(), ContractError> {
        with_reentrancy_lock(&env, || {
            if is_paused(&env) {
                return Err(ContractError::ContractPaused);
            }

            require_lp(&env, &funder)?;

            if !invoice_exists(&env, invoice_id) {
                return Err(ContractError::InvoiceNotFound);
            }

            let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

            let funders = get_invoice_funders(&env, invoice_id);
            let mut is_funder = false;
            for i in 0..funders.len() {
                if funders.get(i).unwrap().0 == funder {
                    is_funder = true;
                    break;
                }
            }

            if !is_funder {
                return Err(ContractError::Unauthorized);
            }

            let now = env.ledger().timestamp();
            if now < u64::from(invoice.due_date) {
                return Err(ContractError::NotYetDefaulted);
            }

            match invoice.status {
                InvoiceStatus::Funded => {}
                InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded => {
                    return Err(ContractError::NotFunded)
                }
                InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
                InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
                InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
                InvoiceStatus::Disputed => return Err(ContractError::InvoiceDisputed),
                InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
                InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
            }


            // CEI: update state before external token transfers
            invoice.status = InvoiceStatus::Defaulted;
            save_invoice(&env, &invoice);
            // Issue #1360: lifecycle timestamp — first default only; an upheld
            // appeal re-entering `Defaulted` later must not overwrite this.
            invoice::record_invoice_defaulted_if_absent(&env, invoice_id, env.ledger().timestamp());
            crate::nft::sync_nft_state(&env, invoice_id)?;

            let mut total_refunded: i128 = 0;

            for i in 0..funders.len() {
                let (funder_addr, fund_amt) = funders.get(i).unwrap();
                let fund_discount = fund_amt
                    .checked_mul(discount_rate_as_i128(invoice.discount_rate))
                    .unwrap_or(0)
                    / 10_000;
                let refund = fund_amt.saturating_sub(fund_discount);
                token_safety::pay_or_escrow(
                    &env,
                    &invoice.token,
                    &funder_addr,
                    refund,
                    invoice_id,
                    token_safety::PayoutReason::DefaultRefund,
                )?;
                total_refunded = total_refunded.saturating_add(refund);
            }

            // Issue #529: on top of the principal refund above, an LP enrolled in
            // the insurance pool gets an additional payout for this default. The
            // pool itself credits the LP directly (it transfers tokens from its
            // own balance), so this contract only needs to trigger the claim and
            // report the outcome - it never holds or forwards the payout.
            //
            // Handled via try_* so a paused/empty/unreachable pool degrades
            // gracefully: claim_default still completes (refund + status update
            // already happened above, in the same atomic invocation) rather than
            // reverting the whole default over an optional insurance top-up.
            if let Some(pool_addr) = crate::storage::get_insurance_pool(&env) {
                let pool_client = InsurancePoolInterfaceClient::new(&env, &pool_addr);
                let enrolled = matches!(pool_client.try_is_enrolled(&funder), Ok(Ok(true)));
                if enrolled {
                    let (compensated, payout) = match pool_client.try_claim(&invoice_id, &funder) {
                        Ok(Ok(payout)) => (true, payout),
                        _ => (false, 0),
                    };
                    InsuranceClaimAttemptedEvent {
                        invoice_id: invoice.id,
                        lp: funder.clone(),
                        data: InsuranceClaimAttempted {
                            invoice_id: invoice.id,
                            lp: funder.clone(),
                            compensated,
                            payout,
                        },
                    }
                    .publish(&env);
                }
            }

            // --- Update payer reputation ---
            // Snapshot the score BEFORE applying the penalty so appeal_default()
            // can restore it exactly if the appeal is upheld.
            let current_score = get_payer_score(&env, &invoice.payer);
            save_pre_default_payer_score(&env, invoice_id, current_score);

            if current_score > 5 {
                set_payer_score(&env, &invoice.payer, current_score - 5);
            } else {
                set_payer_score(&env, &invoice.payer, 0);
            }

            // Increment detailed reputation invoices_defaulted count for the payer
            increment_invoices_defaulted(&env, &invoice.payer);

            InvoiceDefaultedEvent {
                invoice_id: invoice.id,
                funder: funder.clone(),
                data: InvoiceDefaulted {
                    invoice_id: invoice.id,
                    funder,
                    freelancer: invoice.freelancer.clone(),
                    payer: invoice.payer.clone(),
                    token: invoice.token.clone(),
                    amount: invoice.amount,
                    due_date: u64::from(invoice.due_date),
                    defaulted_at: now,
                    discount_amount: total_refunded,
                    status: invoice.status.clone(),
                },
            }
            .publish(&env);

            Ok(())
        })
    }

    // ================================================================
    // Issue #36: appeal_default — payer contests an unfair default
    //
    // Flow:
    //   1. Payer calls `appeal_default(invoice_id, evidence_hash)`.
    //   2. Invoice transitions to `Appealed` status.
    //   3. Admin/governance calls `resolve_appeal(invoice_id, upheld)`.
    //      - upheld=true  → default reversed, this default's penalty reversed.
    //      - upheld=false → invoice remains Defaulted.
    // ================================================================

    /// File an appeal against an unfair default marking.
    ///
    /// * `invoice_id`    – the defaulted invoice
    /// * `evidence_hash` – SHA-256 hash of off-chain evidence provided by the payer
    /// Access: Payer only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Defaulted -> Appealed`, at most once per invoice; payer only
    /// [AUTH-4]; no funds move.
    pub fn appeal_default(
        env: Env,
        invoice_id: u64,
        evidence_hash: BytesN<32>,
    ) -> Result<(), ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        // Only the payer may appeal.
        require_payer_by_id(&env, invoice_id)?;

        // Check AlreadyAppealed BEFORE status check: after the first appeal the
        // status is `Appealed` (not `Defaulted`), so the status guard would fire
        // with the wrong error code if checked first.
        if get_appeal(&env, invoice_id).is_some() {
            return Err(ContractError::AlreadyAppealed);
        }

        // Invoice must be in Defaulted state.
        if invoice.status != InvoiceStatus::Defaulted {
            return Err(ContractError::NotDefaulted);
        }

        let now = env.ledger().timestamp();

        // Issue #1433: the appeal window runs from when the default was
        // *recorded* — `[defaulted_at, defaulted_at + APPEAL_WINDOW_SECONDS]`
        // — not from `due_date`. `claim_default` may fire at any time after
        // the due date, so anchoring to `due_date` let an LP that waited 31+
        // days deny the payer any appeal time at all.
        //
        // Legacy invoices defaulted before the lifecycle-timestamp store
        // existed have no recorded `defaulted_at`; they keep the previous
        // rule (measured from `due_date`) so their behavior is unchanged.
        //
        // Boundary: `>` matches the pre-existing convention — an appeal filed
        // exactly at `defaulted_at + APPEAL_WINDOW_SECONDS` is accepted, one
        // second later is rejected.
        let appeal_anchor = get_invoice_defaulted_at(&env, invoice_id)
            .unwrap_or_else(|| u64::from(invoice.due_date));
        if now > appeal_anchor.saturating_add(APPEAL_WINDOW_SECONDS) {
            return Err(ContractError::AppealWindowClosed);
        }

        // Use the pre-default score snapshot saved by claim_default().
        // Fall back to the current score if somehow missing (shouldn't happen).
        let pre_default_score = get_pre_default_payer_score(&env, invoice_id)
            .unwrap_or_else(|| get_payer_score(&env, &invoice.payer));

        save_appeal(
            &env,
            invoice_id,
            &AppealRecord {
                evidence_hash: evidence_hash.clone(),
                appealed_at: now.try_into().unwrap(),
                pre_default_score,
            },
        );

        invoice.status = InvoiceStatus::Appealed;
        save_invoice(&env, &invoice);
        crate::nft::sync_nft_state(&env, invoice_id)?;

        DefaultAppealedEvent {
            invoice_id: invoice_id,
            payer: invoice.payer.clone(),
            data: DefaultAppealed {
                invoice_id,
                payer: invoice.payer.clone(),
                evidence_hash,
                appealed_at: now,
            },
        }
        .publish(&env);

        Ok(())
    }

    /// Resolve a pending appeal (admin / governance only).
    ///
    /// * `upheld=true`  → reverse the default, add back exactly the penalty this default applied
    ///   (score changes made during the appeal and other defaults' penalties are preserved),
    ///   status → Defaulted (reversed).
    ///   In practice the status transitions back to Defaulted with score restored so the LP
    ///   can still collect principal they were already refunded. The key effect is reputation repair.
    /// * `upheld=false` → reject the appeal; invoice remains Defaulted (status reverts from Appealed).
    /// Access: Admin only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Appealed -> Defaulted` either way; admin only [AUTH-5]; reputation
    /// only, no funds move; the default cannot be re-claimed [SET-2].
    pub fn resolve_appeal(env: Env, invoice_id: u64, upheld: bool) -> Result<(), ContractError> {
        require_admin(&env)?;
        record_admin_action(&env, "resolve_appeal");

        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        if invoice.status != InvoiceStatus::Appealed {
            return Err(ContractError::NotDefaulted);
        }

        let appeal = get_appeal(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        let now = env.ledger().timestamp();

        if upheld {
            // Issue #1434: reverse only the penalty *this* default applied.
            // Adding the stored delta back keeps every score change that
            // happened while the appeal was pending (on-time payments, decay)
            // and every penalty from other defaults that were never appealed.
            //
            // Fallback for appeals written before this store existed: the
            // penalty was always `min(DEFAULT_PENALTY_SCORE,
            // pre_default_score)`, so recompute it from the snapshot.
            let penalty = get_default_penalty_applied(&env, invoice_id)
                .unwrap_or_else(|| DEFAULT_PENALTY_SCORE.min(appeal.pre_default_score));
            let current_score = get_payer_score(&env, &invoice.payer);
            // `set_payer_score` clamps to the score ceiling (100).
            set_payer_score(&env, &invoice.payer, current_score.saturating_add(penalty));

            // Decrement invoices_defaulted count since the default was reversed
            let mut profile = get_reputation(&env, &invoice.payer);
            profile.invoices_defaulted = profile.invoices_defaulted.saturating_sub(1);
            set_reputation(&env, &profile);

            // Status moves back to Defaulted — the LP still received their refund,
            // but the reputational penalty on the payer is reversed.
            invoice.status = InvoiceStatus::Defaulted;
        } else {
            // Appeal rejected; mark as Defaulted again (was temporarily Appealed).
            invoice.status = InvoiceStatus::Defaulted;
        }

        save_invoice(&env, &invoice);
        // Issue #1360: lifecycle timestamp — the appeal concluded either way.
        invoice::record_invoice_resolved(&env, invoice_id, now);
        crate::nft::sync_nft_state(&env, invoice_id)?;

        AppealResolvedEvent {
            invoice_id: invoice_id,
            payer: invoice.payer.clone(),
            data: AppealResolved {
                invoice_id,
                payer: invoice.payer.clone(),
                upheld,
                resolved_at: now,
            },
        }
        .publish(&env);

        Ok(())
    }

    // ================================================================
    // Dispute Mechanism — payer raised disputes before settlement
    // ================================================================

    /// Dispute an invoice before settlement.
    ///
    /// * `invoice_id`  – the invoice to dispute
    /// * `reason_hash` – SHA-256 hash of off-chain dispute evidence
    /// Access: Payer only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Pending|PartiallyFunded|Funded -> Disputed`, at most once per
    /// invoice; payer only [AUTH-4].
    pub fn dispute_invoice(
        env: Env,
        invoice_id: u64,
        reason_hash: BytesN<32>,
    ) -> Result<(), ContractError> {
        if is_paused(&env) {
            return Err(ContractError::ContractPaused);
        }

        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        // Only the payer may dispute.
        require_payer_by_id(&env, invoice_id)?;

        // Check if already disputed.
        if get_dispute(&env, invoice_id).is_some() {
            return Err(ContractError::AlreadyDisputed);
        }

        // Only Pending, PartiallyFunded or Funded invoices can be disputed (before settlement).
        match invoice.status {
            InvoiceStatus::Pending | InvoiceStatus::PartiallyFunded | InvoiceStatus::Funded => {}
            InvoiceStatus::Paid => return Err(ContractError::AlreadyPaid),
            InvoiceStatus::Defaulted => return Err(ContractError::InvoiceDefaulted),
            InvoiceStatus::Appealed => return Err(ContractError::InvoiceAppealed),
            InvoiceStatus::Expired => return Err(ContractError::InvoiceExpired),
            InvoiceStatus::Cancelled => return Err(ContractError::AlreadyCancelled),
            InvoiceStatus::Disputed => return Err(ContractError::AlreadyDisputed),
        }

        let now_ts = env.ledger().timestamp();
        let now_ledger = env.ledger().sequence();

        save_dispute(
            &env,
            invoice_id,
            &DisputeRecord {
                reason_hash: reason_hash.clone(),
                disputed_at: now_ledger,
            },
        );

        invoice.status = InvoiceStatus::Disputed;
        save_invoice(&env, &invoice);
        // Issue #1360: lifecycle timestamp — always the latest dispute,
        // since reaching this point again requires an earlier one to have
        // already resolved.
        invoice::record_invoice_disputed(&env, invoice_id, now_ts);
        crate::nft::sync_nft_state(&env, invoice_id)?;

        InvoiceDisputedEvent {
            invoice_id: invoice_id,
            payer: invoice.payer.clone(),
            data: InvoiceDisputed {
                invoice_id,
                payer: invoice.payer.clone(),
                reason_hash,
                disputed_at: now_ts,
            },
        }
        .publish(&env);

        Ok(())
    }

    /// Resolve a dispute (admin / governance only).
    ///
    /// * `resolution_hash` – Optional hash of resolution details
    /// * `resolution`      – Ruling: 1 = Upheld (Payer right), 2 = Rejected (Freelancer right)
    /// Access: Admin only
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// `Disputed -> Cancelled` (1) with refunds, or back to the status implied
    /// by `amount_funded` (2) [ACC-5]; admin only [AUTH-5]. An insufficient
    /// balance for the refunds reverts the whole resolution [RB-3][NE-2].
    pub fn resolve_dispute(
        env: Env,
        invoice_id: u64,
        resolution_hash: BytesN<32>,
        resolution: u32,
    ) -> Result<(), ContractError> {
        with_reentrancy_lock(&env, || {
            require_admin(&env)?;
            record_admin_action(&env, "resolve_dispute");

            if !invoice_exists(&env, invoice_id) {
                return Err(ContractError::InvoiceNotFound);
            }

            let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

            if invoice.status != InvoiceStatus::Disputed {
                return Err(ContractError::NotDisputed);
            }

            match resolution {
                1 => {
                    // Upheld: Payer is right.
                    // CEI: update state before external token transfers
                    invoice.status = InvoiceStatus::Cancelled;
                    save_invoice(&env, &invoice);


                    // Refund LPs if it was funded. Loop bound is 0..funders.len()
                    // so the .ok_or branch is unreachable under normal execution;
                    // the typed error only fires if the underlying invariant is
                    // broken, in which case the Soroban runtime reverts this
                    // invocation and rolls back the preceding save_invoice.
                    let funders = get_invoice_funders(&env, invoice_id);
                    if !funders.is_empty() {
                        for i in 0..funders.len() {
                            let (funder_addr, fund_amt) = funders
                                .get(i)
                                .ok_or(ContractError::FunderIndexOutOfBounds)?;
                            // Issue #1432: overflow is an error, never a
                            // refund larger than what the LP paid.
                            let refund = tranche_cost(fund_amt, invoice.discount_rate)?;
                            token_safety::pay_or_escrow(
                                &env,
                                &invoice.token,
                                &funder_addr,
                                refund,
                                invoice_id,
                                token_safety::PayoutReason::DisputeRefund,
                            )?;
                        }
                    }

                    // Refund payer if a partial payment was made.
                    if invoice.amount_paid > 0 {
                        let refund_amount = invoice.amount_paid;
                        token_safety::pay_or_escrow(
                            &env,
                            &invoice.token,
                            &invoice.payer,
                            refund_amount,
                            invoice_id,
                            token_safety::PayoutReason::DisputeRefund,
                        )?;

                        DisputeUpheldPayerRefundEvent {
                            invoice_id: invoice_id,
                            payer: invoice.payer.clone(),
                            data: DisputeUpheldPayerRefund {
                                invoice_id,
                                payer: invoice.payer.clone(),
                                amount: refund_amount,
                            },
                        }
                        .publish(&env);
                    }
                }
                2 => {
                    // Rejected: Freelancer is right.
                    // Restore status based on funding level.
                    if invoice.amount_funded == invoice.amount {
                        invoice.status = InvoiceStatus::Funded;
                    } else if invoice.amount_funded > 0 {
                        invoice.status = InvoiceStatus::PartiallyFunded;
                    } else {
                        invoice.status = InvoiceStatus::Pending;
                    }
                }
                _ => return Err(ContractError::Unauthorized), // Invalid resolution
            }

            save_invoice(&env, &invoice);
            // Issue #1360: lifecycle timestamp — the dispute concluded either way.
            invoice::record_invoice_resolved(&env, invoice_id, env.ledger().timestamp());
            crate::nft::sync_nft_state(&env, invoice_id)?;

            DisputeResolvedEvent {
                invoice_id: invoice_id,
                resolution_hash: resolution_hash.clone(),
                data: DisputeResolved {
                    invoice_id,
                    resolution_hash,
                    resolution,
                    resolved_at: env.ledger().timestamp(),
                },
            }
            .publish(&env);

            Ok(())
        })
    }

    /// Auto-resolve a dispute after the timeout has passed.
    ///
    /// * `invoice_id` – the invoice to auto-resolve
    /// Access: Anyone
    ///
    /// Lifecycle invariants (docs/invoice-lifecycle-invariants.md):
    /// Same as `resolve_dispute(2)` after `dispute_timeout_ledgers`;
    /// permissionless but time-gated [ACC-5].
    pub fn auto_resolve_dispute(env: Env, invoice_id: u64) -> Result<(), ContractError> {
        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }

        let mut invoice = try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;

        if invoice.status != InvoiceStatus::Disputed {
            return Err(ContractError::NotDisputed);
        }

        let dispute = get_dispute(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)?;
        let config = crate::storage::get_config(&env).ok_or(ContractError::Unauthorized)?;

        let now_ledger = env.ledger().sequence();

        if u64::from(now_ledger)
            < u64::from(dispute.disputed_at).saturating_add(config.dispute_timeout_ledgers)
        {
            return Err(ContractError::Unauthorized); // Or a more specific error like TimeoutNotReached
        }

        // Auto-resolve: Default to Rejected (Freelancer right) to prevent DOS.
        if invoice.amount_funded == invoice.amount {
            invoice.status = InvoiceStatus::Funded;
        } else if invoice.amount_funded > 0 {
            invoice.status = InvoiceStatus::PartiallyFunded;
        } else {
            invoice.status = InvoiceStatus::Pending;
        }

        save_invoice(&env, &invoice);
        // Issue #1360: lifecycle timestamp — the dispute concluded (by timeout).
        invoice::record_invoice_resolved(&env, invoice_id, env.ledger().timestamp());
        crate::nft::sync_nft_state(&env, invoice_id)?;

        let empty_hash = BytesN::from_array(&env, &[0u8; 32]);
        DisputeResolvedEvent {
            invoice_id: invoice_id,
            resolution_hash: empty_hash.clone(),
            data: DisputeResolved {
                invoice_id,
                resolution_hash: empty_hash,
                resolution: 2, // Rejected
                resolved_at: env.ledger().timestamp(),
            },
        }
        .publish(&env);

        Ok(())
    }

    // ================================================================
    // Contract Configuration
    // ================================================================

    #[allow(clippy::too_many_arguments)]
    /// `update_config` contract entry point.
///
/// Access: Anyone
pub fn update_config(
        env: Env,
        caller: Address,
        high_rep_threshold: u32,
        bonus_bps: u32,
        min_discount_rate_bps: u32,
        decay_rate_bps: u32,
        decay_period_ledgers: u64,
        dispute_timeout_ledgers: u64,
        xlm_sac_address: Address,
        usdc_sac_address: Address,
        eurc_sac_address: Address,
    ) -> Result<(), ContractError> {
        check_rate_limit(&env, "update_config", ECONOMIC_PARAM_COOLDOWN_LEDGERS)?;
        crate::config::update_config(
            &env,
            &caller,
            high_rep_threshold,
            bonus_bps,
            min_discount_rate_bps,
            decay_rate_bps,
            decay_period_ledgers,
            dispute_timeout_ledgers,
            xlm_sac_address,
            usdc_sac_address,
            eurc_sac_address,
        )
        .map_err(|e| match e {
            crate::config::ConfigError::Unauthorized => ContractError::Unauthorized,
            crate::config::ConfigError::InvalidBonusBps => ContractError::InvalidAmount,
            crate::config::ConfigError::InvalidMinDiscountRate => ContractError::InvalidDiscountRate,
            crate::config::ConfigError::InvalidDecayRate => ContractError::InvalidDecayRate,
            crate::config::ConfigError::InvalidRepThreshold => ContractError::InvalidRepThreshold,
        })
    }

    /// `get_config` contract entry point.
///
/// Access: Anyone
pub fn get_config(env: Env) -> Result<Config, ContractError> {
        crate::storage::get_config(&env).ok_or(ContractError::Unauthorized)
    }
    // payer_score
    // ----------------------------------------------------------------
    /// Access: Anyone
    pub fn payer_score(env: Env, payer: Address) -> u32 {
        get_payer_score(&env, &payer)
    }

    // ----------------------------------------------------------------
    // lp_score  (Issue #34)
    // ----------------------------------------------------------------
    /// Access: Anyone
    pub fn lp_score(env: Env, lp: Address) -> u32 {
        get_lp_score(&env, &lp)
    }

    // ----------------------------------------------------------------
    // get_top_payers (Issue #77)
    // ----------------------------------------------------------------
    /// Return up to `limit` payers with the highest reputation scores.
    /// Reads from the maintained top-payers heap — no full-list sort required.
    /// Access: Anyone
    pub fn get_top_payers(env: Env, limit: u32) -> Vec<TopPayerEntry> {
        crate::top_payers::get_top_payers(&env, limit)
    }

    // ----------------------------------------------------------------
    // get_reputation (Issue #26)
    // ----------------------------------------------------------------
    /// Read an address's detailed reputation profile. Unknown addresses return
    /// a zeroed profile rather than panicking.
    /// Access: Anyone
    pub fn get_reputation(env: Env, address: Address) -> ReputationProfile {
        get_reputation(&env, &address)
    }

    // ----------------------------------------------------------------
    // Late-settlement scoring (Issue #1445)
    // ----------------------------------------------------------------
    /// Number of invoices `address` settled after their due date.
    /// Access: Anyone
    pub fn invoices_paid_late(env: Env, address: Address) -> u32 {
        invoice::get_invoices_paid_late(&env, &address)
    }

    /// Current late-settlement scoring rule.
    /// Access: Anyone
    pub fn get_late_settlement_params(env: Env) -> LateSettlementParams {
        invoice::get_late_settlement_params(&env)
    }

    /// Set the late-settlement grace period (seconds after `due_date` that
    /// score `0` instead of `+1`) and the penalty for settling after it.
    /// Bounds: `grace_period_secs <= MAX_LATE_GRACE_PERIOD_SECS`,
    /// `penalty_points <= MAX_LATE_PENALTY_POINTS`.
    /// Access: Admin only (governance via `UpdateLateSettlementParams`)
    pub fn set_late_settlement_params(
        env: Env,
        grace_period_secs: u64,
        penalty_points: u32,
    ) -> Result<(), ContractError> {
        require_admin(&env)?;
        if grace_period_secs > crate::constants::MAX_LATE_GRACE_PERIOD_SECS
            || penalty_points > crate::constants::MAX_LATE_PENALTY_POINTS
        {
            return Err(ContractError::InvalidLateSettlementParams);
        }
        check_rate_limit(
            &env,
            "set_late_settlement_params",
            ECONOMIC_PARAM_COOLDOWN_LEDGERS,
        )?;
        record_admin_action(&env, "set_late_settlement_params");
        let updated_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        let old = invoice::get_late_settlement_params(&env);
        invoice::set_late_settlement_params(
            &env,
            &LateSettlementParams {
                grace_period_secs,
                penalty_points,
            },
        );

        for (name, old_value, new_value) in [
            (
                "late_grace_period_secs",
                i128::from(old.grace_period_secs),
                i128::from(grace_period_secs),
            ),
            (
                "late_penalty_points",
                i128::from(old.penalty_points),
                i128::from(penalty_points),
            ),
        ] {
            let pn = Symbol::new(&env, name);
            env.events().publish(
                (
                    Symbol::new(&env, "parameter_updated"),
                    pn.clone(),
                    updated_by.clone(),
                ),
                ParameterUpdated {
                    param_name: pn,
                    old_value,
                    new_value,
                    updated_by: updated_by.clone(),
                },
            );
        }
        Ok(())
    }

    // ----------------------------------------------------------------
    // min_payer_reputation config (Issue #28)
    // ----------------------------------------------------------------
    /// Current minimum payer reputation required to fund an invoice (0 = off).
    /// Access: Anyone
    pub fn min_payer_reputation(env: Env) -> u32 {
        get_min_payer_reputation(&env)
    }

/// Update the minimum payer reputation threshold.
///
/// # Arguments
/// * `env` — host environment
/// * `value` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn set_min_payer_reputation(env: Env, value: u32) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(
            &env,
            "set_min_payer_reputation",
            ECONOMIC_PARAM_COOLDOWN_LEDGERS,
        )?;
        record_admin_action(&env, "set_min_payer_reputation");
        let updated_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        let old_value = get_min_payer_reputation(&env);
        set_min_payer_reputation(&env, value);
        let pn = Symbol::new(&env, "min_payer_reputation");
        ParameterUpdatedEvent {
            param_name: pn.clone(),
            updated_by: updated_by.clone(),
            data: ParameterUpdated {
                param_name: pn,
                old_value: old_value as i128,
                new_value: value as i128,
                updated_by,
            },
        }
        .publish(&env);
        Ok(())
    }

    // ----------------------------------------------------------------
    // Issue #655: staged mainnet rollout caps
    // ----------------------------------------------------------------
    /// Current per-invoice amount cap (0 = uncapped).
    /// Access: Anyone
    pub fn max_invoice_amount(env: Env) -> i128 {
        get_max_invoice_amount(&env)
    }

/// Update the maximum single-invoice amount. Intended to be raised over
///
/// # Arguments
/// * `env` — host environment
/// * `value` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn set_max_invoice_amount(env: Env, value: i128) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(
            &env,
            "set_max_invoice_amount",
            ECONOMIC_PARAM_COOLDOWN_LEDGERS,
        )?;
        let updated_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        let old_value = get_max_invoice_amount(&env);
        set_max_invoice_amount(&env, value);
        let pn = Symbol::new(&env, "max_invoice_amount");
        ParameterUpdatedEvent {
            param_name: pn.clone(),
            updated_by: updated_by.clone(),
            data: ParameterUpdated {
                param_name: pn,
                old_value,
                new_value: value,
                updated_by,
            },
        }
        .publish(&env);
        Ok(())
    }

    /// Current cumulative funded-volume cap for `token` (0 = uncapped).
    /// Access: Anyone
    pub fn token_volume_cap(env: Env, token: Address) -> i128 {
        get_token_volume_cap(&env, &token)
    }

/// Update the cumulative funded-volume cap for `token`. Intended to be
///
/// # Arguments
/// * `env` — host environment
/// * `token` — see signature
/// * `value` — see signature
///
/// # Returns
/// * `Ok(...)` on success; see Errors
///
/// # Errors
/// * `Unauthorized` if caller is not admin; plus validation errors
///
/// Access: Admin only
pub fn set_token_volume_cap(
        env: Env,
        token: Address,
        value: i128,
    ) -> Result<(), ContractError> {
        require_admin(&env)?;
        check_rate_limit(
            &env,
            "set_token_volume_cap",
            ECONOMIC_PARAM_COOLDOWN_LEDGERS,
        )?;
        let updated_by = get_admin(&env).ok_or(ContractError::Unauthorized)?;
        let old_value = get_token_volume_cap(&env, &token);
        set_token_volume_cap(&env, &token, value);
        // Note: the target token is not carried in the event topics (kept at
        // 3, matching every other parameter_updated event in this contract)
        // — it is visible in the `set_token_volume_cap` call's own arguments
        // on-chain, and callers needing it per-event should track via
        // `token_volume_cap(token)` reads rather than topic filtering.
        let pn = Symbol::new(&env, "token_volume_cap");
        ParameterUpdatedEvent {
            param_name: pn.clone(),
            updated_by: updated_by.clone(),
            data: ParameterUpdated {
                param_name: pn,
                old_value,
                new_value: value,
                updated_by,
            },
        }
        .publish(&env);
        Ok(())
    }

    // ----------------------------------------------------------------
    // suggested_discount_rate
    // ----------------------------------------------------------------
    /// Access: Anyone
    pub fn suggested_discount_rate(env: Env, payer: Address) -> u32 {
        let score = get_payer_score(&env, &payer);
        let capped = score.min(100);
        let rate = 500 + (100 - capped) * 5;
        rate.max(50)
    }

    /// Returns the invoice with the given `invoice_id`.
    ///
    /// This is a read-only view method that returns the full `Invoice`
    /// struct, including submitter, payer, LP, token, amount, discount rate,
    /// due date, status, and funding state.
    ///
    /// # Errors
    ///
    /// Returns `ContractError::InvoiceNotFound` if the invoice does not exist.
    // ----------------------------------------------------------------
    // get_invoice
    // ----------------------------------------------------------------
    /// Access: Anyone
    pub fn get_invoice(env: Env, invoice_id: u64) -> Result<Invoice, ContractError> {
        if !invoice_exists(&env, invoice_id) {
            return Err(ContractError::InvoiceNotFound);
        }
        try_load_invoice(&env, invoice_id).ok_or(ContractError::InvoiceNotFound)
    }

    // ----------------------------------------------------------------
    // get_invoices_batch (read-only, bounded batch lookup)
    // ----------------------------------------------------------------
    /// Issue #1356: looks up multiple invoice ids in one call. Input order
    /// is preserved in the output — `result[i]` answers `ids[i]` — and an
    /// id that does not exist resolves to `None` rather than being dropped
    /// (which would misalign the result with the input) or failing the
    /// whole call. A duplicate id simply resolves independently at each of
    /// its positions; since this method performs no aggregation itself,
    /// a duplicate cannot inflate anything a caller derives from it any
    /// more than issuing the same single read twice would.
    ///
    /// Rejects with `BatchTooLarge` before loading anything if `ids`
    /// exceeds [`crate::constants::MAX_BATCH_READ_INVOICES`] — this method
    /// intentionally has no "all invoices" mode; callers must name the ids
    /// they want.
    ///
    /// # Errors
    ///
    /// Returns `ContractError::BatchTooLarge` if `ids.len()` exceeds the cap.
    ///
    /// Access: Anyone
    pub fn get_invoices_batch(
        env: Env,
        ids: Vec<u64>,
    ) -> Result<Vec<Option<Invoice>>, ContractError> {
        if ids.len() > crate::constants::MAX_BATCH_READ_INVOICES {
            return Err(ContractError::BatchTooLarge);
        }
        let mut results: Vec<Option<Invoice>> = Vec::new(&env);
        for id in ids.iter() {
            results.push_back(try_load_invoice(&env, id));
        }
        Ok(results)
    }

    // ----------------------------------------------------------------
    // get_invoice_lifecycle_timestamps (read-only view)
    // ----------------------------------------------------------------
    /// Issue #1360: bounded lifecycle-transition timestamp record for
    /// `invoice_id`. Deliberately never checks `invoice_exists` or traps —
    /// an id with no recorded milestones (a legacy invoice submitted
    /// before this feature existed, or any other id) simply reads back as
    /// a record of all `None`s. Never mutates storage.
    ///
    /// Access: Anyone
    pub fn get_invoice_lifecycle_timestamps(
        env: Env,
        invoice_id: u64,
    ) -> invoice::InvoiceLifecycleTimestamps {
        invoice::get_invoice_lifecycle_timestamps(&env, invoice_id)
    }

    /// Access: Anyone
    pub fn get_invoice_count(env: Env) -> u64 {
        crate::invoice::read_next_invoice_id(&env).saturating_sub(1)
    }

    // ----------------------------------------------------------------
    // query_nft_metadata
    // ----------------------------------------------------------------
/// Get NFT metadata for an invoice
///
/// Access: Anyone
pub fn query_nft_metadata(env: Env, invoice_id: u64) -> Option<crate::nft::InvoiceNftMetadata> {
        crate::nft::query_nft_metadata(env, invoice_id)
    }

    // ----------------------------------------------------------------
    // query_nft_owner
    // ----------------------------------------------------------------
/// Get the owner of an invoice NFT
///
/// Access: Anyone
pub fn query_nft_owner(env: Env, invoice_id: u64) -> Option<Address> {
        crate::nft::query_nft_owner(env, invoice_id)
    }
}

impl InvoiceLiquidityContract {
    fn init_state(
        env: &Env,
        admin: Address,
        usdc_token: Address,
        eurc_token: Address,
        xlm_token: Address,
    ) -> Result<(), ContractError> {
        // The pre-#1447 guard checked `InvoiceCount`, which nothing ever
        // writes, so `initialize` could be called again to replace the
        // admin. `Admin` is always set below, so key the guard on it.
        // Issue #1162: `is_initialized` also honours the `Initialized` marker
        // and every legacy initialization signal.
        if crate::storage::is_initialized(env) {
            return Err(ContractError::AlreadyInitialized);
        }

        // Checks-effects-interactions: write the marker first so any
        // duplicate call fails before it can mutate state.
        env.storage()
            .instance()
            .set(&crate::storage::DataKey::Initialized, &true);

        env.storage()
            .instance()
            .set(&crate::storage::DataKey::Admin, &admin);
        // Issue #1444: a fresh instance is already at the current schema.
        env.storage().instance().set(
            &crate::storage::DataKey::StorageVersion,
            &crate::constants::CURRENT_STORAGE_VERSION,
        );
        env.storage()
            .instance()
            .set(&crate::storage::DataKey::FeeRate, &0_u32);
        env.storage()
            .instance()
            .set(&crate::storage::DataKey::MaxDiscountRate, &5000_u32);

        if !env.storage().instance().has(&StorageKey::NextInvoiceId) {
            env.storage()
                .instance()
                .set(&StorageKey::NextInvoiceId, &1_u64);
        }

        // Initialize config with token addresses
        let initial_config = crate::config::Config {
            high_rep_threshold: 70,
            bonus_bps: 100,
            min_discount_rate_bps: 100,
            decay_rate_bps: 50,
            decay_period_ledgers: 10000,
            dispute_timeout_ledgers: 10000,
            xlm_sac_address: xlm_token.clone(),
            usdc_sac_address: usdc_token.clone(),
            eurc_sac_address: eurc_token.clone(),
            price_oracle: None,
            max_oracle_age_ledgers: DEFAULT_MAX_ORACLE_AGE_LEDGERS,
        };
        crate::storage::set_config(env, &initial_config);

        // approve first token (USDC: 6 decimals)
        // approve initial tokens
        env.storage().persistent().set(
            &crate::storage::DataKey::ApprovedToken(usdc_token.clone()),
            &true,
        );

        env.storage().persistent().set(
            &crate::storage::DataKey::ApprovedToken(eurc_token.clone()),
            &true,
        );
        env.storage().persistent().set(
            &crate::storage::DataKey::TokenDecimals(usdc_token.clone()),
            &6_u32,
        );
        // Issue #1070: every approved token must have registered decimals.
        env.storage().persistent().set(
            &crate::storage::DataKey::TokenDecimals(eurc_token.clone()),
            &6_u32,
        );

        // approve native XLM SAC (7 decimals)
        env.storage().persistent().set(
            &crate::storage::DataKey::ApprovedToken(xlm_token.clone()),
            &true,
        );
        env.storage().persistent().set(
            &crate::storage::DataKey::TokenDecimals(xlm_token.clone()),
            &7_u32,
        );

        let mut list: Vec<Address> = Vec::new(env);
        list.push_back(usdc_token);
        list.push_back(xlm_token);
        list.push_back(eurc_token);

        env.storage()
            .persistent()
            .set(&crate::storage::DataKey::TokenList, &list);

        // Issue #1166: post-condition. Returning `Err` rolls everything back,
        // so partial authority or token state can never be committed.
        if !crate::storage::initialization_is_consistent(env) {
            return Err(ContractError::InitializationInconsistent);
        }

        ContractInitializedEvent {
            admin: admin.clone(),
            data: ContractInitialized {
                admin,
                usdc_token: list.get(0).unwrap(),
                xlm_token: list.get(1).unwrap(),
                eurc_token: list.get(2).unwrap(),
                timestamp: env.ledger().timestamp(),
            },
        }
        .publish(env);

        Ok(())
    }
}

/// Testnet-only (Issue #1447): the pre-constructor `initialize` entry point,
/// kept so instances deployed before constructors existed can still be
/// brought up. Compiled only with `--features legacy-init`; never ship it to
/// mainnet. Returns `AlreadyInitialized` once the constructor has run.
#[cfg(feature = "legacy-init")]
#[contractimpl]
impl InvoiceLiquidityContract {
    pub fn initialize(
        env: Env,
        admin: Address,
        usdc_token: Address,
        eurc_token: Address,
        xlm_token: Address,
    ) -> Result<(), ContractError> {
        Self::init_state(&env, admin, usdc_token, eurc_token, xlm_token)
    }
}

// ----------------------------------------------------------------
// TOKEN HELPERS
// ----------------------------------------------------------------

fn token_client<'a>(env: &'a Env, token: &Address) -> TokenClient<'a> {
    TokenClient::new(env, token)
}

/// Issue #1437: the invoice party invariant (freelancer ≠ payer), shared by
/// every path that sets `invoice.freelancer` or `invoice.payer` —
/// `submit_invoice`, `quote_invoice_submission`, `submit_invoices_batch`
/// and `transfer_invoice` — so a quote and the contract can never disagree.
fn validate_parties(freelancer: &Address, payer: &Address) -> Result<(), ContractError> {
    if freelancer == payer {
        return Err(ContractError::SelfInvoice);
    }
    Ok(())
}

/// Issue #1160: every fee-setting path (direct admin, governance via
/// `update_fee_rate` / `update_fee_tiers`, multisig) shares this bound.
fn validate_fee_rate(rate: u32) -> Result<(), ContractError> {
    if rate > MAX_PROTOCOL_FEE_BPS {
        return Err(ContractError::InvalidFeeRate);
    }
    Ok(())
}

/// Issue #1160: the stored maximum discount gates `update_invoice` and
/// batch submission, so it must not exceed the hard cap `submit_invoice`
/// already enforces; a discount above 100% makes funding cost negative.
fn validate_max_discount(rate: u32) -> Result<(), ContractError> {
    if rate > MAX_DISCOUNT_RATE {
        return Err(ContractError::InvalidDiscountRate);
    }
    Ok(())
}

fn discount_rate_as_i128(rate: u32) -> i128 {
    rate as i128
}

/// Issue #1432: `floor(amount * bps / 10_000)` for every fee, discount and
/// refund amount that feeds a transfer. Overflow is `ArithmeticOverflow`,
/// never a silent `0` (which would mean "no fee" / "no discount" and pay out
/// more than was collected).
pub(crate) fn bps_of(amount: i128, bps: u32) -> Result<i128, ContractError> {
    amount
        .checked_mul(discount_rate_as_i128(bps))
        .map(|v| v / 10_000)
        .ok_or(ContractError::ArithmeticOverflow)
}

/// Issue #1432: `floor(value * numerator / denominator)`, the pro-rata share
/// formula used for settlement payouts. Overflow (or a zero denominator) is
/// `ArithmeticOverflow`, never a silent `0` that would strand a funder's share.
pub(crate) fn mul_div(value: i128, numerator: i128, denominator: i128) -> Result<i128, ContractError> {
    value
        .checked_mul(numerator)
        .and_then(|v| v.checked_div(denominator))
        .ok_or(ContractError::ArithmeticOverflow)
}

/// Issue #1432: what an LP actually transferred for a `fund_amount` tranche,
/// `fund_amount - floor(fund_amount * rate / 10_000)`. Shared by
/// `fund_invoice` (the charge) and the partial-funding refund path, so the two
/// can never drift.
pub(crate) fn tranche_cost(fund_amount: i128, discount_rate: u32) -> Result<i128, ContractError> {
    fund_amount
        .checked_sub(bps_of(fund_amount, discount_rate)?)
        .ok_or(ContractError::ArithmeticOverflow)
}

/// Issue #1432: every amount `mark_paid` moves on full settlement, computed
/// (and overflow-checked) before any state write or transfer. Also backs
/// `quote_settlement`, so the view returns exactly the error the mutation
/// would.
pub(crate) struct SettlementAmounts {
    pub protocol_fee: i128,
    pub primary_lp_payout: i128,
    /// `(funder, share)` in funder-list order.
    pub shares: Vec<(Address, i128)>,
}

pub(crate) fn compute_settlement(
    env: &Env,
    invoice: &invoice::Invoice,
    funders: &Vec<(Address, i128)>,
) -> Result<SettlementAmounts, ContractError> {
    let fee_rate = InvoiceLiquidityContract::effective_fee_rate(env, invoice.amount);
    let protocol_fee = bps_of(invoice.amount, fee_rate)?;
    let distribute_amount = invoice.amount.saturating_sub(protocol_fee);

    let mut shares = Vec::new(env);
    let mut primary_lp_payout = 0;
    for i in 0..funders.len() {
        let (funder_addr, fund_amt) = funders
            .get(i)
            .ok_or(ContractError::FunderIndexOutOfBounds)?;
        let share = mul_div(distribute_amount, fund_amt, invoice.amount)?;
        if i == 0 {
            primary_lp_payout = share;
        }
        shares.push_back((funder_addr, share));
    }

    Ok(SettlementAmounts {
        protocol_fee,
        primary_lp_payout,
        shares,
    })
}

/// Issues #1431 / #1432: close a `PartiallyFunded` invoice into `terminal`
/// (`Cancelled` from `cancel_invoice`, `Expired` from `expire_invoice`) and
/// refund every partial funder exactly what it transferred
/// ([`tranche_cost`]). The single implementation for both paths, so they
/// cannot drift.
///
/// Order is compute → effects → interactions: every refund is computed (and
/// overflow-checked) first, then the status is saved and the outstanding
/// principal released, and only then are tokens moved. The caller must hold
/// the reentrancy lock.
///
/// Returns `(total_refunded, funder_count)`.
fn close_partially_funded(
    env: &Env,
    invoice: &mut invoice::Invoice,
    terminal: InvoiceStatus,
) -> Result<(i128, u32), ContractError> {
    let funders = get_invoice_funders(env, invoice.id);

    let mut refunds: Vec<(Address, i128)> = Vec::new(env);
    let mut total_refunded: i128 = 0;
    for i in 0..funders.len() {
        let (funder_addr, fund_amt) = funders
            .get(i)
            .ok_or(ContractError::FunderIndexOutOfBounds)?;
        let refund = tranche_cost(fund_amt, invoice.discount_rate)?;
        total_refunded = total_refunded
            .checked_add(refund)
            .ok_or(ContractError::ArithmeticOverflow)?;
        refunds.push_back((funder_addr, refund));
    }

    invoice.status = terminal;
    save_invoice(env, invoice);
    // Issue #1363: the funded tranches are being refunded in full, so they
    // stop being outstanding exposure for this token.
    invoice::adjust_outstanding_principal(env, &invoice.token, -invoice.amount_funded)?;

    for (funder_addr, refund) in refunds.iter() {
        token_safety::pay_or_escrow(
            env,
            &invoice.token,
            &funder_addr,
            refund,
            invoice.id,
            token_safety::PayoutReason::CancellationRefund,
        )?;
    }

    Ok((total_refunded, refunds.len()))
}

/// Compute 10^exp as i128 without std.  Used for token-decimal scaling.
/// Saturates at i128::MAX to prevent overflow for extreme inputs (max useful
/// value is 10^18 which fits comfortably inside i128).
fn ten_pow(exp: u32) -> i128 {
    let mut result: i128 = 1;
    for _ in 0..exp {
        result = result.saturating_mul(10);
    }
    result
}

// ----------------------------------------------------------------
// Legacy per-asset volume attribution
// ----------------------------------------------------------------
// Issue #1443: these matchers only route `add_volume`'s legacy
// `TotalVolumeXlm/Usdc/Eurc` counters. They play no part in token precision:
// amounts are always in the token's native precision, and the governance
// decimals registry (`get_token_decimals`) is the only precision source. The
// `Config::*_sac_address` fields they read are legacy, slated for removal in
// a follow-up storage migration.

/// Check if a token address is the XLM SAC address
fn is_xlm_token(env: &Env, token: &Address) -> bool {
    if let Some(config) = crate::storage::get_config(env) {
        token == &config.xlm_sac_address
    } else {
        false
    }
}


/// Check if a token address is the USDC address
fn is_usdc_token(env: &Env, token: &Address) -> bool {
    if let Some(config) = crate::storage::get_config(env) {
        token == &config.usdc_sac_address
    } else {
        false
    }
}


/// Check if a token address is the EURC address
fn is_eurc_token(env: &Env, token: &Address) -> bool {
    if let Some(config) = crate::storage::get_config(env) {
        token == &config.eurc_sac_address
    } else {
        false
    }
}


/// Referral accounting (audited; see docs/referral-audit.md).
///
/// The *only* writer of `DataKey::ReferralCount`. It is called exactly once per
/// successfully created invoice, from `submit_invoice` and
/// `submit_invoices_batch`, after every validation has passed. There is no
/// entry point that sets, edits, decrements or resets a count, and the
/// `referral_code` stored on an invoice is immutable after submission.
///
/// `ReferralCode::None` is a no-op. The increment is checked and fails closed
/// with `ArithmeticOverflow` (practically unreachable for a `u64`) instead of
/// wrapping or trapping.
fn record_referral(env: &Env, referral_code: &ReferralCode) -> Result<(), ContractError> {
    if let ReferralCode::Present(code) = referral_code {
        let key = crate::storage::DataKey::ReferralCount(code.clone());
        let current: u64 = env.storage().persistent().get(&key).unwrap_or(0);
        let next = current
            .checked_add(1)
            .ok_or(ContractError::ArithmeticOverflow)?;
        env.storage().persistent().set(&key, &next);
    }
    Ok(())
}

/// Validate invoice terms using the decimal precision stored for `token`.
///
/// The minimum accepted amount is `1` whole unit in the token's own precision:
/// - 6-decimal token (USDC): minimum = 1_000_000  (= 1 USDC)
/// - 7-decimal token (XLM):  minimum = 10_000_000 (= 1 XLM)
///
/// Fails with `TokenDecimalsNotConfigured` when no decimals are registered
/// for the token. This previously fell back silently to 6 (Issue #1070).
///
/// Issue #1051: this is the *only* amount-floor entry point. The former
/// decimals-blind `validate_invoice_terms` helper (which used a hardcoded
/// 6-decimal floor) was removed so no call-site can compare amounts against an
/// assumed scale.
fn validate_invoice_terms_with_token(
    env: &Env,
    amount: i128,
    due_date: u64,
    discount_rate: u32,
    token: &Address,
) -> Result<(), ContractError> {
    let decimals = token_safety::registered_token_decimals(env, token)?;

    let min_amount: i128 = ten_pow(decimals);
    validate_invoice_terms_for_min(env, amount, min_amount, due_date, discount_rate)
}

/// Core validation logic shared by the two public entry points above.
fn validate_invoice_terms_for_min(
    env: &Env,
    amount: i128,
    min_amount: i128,
    due_date: u64,
    discount_rate: u32,
) -> Result<(), ContractError> {
    if amount < min_amount {
        return Err(ContractError::InvalidAmount);
    }

    let max_rate: u32 = env
        .storage()
        .instance()
        .get(&crate::storage::DataKey::MaxDiscountRate)
        .unwrap_or(5000);
    if discount_rate == 0 || discount_rate > max_rate {
        return Err(ContractError::InvalidDiscountRate);
    }

    // The on-chain storage representation now uses u32 timestamps.
    if due_date > u64::from(u32::MAX) {
        return Err(ContractError::InvalidDueDate);
    }

    let now = env.ledger().timestamp();

    // Validate due date is in the future
    if due_date <= now {
        return Err(ContractError::InvalidDueDate);
    }

    if due_date < now.saturating_add(MIN_INVOICE_DURATION) {
        return Err(ContractError::DueDateTooSoon);
    }

    if due_date > now.saturating_add(MAX_INVOICE_DURATION) {
        return Err(ContractError::DueDateTooFar);
    }

    Ok(())
}

// ----------------------------------------------------------------
// FEE-TIER / SETTLEMENT-ROUNDING INVARIANTS (Issue #1179)
//
// `mark_paid` splits the settled amount into a protocol fee (to the admin)
// and a distribution (to the funding LPs). See docs/fee-tier-settlement.md
// for the verified behavior and the residual risk.
//
// INV-FEE1: `effective_fee_rate` uses the tier table whenever it is
//   non-empty and falls back to the flat `FeeRate` only when empty; the flat
//   rate is not a floor once any tier exists.
// INV-FEE2: the selected tier is the last entry in *storage order* whose
//   `min_amount <= invoice_amount` — not the greatest threshold.
//   `update_fee_tiers` does not sort the table.
// INV-FEE3: if no tier's `min_amount` is <= the amount, the effective rate is
//   0 (no fee); the lowest bracket's rate is not used as a minimum.
// INV-FEE4: the tier table is bounded by `MAX_FEE_TIERS` (20);
//   `update_fee_tiers` rejects a larger table with `TooManyFeeTiers`.
// INV-FEE5: `protocol_fee = floor(amount * rate / 10_000)`; for rate <= 10_000
//   the fee never exceeds the amount and `distribute = amount - fee >= 0`.
// INV-FEE6: with a single funder holding the whole amount,
//   `protocol_fee + funder_share == amount` exactly (contract balance
//   unchanged by settlement).
// INV-FEE7: the fee division truncates down; the discarded remainder is a
//   sub-unit amount, never rounded up.
// INV-FEE8: each `funder_share = floor(distribute * fund_amount / amount)`
//   truncates down too; `sum(shares) <= distribute`, and the difference
//   (dust, in `[0, N)`) stays in the contract — not redistributed, no sweep.
// INV-FEE9 (Issue #1432): every fee, discount, share and refund that feeds a
//   transfer goes through `bps_of` / `mul_div` / `tranche_cost`; an overflow
//   is `ArithmeticOverflow`, computed before any state write or transfer,
//   never a silent 0.
//
// Verified by tests_fee_tiers_rounding.rs and tests_checked_bps_math.rs.
// Residual risk (unsorted/unvalidated tables, the face-value ceiling implied
// by INV-FEE9) is enumerated in the doc, not covered here.
// ----------------------------------------------------------------
// ----------------------------------------------------------------
// FAILED-TRANSFER / PAYOUT ROLLBACK INVARIANTS (Issue #1178)
//
// A failed token transfer on a funded payout path must leave no trace.
// See docs/failed-transfer-rollback.md for the path table and evidence.
//
// INV-FT1: Every funded payout (freelancer advance in `fund_invoice`,
//   funder/protocol-fee distributions in `mark_paid`, refunds in
//   `cancel_invoice`, `claim_default` and `resolve_dispute`, and the escrow
//   release in `claim_pending_payout`) routes through token_safety's
//   `transfer_out_strict` / `pay_or_escrow` / `claim_pending`.
// INV-FT2: Those entry points follow Checks-Effects-Interactions: the
//   terminal status / accounting write and `save_invoice` happen *before*
//   the external transfer loop (see the `// CEI:` markers), and
//   `claim_pending` clears the escrow before its transfer. On a trap the
//   Soroban host rolls the whole invocation back, so the pre-transfer writes
//   are undone together with the failed transfer — never left half-applied.
// INV-FT3: A frozen *recipient* is escrowed (no transfer, no failure); a
//   frozen *initiator* is rejected earlier with `AccountFrozen`. Neither
//   path is a failed-transfer rollback.
// INV-FT4: `ensure_spendable` may reject a payout with the typed
//   `InsufficientContractBalance` before any token call; that is a checked
//   error path, distinct from a token that traps mid-transfer.
//
// Verified by tests_failed_payout_rollback.rs (VF-1..VF-7 in the doc).
// Residual risk (non-trapping misbehaving tokens; intentional `try_*`
// graceful degradations) is enumerated in the doc, not covered here.
// ----------------------------------------------------------------
// ----------------------------------------------------------------
// APPROVED-TOKEN ALLOWLIST INVARIANTS (Issue #1176)
//
// Single source of truth for "is this token usable". See
// docs/token-allowlist-invariants.md for the full audit.
//
// INV-AL1: resolution order is (1) an explicit `DataKey::ApprovedToken`
//   flag, which is authoritative once written, then (2) the Config-wired
//   bootstrap tokens, then (3) false. Because the explicit flag wins, a
//   `false` written by `remove_token` never falls through to re-approve a
//   core token.
// INV-AL2: every gate returns `ContractError::Unauthorized` for an
//   unapproved token, and (on submission paths) does so *before* decimals
//   or amount validation, so the error is always `Unauthorized`.
// INV-AL3: the gate is applied at submission (`submit_invoice`,
//   `submit_invoices_batch`, `convert_invoice_token` target,
//   `correct_token_decimals`) and at funding (`fund_invoice`, Issue #19).
//   `mark_paid` / settlement is deliberately NOT gated, so committed
//   principal in a token removed mid-flight can still be repaid.
// INV-AL4: `add_token` (re)approves; `remove_token` sets the explicit flag
//   to false and prunes `TokenList` but leaves `TokenDecimals` intact.
// ----------------------------------------------------------------
fn is_approved_token(env: &Env, token: &Address) -> bool {
    // The explicit allowlist flag is authoritative once set — `initialize()`
    // sets it `true` for the three core tokens (USDC/EURC/XLM) and
    // `remove_token()` sets it `false`, so an explicit `false` here means
    // the token was deliberately removed and must not fall through to the
    // Config-based check below (which would otherwise re-approve a removed
    // core token unconditionally).
    if let Some(approved) = env
        .storage()
        .persistent()
        .get::<_, bool>(&crate::storage::DataKey::ApprovedToken(token.clone()))
    {
        return approved;
    }

    // No explicit flag has ever been recorded for this token — fall back to
    // the wired tokens in Config (covers state that predates the explicit
    // ApprovedToken flag).
    if let Some(config) = crate::storage::get_config(env) {
        if token == &config.usdc_sac_address
            || token == &config.eurc_sac_address
            || token == &config.xlm_sac_address
        {
            return true;
        }
    }

    false
}

fn notify_distribution_funding(env: &Env, lp: &Address, amount_usdc_equivalent: i128) {
    let Some(dist_contract) = env
        .storage()
        .instance()
        .get::<_, Address>(&crate::storage::DataKey::DistributionContract)
    else {
        return;
    };

    let args = vec![
        env,
        lp.clone().into_val(env),
        amount_usdc_equivalent.into_val(env),
    ];
    env.invoke_contract::<()>(&dist_contract, &Symbol::new(env, "accrue_lp"), args);
}

fn notify_distribution_settlement(
    env: &Env,
    freelancer: &Address,
    payer: &Address,
    settled_on_time: bool,
) {
    let Some(dist_contract) = env
        .storage()
        .instance()
        .get::<_, Address>(&crate::storage::DataKey::DistributionContract)
    else {
        return;
    };

    let args = vec![
        env,
        freelancer.clone().into_val(env),
        payer.clone().into_val(env),
        settled_on_time.into_val(env),
    ];
    env.invoke_contract::<()>(&dist_contract, &Symbol::new(env, "accrue_settlement"), args);
}

// ----------------------------------------------------------------
// TEST MODULES
// ----------------------------------------------------------------

pub(crate) mod test;
// Issue #124 / #641 / #639: multisig admin module + error-path coverage
// (AlreadySigned / ProposalExpired / ThresholdNotReached).
mod tests_insurance_integration;
mod tests_lifecycle_integration;
mod tests_min_invoice_amount;
mod tests_multisig_admin;
mod tests_new_features;
mod tests_oracle_registry;
mod tests_storage;
mod tests_storage_layout;
// Issue #MEV-1: resolve_fund_queue maturity delay
mod tests_mev_mitigation;
// Issue #1012: archival/retention tests for fund-queue state (Issues
// #1011/#1013/#1014/#1015)
mod tests_queue_archival;
// Issue #1018: property tests generalizing #1012's renewal/archival
// scenarios across arbitrary join-spacing sequences
mod tests_queue_renewal_proptest;
// Issue #1017: resolve_fund_queue must not finalize a queue's unresolved
// economic state once the invoice has already been cancelled/expired/etc.
mod tests_queue_status_gate;
// Issue #76 / #1066: execution-cost benchmarks + absolute WASM/instruction
// thresholds. Previously present but never registered, so it never ran and
// had drifted out of sync with the current contract API.
mod tests_benchmarks;
// Issue #1067: a trapped resource-limit invocation must roll back
// atomically (no partial storage writes, no stranded token transfer).
mod tests_resource_limit_failure;
// Issue #1178: a failed Soroban token transfer on any funded payout path
// (freelancer advance, funder distribution, protocol fee, cancel/default
// refunds, upheld-dispute refunds, escrow release) must roll back the whole
// invocation — invoice, funder list, volume counter and balances unchanged.
mod tests_failed_payout_rollback;
// Issue #1179: the effective-fee-rate selection (flat vs tiered) and the
// integer-truncation rounding of the settlement split must be pinned:
// tier walk order, the zero-fee floor below the lowest bracket, fee/share
// truncation, and the dust retained in the contract.
mod tests_fee_tiers_rounding;
// Issue #invoice-count: get_invoice_count underflow safety
mod tests_invoice_count;
// Issue #1447: initialization via __constructor
mod tests_constructor;
// Issue #1448: raw-XDR event snapshots (byte compatibility of events)
mod tests_event_snapshots;
// Issue #1369: invoice-id allocation property test at the u64 boundary
mod tests_invoice_id_boundary;
// Issue #1370: durable aggregate counters vs invoice-record archival
mod tests_durable_counters;
// Issue #batch-reputation: batch_submit increments invoices_submitted
mod tests_batch_submit_reputation;
// Audit: submit_invoices_batch partial-failure / atomicity
mod tests_batch_atomicity;
// Audit: top-payer ranking determinism
mod tests_top_payers;
// Issue #pause-checks: expire_invoice and appeal_default pause guards
mod tests_pause_checks;
// Economic security regression suite (threat-model B0/B1/D1) — declared here
// so the consolidated `es_*` tests run in every required CI cargo test pass.
mod tests_economic_security;
// Issue #34 reputation-weighted queue was previously ORPHANED (file present
// but never declared), so its queue-integrity/griefing guards never ran.
mod tests_lp_priority_queue;
// Issue #848: ADR-011 reputation cross-contract consistency audit
mod tests_reputation_state_isolation;
// Issue: payer reputation history / top-payer ranking vs lifecycle events.
// Previously ORPHANED (file present but never declared), so it never ran.
mod tests_reputation_proptest;
// Issue #849: ADR-004 lazy reputation decay multi-year idle coverage
mod tests_reputation_decay_long_idle;
// Issue #850: ADR-007 NFT event emission verification
mod tests_nft_event_emission;
// Issue #851: NFT transfer reputation and insurance consistency
mod tests_nft_transfer_consistency;
// Issues #914, #915, #916, #918: Configuration parameter bounds validation
mod tests_config_parameter_bounds;
// Issues #1070–#1073: token decimals, SAC authorization, frozen accounts, clawback
mod tests_token_safety;
// Issue #1025: Benchmark extension cost at maximum depth and queue TTL / pause controls
mod tests_max_depth_extension;
// Issue #1027: Focused tests for join-order tie-breaking replacement
mod tests_tie_breaking;
// Issue #1160: custody, payout and refund accounting regressions
mod tests_custody_accounting;
// Issue #1161: privileged-control (authority matrix) regression suite
mod tests_authority_matrix;
// Issue #1362: funding allocation summary regression suite
mod tests_funding_allocation;
// Issue #1364: pending refund liability breakdown regression suite
mod tests_pending_refund_breakdown;
// Issues #1365/#1366: verified-price provenance and per-source health
mod tests_oracle_price_diagnostics;
// Issue #1355: cursor pagination for mutable LP invoice lists
mod tests_lp_invoice_cursor_pagination;
// Issue #1356: bounded multi-invoice read endpoint
mod tests_invoices_batch_read;
// Issue #1357: read-only invoice submission quote
mod tests_invoice_submission_quote;
// Issue #1359: expose LP yield calculation inputs with claimable amount
mod tests_funder_yield_breakdown;
// Issue #1354: payer-scoped invoice history
mod tests_payer_invoice_history;
// Issue #1438: reentrancy lock is routed through one guarded wrapper
mod tests_reentrancy_guard;
// Issue #1439: multisig admin path is audit-logged and rate-limited
mod tests_multisig_admin_audit;
// Issue #1168 / #1430: state-transition table. Previously ORPHANED (file
// present but never declared), so the docs cited tests that never ran.
mod tests_state_transitions;
// Issue #1173 / #1431: cancellation and expiry accounting. Previously
// ORPHANED as well.
mod tests_cancel_expire_accounting;
// Issue #1432: typed overflow errors in fee, discount and payout math
mod tests_checked_bps_math;
