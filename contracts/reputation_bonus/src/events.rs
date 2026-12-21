use soroban_sdk::{contractevent, contracttype, Address, BytesN, Env, Symbol};

use crate::invoice::{Invoice, InvoiceStatus};

/// Stable audit identifiers for governance-controlled reputation parameters.
/// Keep these strings unique and unchanged unless the audit schema changes.
pub const PARAM_HIGH_REP_THRESHOLD: &str = "high_rep_threshold";
pub const PARAM_BONUS_BPS: &str = "bonus_bps";
pub const PARAM_MIN_DISCOUNT_RATE_BPS: &str = "min_discount_rate_bps";

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ParameterUpdated {
    pub param_name: Symbol,
    pub old_value: i128,
    pub new_value: i128,
    pub updated_by: Address,
}

pub fn emit_parameter_updated(
    env: &Env,
    param_name: &str,
    old_value: i128,
    new_value: i128,
    updated_by: &Address,
) {
    let pn = Symbol::new(env, param_name);
    ParameterUpdatedEvent {
        param_name: pn.clone(),
        updated_by: updated_by.clone(),
        data: ParameterUpdated {
            param_name: pn,
            old_value,
            new_value,
            updated_by: updated_by.clone(),
        },
    }
    .publish(env);
}

/// Issue #1448: on-chain event for [`ParameterUpdated`]. Topics
/// `("parameter_updated", param_name, updated_by)`, data the
/// `ParameterUpdated` value.
#[contractevent(topics = ["parameter_updated"], data_format = "single-value")]
pub struct ParameterUpdatedEvent {
    #[topic]
    pub param_name: Symbol,
    #[topic]
    pub updated_by: Address,
    pub data: ParameterUpdated,
}

/// Emitted once, when the contract is initialised (Issue #538).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ContractInitialized {
    pub admin: Address,
}

/// Issue #1448: on-chain event for [`ContractInitialized`]. Topics `("init", admin)`, data
/// the `ContractInitialized` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["init"], data_format = "single-value")]
pub struct ContractInitializedEvent {
    #[topic]
    pub admin: Address,
    pub data: ContractInitialized,
}

pub fn emit_initialized(env: &Env, admin: &Address) {
    ContractInitializedEvent {
        admin: admin.clone(),
        data: ContractInitialized {
            admin: admin.clone(),
        },
    }
    .publish(env);
}

/// Emitted when the full bonus config is replaced via `set_config` (Issue #538).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigSet {
    pub high_rep_threshold: u32,
    pub bonus_bps: u32,
    pub min_discount_rate_bps: u32,
}

/// Issue #1448: on-chain event for [`ConfigSet`]. Topics `("cfg_set")`, data
/// the `ConfigSet` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["cfg_set"], data_format = "single-value")]
pub struct ConfigSetEvent {
    pub data: ConfigSet,
}

pub fn emit_config_set(
    env: &Env,
    high_rep_threshold: u32,
    bonus_bps: u32,
    min_discount_rate_bps: u32,
) {
    ConfigSetEvent {
        data: ConfigSet {
            high_rep_threshold,
            bonus_bps,
            min_discount_rate_bps,
        },
    }
    .publish(env);
}

/// Emitted when a new invoice is submitted (Issue #538).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceSubmitted {
    pub invoice_id: u64,
    pub freelancer: Address,
    pub payer: Address,
    pub amount: i128,
    pub due_date: u64,
    pub effective_discount_rate_bps: u32,
}

/// Issue #1448: on-chain event for [`InvoiceSubmitted`]. Topics `("submitted", invoice_id, freelancer, payer)`, data
/// the `InvoiceSubmitted` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["submitted"], data_format = "single-value")]
pub struct InvoiceSubmittedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub freelancer: Address,
    #[topic]
    pub payer: Address,
    pub data: InvoiceSubmitted,
}

pub fn emit_invoice_submitted(env: &Env, invoice: &Invoice) {
    InvoiceSubmittedEvent {
        invoice_id: invoice.id,
        freelancer: invoice.freelancer.clone(),
        payer: invoice.payer.clone(),
        data: InvoiceSubmitted {
            invoice_id: invoice.id,
            freelancer: invoice.freelancer.clone(),
            payer: invoice.payer.clone(),
            amount: invoice.amount,
            due_date: invoice.due_date,
            effective_discount_rate_bps: invoice.effective_discount_rate_bps,
        },
    }
    .publish(env);
}

/// Emitted when an invoice status transitions (paid/defaulted) (Issue #538).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceStatusChanged {
    pub invoice_id: u64,
    pub freelancer: Address,
    pub payer: Address,
    pub status: InvoiceStatus,
}

pub fn emit_invoice_status_changed(env: &Env, invoice: &Invoice) {
    let invoice_id = invoice.id;
    let data = InvoiceStatusChanged {
        invoice_id: invoice.id,
        freelancer: invoice.freelancer.clone(),
        payer: invoice.payer.clone(),
        status: invoice.status.clone(),
    };
    // The first topic names the new status, so each status is its own event.
    match invoice.status {
        InvoiceStatus::Paid => InvoicePaidEvent { invoice_id, data }.publish(env),
        InvoiceStatus::Defaulted => InvoiceDefaultedEvent { invoice_id, data }.publish(env),
        InvoiceStatus::Pending => InvoicePendingEvent { invoice_id, data }.publish(env),
        InvoiceStatus::Funded => InvoiceFundedEvent { invoice_id, data }.publish(env),
    }
}

/// Issue #1448: invoice moved to `Paid`. Topics `("paid", invoice_id)`,
/// data the `InvoiceStatusChanged` value.
#[contractevent(topics = ["paid"], data_format = "single-value")]
pub struct InvoicePaidEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: InvoiceStatusChanged,
}

/// Issue #1448: invoice moved to `Defaulted`. Topics
/// `("defaulted", invoice_id)`, data the `InvoiceStatusChanged` value.
#[contractevent(topics = ["defaulted"], data_format = "single-value")]
pub struct InvoiceDefaultedEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: InvoiceStatusChanged,
}

/// Issue #1448: invoice moved to `Pending`. Topics
/// `("pending", invoice_id)`, data the `InvoiceStatusChanged` value.
#[contractevent(topics = ["pending"], data_format = "single-value")]
pub struct InvoicePendingEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: InvoiceStatusChanged,
}

/// Issue #1448: invoice moved to `Funded`. Topics
/// `("funded", invoice_id)`, data the `InvoiceStatusChanged` value.
#[contractevent(topics = ["funded"], data_format = "single-value")]
pub struct InvoiceFundedEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: InvoiceStatusChanged,
}

/// Issue #1444: the contract's WASM was replaced. The new code takes effect
/// when the invocation that called `upgrade` completes.
#[contractevent(topics = ["upgraded"], data_format = "map")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContractUpgraded {
    #[topic]
    pub authority: Address,
    pub new_wasm_hash: BytesN<32>,
    pub storage_version: u32,
}

/// Issue #1444: `migrate` moved storage to a newer schema version.
#[contractevent(topics = ["migrated"], data_format = "map")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageMigrated {
    pub from_version: u32,
    pub to_version: u32,
}
