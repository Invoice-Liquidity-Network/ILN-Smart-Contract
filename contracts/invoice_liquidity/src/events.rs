//! Event payload schemas for the invoice liquidity contract.
//!
//! # Stability contract (audited — see `docs/event-topic-audit.md`)
//!
//! * **Topic 0** is always a `Symbol` naming the event (`"funded"`,
//!   `"paid"`, ...). Optional topics that follow are scoping keys
//!   (`invoice_id`, `lp`/`funder`, `feed_type`, ...), never payload data.
//! * A topic symbol identifies exactly one payload type, and a payload type is
//!   emitted under exactly one topic symbol. The only deliberate fan-in is
//!   several *call sites* emitting the same (topic, payload) pair, e.g.
//!   `parameter_updated` (discriminated by `ParameterUpdated::param_name`) or
//!   `expired` (emitted by `expire_invoice` and by inline expiry detection).
//! * Payload structs are `#[contracttype]` maps keyed by field name. Fields
//!   must not be renamed or removed; additions are a breaking change for
//!   strict decoders and must be announced in `CHANGELOG.md`.
//! * Events are only observable if the emitting invocation succeeds: Soroban
//!   discards the events of any call that returns `Err`. A rejection "event"
//!   emitted before an `Err` return (e.g. `queue_resolve_attempt` with
//!   `success = false`) is therefore never visible on-chain.
//! * The ledger sequence/close time of an event comes from the Soroban event
//!   envelope (RPC `getEvents` `ledger` / `ledgerClosedAt`); payload
//!   `timestamp`-style fields are an additional convenience, not the source
//!   of truth.
//!
//! `src/tests_event_topics.rs` pins the topic -> payload registry and the
//! lifecycle payload field lists so any drift fails CI.

use soroban_sdk::{contractevent, contracttype, Address, BytesN, Symbol};

use crate::invoice::{InvoiceStatus, ReferralCode};
use crate::oracle_registry::OracleFeedType;

/// Issue #640: emitted when a multisig-approved `RotateSigner` proposal
/// executes, scheduling (but not yet applying) the signer swap.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct SignerRotationScheduled {
    pub old_signer: Address,
    pub new_signer: Address,
    pub effective_at: u64,
}

/// Issue #1448: on-chain event for [`SignerRotationScheduled`]. Topics `("signer_rotation_scheduled")`, data
/// the `SignerRotationScheduled` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["signer_rotation_scheduled"], data_format = "single-value")]
pub struct SignerRotationScheduledEvent {
    pub data: SignerRotationScheduled,
}

/// Issue #640: emitted once a scheduled rotation's timelock has elapsed
/// and the signer swap has actually been applied.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct SignerRotationFinalized {
    pub old_signer: Address,
    pub new_signer: Address,
}

/// Issue #1448: on-chain event for [`SignerRotationFinalized`]. Topics `("signer_rotation_finalized")`, data
/// the `SignerRotationFinalized` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["signer_rotation_finalized"], data_format = "single-value")]
pub struct SignerRotationFinalizedEvent {
    pub data: SignerRotationFinalized,
}

/// Issue #640: emitted when a pending signer rotation is cancelled before
/// it takes effect.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct SignerRotationCancelled {
    pub old_signer: Address,
    pub new_signer: Address,
}

/// Issue #1448: on-chain event for [`SignerRotationCancelled`]. Topics `("signer_rotation_cancelled")`, data
/// the `SignerRotationCancelled` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["signer_rotation_cancelled"], data_format = "single-value")]
pub struct SignerRotationCancelledEvent {
    pub data: SignerRotationCancelled,
}

/// Emitted when an oracle is registered for a feed type, either as the
/// feed-type-wide default (`token: None`) or a per-token override
/// (`token: Some(..)`) (Issue #532).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct OracleRegistered {
    pub feed_type: OracleFeedType,
    pub token: Option<Address>,
    pub oracle: Address,
}

/// Issue #1448: on-chain event for [`OracleRegistered`]. Topics `("oracle_registered", feed_type)`, data
/// the `OracleRegistered` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["oracle_registered"], data_format = "single-value")]
pub struct OracleRegisteredEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: OracleRegistered,
}

/// Emitted when an oracle registration is removed (Issue #532).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct OracleUnregistered {
    pub feed_type: OracleFeedType,
    pub token: Option<Address>,
}

/// Issue #1448: on-chain event for [`OracleUnregistered`]. Topics `("oracle_removed", feed_type)`, data
/// the `OracleUnregistered` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["oracle_removed"], data_format = "single-value")]
pub struct OracleUnregisteredEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: OracleUnregistered,
}

/// Emitted every time `fund_invoice` (or another caller) queries an oracle,
/// recording its staleness at that moment (Issue #532).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct OracleHealthRecorded {
    pub feed_type: OracleFeedType,
    pub token: Address,
    pub is_stale: bool,
    pub last_data_age_ledgers: u64,
    pub consecutive_stale_count: u32,
    /// Issue #1053: consecutive duplicate (identical-timestamp) updates from
    /// the same oracle, so monitors can see a "frozen" oracle building up
    /// before oracle-gated funding is rejected with `OracleDuplicateUpdate`.
    pub consecutive_duplicate_count: u32,
}

/// Issue #1448: on-chain event for [`OracleHealthRecorded`]. Topics `("oracle_health_recorded", feed_type)`, data
/// the `OracleHealthRecorded` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["oracle_health_recorded"], data_format = "single-value")]
pub struct OracleHealthRecordedEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: OracleHealthRecorded,
}

/// Emitted once when a feed type + token's oracle resolution channel is
/// automatically circuit-tripped after `MAX_CONSECUTIVE_STALE_QUERIES`
/// consecutive stale responses from the same oracle. `token` is included
/// alongside the task-specified `feed_type`/`consecutive_stale_count`
/// fields — matching `OracleHealthRecorded`'s shape — since a bare
/// feed-type-only event wouldn't identify which resolution channel tripped
/// in a deployment with multiple per-token overrides.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct OracleCircuitTripped {
    pub feed_type: OracleFeedType,
    pub token: Address,
    pub consecutive_stale_count: u32,
}

/// Issue #1448: on-chain event for [`OracleCircuitTripped`]. Topics `("oracle_circuit_tripped", feed_type)`, data
/// the `OracleCircuitTripped` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["oracle_circuit_tripped"], data_format = "single-value")]
pub struct OracleCircuitTrippedEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: OracleCircuitTripped,
}

/// Emitted when governance resets a tripped oracle circuit breaker.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct OracleCircuitReset {
    pub feed_type: OracleFeedType,
    pub token: Address,
}

/// Issue #1448: on-chain event for [`OracleCircuitReset`]. Topics `("oracle_circuit_reset", feed_type)`, data
/// the `OracleCircuitReset` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["oracle_circuit_reset"], data_format = "single-value")]
pub struct OracleCircuitResetEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: OracleCircuitReset,
}

/// Issue #1048: emitted when a tripped oracle circuit breaker auto-recovers
/// (half-open → closed) after the oracle that caused the trip served a
/// *sustained* run of fresh, timestamp-advancing responses — see
/// `oracle_registry::CIRCUIT_RECOVERY_HEALTHY_OBSERVATIONS` /
/// `CIRCUIT_RECOVERY_MIN_LEDGERS`. Distinct from `OracleCircuitReset`, which is
/// the governance fast-path clear. `healthy_observations` is the length of the
/// qualifying streak and `elapsed_ledgers` the number of ledgers it spanned.
/// The message is `symbol!("oracle_circuit_recovered")`.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct OracleCircuitRecovered {
    pub feed_type: OracleFeedType,
    pub token: Address,
    pub healthy_observations: u32,
    pub elapsed_ledgers: u64,
}

/// Emitted when a price source is added to a feed type's multi-source list
/// (Issue #price-deviation).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PriceSourceAdded {
    pub feed_type: OracleFeedType,
    pub oracle: Address,
}

/// Issue #1448: on-chain event for [`PriceSourceAdded`]. Topics `("price_source_added", feed_type)`, data
/// the `PriceSourceAdded` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["price_source_added"], data_format = "single-value")]
pub struct PriceSourceAddedEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: PriceSourceAdded,
}

/// Emitted when a price source is removed from a feed type's multi-source list.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PriceSourceRemoved {
    pub feed_type: OracleFeedType,
    pub oracle: Address,
}

/// Issue #1448: on-chain event for [`PriceSourceRemoved`]. Topics `("price_source_removed", feed_type)`, data
/// the `PriceSourceRemoved` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["price_source_removed"], data_format = "single-value")]
pub struct PriceSourceRemovedEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: PriceSourceRemoved,
}

/// Issue #1047: emitted when an Identity oracle is added to a feed type's
/// multi-oracle quorum list, so `fund_invoice` will consult it (alongside the
/// others) and require N-of-M agreement on payer verification.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityOracleAdded {
    pub feed_type: OracleFeedType,
    pub oracle: Address,
}

/// Issue #1047: emitted when an Identity oracle is removed from a feed type's
/// multi-oracle quorum list.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityOracleRemoved {
    pub feed_type: OracleFeedType,
    pub oracle: Address,
}

/// Issue #1047: emitted when the registered Identity oracles fail to reach the
/// configured quorum on a payer's verification during oracle-gated funding —
/// feeders disagreed (or too few responded fresh + verified), so the call fails
/// closed. `verified_count` is how many agreed the payer was verified (with
/// fresh data); `required_quorum` is the configured `N`; `total_oracles` is the
/// size of the registered list. The message is
/// `symbol!("oracle_feeder_disagreement")`, and the token identifies which
/// resolution channel disagreed.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct OracleFeederDisagreement {
    pub feed_type: OracleFeedType,
    pub token: Address,
    pub verified_count: u32,
    pub required_quorum: u32,
    pub total_oracles: u32,
}

/// Issue #1049: emitted when oracle-gated payer verification is rejected
/// because the oracle's data is **stale** — its `timestamp` is older than
/// `max_age_ledgers` (or future-dated, which the shared freshness rule treats
/// as stale). This is the *failure* signal, distinct from `OracleHealthRecorded`
/// (a raw observation): it records the rejection reason and the exact bound
/// that was exceeded.
///
/// `age_ledgers` is the saturating ledger distance (`current - data_timestamp`)
/// — `0` when the data is future-dated. Compare `data_timestamp` against the
/// ledger the event was emitted at to distinguish the two.
///
/// Because `fund_invoice` returns `Err(OracleDataStale)` and Soroban rolls back
/// every write/event of a call that returns `Err`, this event only *survives*
/// when emitted from a committed path — the permissionless
/// `check_oracle_verification` diagnostic entrypoint. The message is
/// `symbol!("oracle_stale_data_rejected")`.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct OracleDataStaleRejected {
    pub feed_type: OracleFeedType,
    pub token: Address,
    pub oracle: Address,
    pub data_timestamp: u32,
    pub age_ledgers: u64,
    pub max_age_ledgers: u64,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct TwapEnabledForFeed {
    pub feed_type: OracleFeedType,
    pub enabled: bool,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct TwapWindowUpdated {
    pub old_window: u64,
    pub new_window: u64,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct TwapInsufficientData {
    pub feed_type: OracleFeedType,
    pub token: Address,
    pub observations: u32,
    pub min_required: u32,
}


/// Emitted when a registered price source's reported price is rejected as
/// an outlier relative to the cross-source median (Issue #price-deviation).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PriceOutlierRejected {
    pub feed_type: OracleFeedType,
    pub token: Address,
    pub oracle: Address,
    pub reported_price: i128,
    pub median_price: i128,
    pub deviation_bps: u32,
}

/// Issue #1448: on-chain event for [`PriceOutlierRejected`]. Topics `("price_outlier_rejected", feed_type)`, data
/// the `PriceOutlierRejected` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["price_outlier_rejected"], data_format = "single-value")]
pub struct PriceOutlierRejectedEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: PriceOutlierRejected,
}

/// Emitted after `claim_default` attempts to compensate the claiming LP from
/// the configured insurance pool. `compensated` is `false` when the LP
/// wasn't enrolled, no pool is configured, or the pool call failed/was
/// unavailable (Issue #529).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InsuranceClaimAttempted {
    pub invoice_id: u64,
    pub lp: Address,
    pub compensated: bool,
    pub payout: i128,
}

/// Issue #1448: on-chain event for [`InsuranceClaimAttempted`]. Topics `("insurance_claim_attempted", invoice_id, lp)`, data
/// the `InsuranceClaimAttempted` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["insurance_claim_attempted"], data_format = "single-value")]
pub struct InsuranceClaimAttemptedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub lp: Address,
    pub data: InsuranceClaimAttempted,
}

/// Emitted when an enrolled LP's insurance `claim()` call fails (panic, error,
/// or incompatible pool) so operators can observe compensation failure
/// without the core default path reverting.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InsuranceCompensationFailed {
    pub invoice_id: u64,
    pub lp: Address,
    pub pool: Address,
}

/// Emitted when governance adds a token to the funding allowlist (Issue #19).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct TokenAdded {
    pub token: Address,
    /// Number of decimal places for this token (e.g. 6 for USDC, 7 for XLM).
    pub decimals: u32,
}

/// Issue #1448: on-chain event for [`TokenAdded`]. Topics `("token_added", token)`, data
/// the `TokenAdded` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["token_added"], data_format = "single-value")]
pub struct TokenAddedEvent {
    #[topic]
    pub token: Address,
    pub data: TokenAdded,
}

/// Issue #1069: an already-approved token's registered decimals were
/// corrected to match a value the admin re-validated against the token's
/// own `decimals()`. Distinct from `TokenAdded` — this does not approve a
/// new token, it corrects one that was already approved (most notably one
/// of `initialize`'s bootstrap tokens, which — see docs/token-safety.md
/// "Known limitations" — are set to a fixed value without ever being
/// checked against the token itself).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct TokenDecimalsCorrected {
    pub token: Address,
    pub old_decimals: u32,
    pub new_decimals: u32,
    pub updated_by: Address,
}

/// Issue #1072: a payout to a frozen recipient was escrowed instead of
/// transferred.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PayoutEscrowed {
    pub invoice_id: u64,
    pub recipient: Address,
    pub token: Address,
    pub amount: i128,
    /// Recipient's total pending balance for this token after the credit.
    pub total_pending: i128,
}

/// Issue #1072: an escrowed payout was released to its recipient.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PendingPayoutClaimed {
    pub recipient: Address,
    pub token: Address,
    pub amount: i128,
}

/// Emitted when governance removes a token from the funding allowlist (Issue #19).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct TokenRemoved {
    pub token: Address,
}

/// Issue #1448: on-chain event for [`TokenRemoved`]. Topics `("token_removed", token)`, data
/// the `TokenRemoved` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["token_removed"], data_format = "single-value")]
pub struct TokenRemovedEvent {
    #[topic]
    pub token: Address,
    pub data: TokenRemoved,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceSubmitted {
    pub invoice_id: u64,
    pub freelancer: Address,
    pub payer: Address,
    pub token: Address,
    pub amount: i128,
    pub due_date: u64,
    pub discount_rate: u32,
    pub referral_code: ReferralCode,
    pub status: InvoiceStatus,
    /// Ledger timestamp when the invoice was submitted.  Included so indexers
    /// can reconstruct the full invoice record from events alone.
    pub timestamp: u64,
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

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceUpdated {
    pub invoice_id: u64,
    pub freelancer: Address,
    pub payer: Address,
    pub token: Address,
    pub amount: i128,
    pub due_date: u64,
    pub discount_rate: u32,
    pub status: InvoiceStatus,
}

/// Issue #1448: on-chain event for [`InvoiceUpdated`]. Topics `("updated", invoice_id, freelancer, payer)`, data
/// the `InvoiceUpdated` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["updated"], data_format = "single-value")]
pub struct InvoiceUpdatedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub freelancer: Address,
    #[topic]
    pub payer: Address,
    pub data: InvoiceUpdated,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceFunded {
    pub invoice_id: u64,
    pub funder: Address,
    pub freelancer: Address,
    pub payer: Address,
    pub token: Address,
    pub fund_amount: i128,
    pub amount_funded: i128,
    pub invoice_amount: i128,
    pub due_date: u64,
    pub discount_rate: u32,
    pub funded_at: Option<u64>,
    pub status: InvoiceStatus,
    // NEW FIELDS
    pub lp: Address,
    pub effective_yield_bps: u32,
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`InvoiceFunded`]. Topics `("funded", invoice_id, lp)`, data
/// the `InvoiceFunded` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["funded"], data_format = "single-value")]
pub struct InvoiceFundedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub lp: Address,
    pub data: InvoiceFunded,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoicePaid {
    pub invoice_id: u64,
    pub payer: Address,
    pub lp: Address,
    pub freelancer: Address,
    pub token: Address,
    /// Full amount settled by payer
    pub amount_paid: i128,
    /// LP earnings = amount_paid - amount_funded
    pub lp_earned: i128,
    /// Total amount distributed to LP
    pub lp_payout: i128,
    /// Settlement ledger timestamp
    pub settlement_timestamp: u64,
    pub paid_on_time: bool,
    pub status: InvoiceStatus,
}

/// Issue #1448: on-chain event for [`InvoicePaid`]. Topics `("paid", invoice_id, payer, lp)`, data
/// the `InvoicePaid` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["paid"], data_format = "single-value")]
pub struct InvoicePaidEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub payer: Address,
    #[topic]
    pub lp: Address,
    pub data: InvoicePaid,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoicePartiallyPaid {
    pub invoice_id: u64,
    pub payer: Address,
    pub amount_paid_now: i128,
    pub total_amount_paid: i128,
    pub remaining_amount: i128,
}

/// Issue #1448: on-chain event for [`InvoicePartiallyPaid`]. Topics `("partially_paid", invoice_id, payer)`, data
/// the `InvoicePartiallyPaid` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["partially_paid"], data_format = "single-value")]
pub struct InvoicePartiallyPaidEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub payer: Address,
    pub data: InvoicePartiallyPaid,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ContractPaused {
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`ContractPaused`]. Topics `("paused")`, data
/// the `ContractPaused` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["paused"], data_format = "single-value")]
pub struct ContractPausedEvent {
    pub data: ContractPaused,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ContractUnpaused {
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`ContractUnpaused`]. Topics `("unpaused")`, data
/// the `ContractUnpaused` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["unpaused"], data_format = "single-value")]
pub struct ContractUnpausedEvent {
    pub data: ContractUnpaused,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceDefaulted {
    pub invoice_id: u64,
    pub funder: Address,
    pub freelancer: Address,
    pub payer: Address,
    pub token: Address,
    pub amount: i128,
    pub due_date: u64,
    pub defaulted_at: u64,
    pub discount_amount: i128,
    pub status: InvoiceStatus,
}

/// Issue #1448: on-chain event for [`InvoiceDefaulted`]. Topics `("defaulted", invoice_id, funder)`, data
/// the `InvoiceDefaulted` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["defaulted"], data_format = "single-value")]
pub struct InvoiceDefaultedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub funder: Address,
    pub data: InvoiceDefaulted,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceTransferred {
    pub invoice_id: u64,
    pub old_freelancer: Address,
    pub new_freelancer: Address,
    pub status: InvoiceStatus,
}

/// Issue #1448: on-chain event for [`InvoiceTransferred`]. Topics `("transferred", invoice_id)`, data
/// the `InvoiceTransferred` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["transferred"], data_format = "single-value")]
pub struct InvoiceTransferredEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: InvoiceTransferred,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceCancelled {
    pub invoice_id: u64,
    pub freelancer: Address,
    pub status: InvoiceStatus,
}

/// Issue #1448: on-chain event for [`InvoiceCancelled`]. Topics `("cancelled", invoice_id)`, data
/// the `InvoiceCancelled` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["cancelled"], data_format = "single-value")]
pub struct InvoiceCancelledEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: InvoiceCancelled,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct LPPositionTransferred {
    pub invoice_id: u64,
    pub old_lp: Address,
    pub new_lp: Address,
    pub status: InvoiceStatus,
}

/// Issue #1448: on-chain event for [`LPPositionTransferred`]. Topics `("lp_position_transferred", invoice_id)`, data
/// the `LPPositionTransferred` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["lp_position_transferred"], data_format = "single-value")]
pub struct LPPositionTransferredEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: LPPositionTransferred,
}

/// Emitted whenever the contract admin address is updated.
/// Provides a permanent on-chain audit trail for admin transitions.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct AdminChanged {
    pub old_admin: Address,
    pub new_admin: Address,
    /// Ledger timestamp of the change.
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`AdminChanged`]. Topics `("admin_changed")`, data
/// the `AdminChanged` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["admin_changed"], data_format = "single-value")]
pub struct AdminChangedEvent {
    pub data: AdminChanged,
}

/// Issue #1435: emitted by `propose_admin`. **Does not** change the admin —
/// control only moves when the pending address calls `accept_admin` (which
/// emits [`AdminChanged`]).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct AdminTransferProposed {
    /// The current admin that staged the proposal.
    pub proposed_by: Address,
    /// Address that must authorize `accept_admin` for the handoff to land.
    pub new_admin: Address,
    /// Ledger sequence after which the proposal can no longer be accepted.
    pub expires_at_ledger: u32,
    /// Ledger timestamp of the proposal.
    pub proposed_at: u64,
}

/// Issue #1448: on-chain event for [`AdminTransferProposed`]. Topics
/// `("admin_transfer_proposed")`, data the `AdminTransferProposed` value.
#[contractevent(topics = ["admin_transfer_proposed"], data_format = "single-value")]
pub struct AdminTransferProposedEvent {
    pub data: AdminTransferProposed,
}

/// Issue #1435: emitted by `cancel_admin_transfer` when the current admin
/// withdraws a pending handoff before it was accepted.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct AdminTransferCancelled {
    /// The admin that cancelled the proposal.
    pub cancelled_by: Address,
    /// Ledger timestamp of the cancellation.
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`AdminTransferCancelled`]. Topics
/// `("admin_transfer_cancelled")`, data the `AdminTransferCancelled` value.
#[contractevent(topics = ["admin_transfer_cancelled"], data_format = "single-value")]
pub struct AdminTransferCancelledEvent {
    pub data: AdminTransferCancelled,
}

/// Emitted whenever the dedicated protocol-fee recipient is changed
/// (Issue #1390). `old_recipient` is `None` the first time one is
/// configured — before that, fees were routed to Admin.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct FeeRecipientChanged {
    pub old_recipient: Option<Address>,
    pub new_recipient: Address,
    pub updated_by: Address,
    pub timestamp: u64,
}

/// Emitted whenever a governance-controlled numeric parameter changes.
///
/// The `param_name` topic is a stable audit identifier. Keep these strings
/// unique per parameter so off-chain indexers can reconstruct config history.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ParameterUpdated {
    pub param_name: Symbol,
    pub old_value: i128,
    pub new_value: i128,
    pub updated_by: Address,
}

/// Issue #1448: on-chain event for [`ParameterUpdated`]. Topics `("parameter_updated", param_name, updated_by)`, data
/// the `ParameterUpdated` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["parameter_updated"], data_format = "single-value")]
pub struct ParameterUpdatedEvent {
    #[topic]
    pub param_name: Symbol,
    #[topic]
    pub updated_by: Address,
    pub data: ParameterUpdated,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ContractUpgraded {
    pub admin: Address,
    pub new_wasm_hash: BytesN<32>,
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`ContractUpgraded`]. Topics `("upgraded", admin)`, data
/// the `ContractUpgraded` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["upgraded"], data_format = "single-value")]
pub struct ContractUpgradedEvent {
    #[topic]
    pub admin: Address,
    pub data: ContractUpgraded,
}

/// Emitted when the admin sets/changes the distribution contract address
/// (Issue #538: event emission completeness audit).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct DistributionContractUpdated {
    pub old_distribution_contract: Option<Address>,
    pub new_distribution_contract: Address,
    pub updated_by: Address,
}

/// Issue #1448: on-chain event for [`DistributionContractUpdated`]. Topics `("distribution_contract_updated", updated_by)`, data
/// the `DistributionContractUpdated` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["distribution_contract_updated"], data_format = "single-value")]
pub struct DistributionContractUpdatedEvent {
    #[topic]
    pub updated_by: Address,
    pub data: DistributionContractUpdated,
}

/// Emitted when the admin sets/changes the price oracle address
/// (Issue #538: event emission completeness audit).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PriceOracleUpdated {
    pub old_oracle: Option<Address>,
    pub new_oracle: Address,
    pub updated_by: Address,
}

/// Issue #1448: on-chain event for [`PriceOracleUpdated`]. Topics `("price_oracle_updated", updated_by)`, data
/// the `PriceOracleUpdated` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["price_oracle_updated"], data_format = "single-value")]
pub struct PriceOracleUpdatedEvent {
    #[topic]
    pub updated_by: Address,
    pub data: PriceOracleUpdated,
}

/// Emitted once, when the contract is initialised
/// (Issue #538: event emission completeness audit).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ContractInitialized {
    pub admin: Address,
    pub usdc_token: Address,
    pub eurc_token: Address,
    pub xlm_token: Address,
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`ContractInitialized`]. Topics `("initialized", admin)`, data
/// the `ContractInitialized` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["initialized"], data_format = "single-value")]
pub struct ContractInitializedEvent {
    #[topic]
    pub admin: Address,
    pub data: ContractInitialized,
}

// ── Issue #36: appeal_default events ──────────────────────────────────────────

/// Emitted when a payer files an appeal against an unfair default marking.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct DefaultAppealed {
    pub invoice_id: u64,
    pub payer: Address,
    /// SHA-256 hash of off-chain evidence provided by the payer.
    pub evidence_hash: BytesN<32>,
    pub appealed_at: u64,
}

/// Issue #1448: on-chain event for [`DefaultAppealed`]. Topics `("default_appealed", invoice_id, payer)`, data
/// the `DefaultAppealed` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["default_appealed"], data_format = "single-value")]
pub struct DefaultAppealedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub payer: Address,
    pub data: DefaultAppealed,
}

/// Emitted when governance resolves a payer's appeal.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct AppealResolved {
    pub invoice_id: u64,
    pub payer: Address,
    /// true = appeal upheld (default reversed); false = appeal rejected.
    pub upheld: bool,
    pub resolved_at: u64,
}

/// Issue #1448: on-chain event for [`AppealResolved`]. Topics `("appeal_resolved", invoice_id, payer)`, data
/// the `AppealResolved` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["appeal_resolved"], data_format = "single-value")]
pub struct AppealResolvedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub payer: Address,
    pub data: AppealResolved,
}

// ── Dispute events ──────────────────────────────────────────────────────────

/// Emitted when a payer disputes an invoice before settlement.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceDisputed {
    pub invoice_id: u64,
    pub payer: Address,
    /// SHA-256 hash of off-chain dispute evidence.
    pub reason_hash: BytesN<32>,
    pub disputed_at: u64,
}

/// Issue #1448: on-chain event for [`InvoiceDisputed`]. Topics `("disputed", invoice_id, payer)`, data
/// the `InvoiceDisputed` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["disputed"], data_format = "single-value")]
pub struct InvoiceDisputedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub payer: Address,
    pub data: InvoiceDisputed,
}

/// Emitted when governance resolves a dispute.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct DisputeResolved {
    pub invoice_id: u64,
    pub resolution_hash: BytesN<32>, // Optional hash of resolution details
    pub resolution: u32, // Ruling: 1 = Upheld (Payer right), 2 = Rejected (Freelancer right)
    pub resolved_at: u64,
}

/// Issue #1448: on-chain event for [`DisputeResolved`]. Topics `("dispute_resolved", invoice_id, resolution_hash)`, data
/// the `DisputeResolved` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["dispute_resolved"], data_format = "single-value")]
pub struct DisputeResolvedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub resolution_hash: BytesN<32>,
    pub data: DisputeResolved,
}

/// Emitted when a dispute resolution in favor of the payer refunds partial payments to the payer.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct DisputeUpheldPayerRefund {
    pub invoice_id: u64,
    pub payer: Address,
    pub amount: i128,
}

/// Issue #1448: on-chain event for [`DisputeUpheldPayerRefund`]. Topics `("dispute_upheld_payer_refund", invoice_id, payer)`, data
/// the `DisputeUpheldPayerRefund` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["dispute_upheld_payer_refund"], data_format = "single-value")]
pub struct DisputeUpheldPayerRefundEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub payer: Address,
    pub data: DisputeUpheldPayerRefund,
}

// ── Issue #34: LP priority queue events ───────────────────────────────────────

/// Emitted when an LP registers their intent to fund via the priority queue.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct FundRequested {
    pub invoice_id: u64,
    pub lp: Address,
    /// LP's reputation score at the time of registration.
    pub score: u32,
}

/// Issue #1448: on-chain event for [`FundRequested`]. Topics `("fund_requested", invoice_id, lp)`, data
/// the `FundRequested` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["fund_requested"], data_format = "single-value")]
pub struct FundRequestedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub lp: Address,
    pub data: FundRequested,
}

/// Emitted when the priority queue is resolved and a winning LP is selected.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct FundQueueResolved {
    pub invoice_id: u64,
    pub approved_lp: Address,
    /// Winning score that secured priority.
    pub score: u32,
}

/// Issue #1448: on-chain event for [`FundQueueResolved`]. Topics `("fund_queue_resolved", invoice_id, approved_lp)`, data
/// the `FundQueueResolved` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["fund_queue_resolved"], data_format = "single-value")]
pub struct FundQueueResolvedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub approved_lp: Address,
    pub data: FundQueueResolved,
}

/// Emitted whenever `resolve_fund_queue` is called, regardless of outcome.
/// `success=true` means a winner was selected; `success=false` means the
/// call was rejected (e.g. maturity delay not yet elapsed).
///
/// Useful for off-chain monitoring to detect MEV attempts and track queue
/// activity (Issue #MEV-1).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct FundQueueResolutionAttempted {
    pub invoice_id: u64,
    /// Ledger sequence at which the invoice's fund queue was opened
    /// (`0` when that record is missing). Despite the name this is *not* a
    /// caller address; the field name is kept for wire compatibility.
    pub caller_ledger: u32,
    /// Ledger sequence when the attempt was made.
    pub attempted_at_ledger: u32,
    /// Whether the resolution succeeded.
    pub success: bool,
}

/// Issue #1448: on-chain event for [`FundQueueResolutionAttempted`]. Topics `("queue_resolve_attempt", invoice_id)`, data
/// the `FundQueueResolutionAttempted` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["queue_resolve_attempt"], data_format = "single-value")]
pub struct QueueResolutionAttemptedEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: FundQueueResolutionAttempted,
}

/// Emitted by `recover_fund_queue` (Issues #1020/#1021). `evicted_lp` is the
/// stalled approved LP removed from the queue (if any); `purged` is true when
/// the invoice was no longer fundable and all queue state was deleted rather
/// than reopened for the remaining `remaining_lps`.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct FundQueueRecovered {
    pub invoice_id: u64,
    pub evicted_lp: Option<Address>,
    pub remaining_lps: u32,
    pub purged: bool,
}

/// Issue #1092: emitted by `resolve_fund_queue` only when more than one LP
/// was tied at the top score and the winner was drawn by `env.prng()`.
/// Lets off-chain monitors measure tie frequency and per-LP tie-win rates
/// (see docs/formal-verification-cross-contract.md, assumption Q-A3).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct FundQueueTieBroken {
    pub invoice_id: u64,
    /// Number of entries tied at the top score (always >= 2).
    pub tied_count: u32,
    /// Index of the winner within the queue.
    pub winner_index: u32,
    pub approved_lp: Address,
}

/// Issue #1091: emitted when a full fund queue admits a strictly
/// higher-scored LP and displaces its lowest-scored entry.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct FundQueueEntryDisplaced {
    pub invoice_id: u64,
    pub displaced_lp: Address,
    pub displaced_score: u32,
    pub new_lp: Address,
    pub new_score: u32,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceExpired {
    pub invoice_id: u64,
    pub freelancer: Address,
    pub status: InvoiceStatus,
}

/// Issue #1448: on-chain event for [`InvoiceExpired`]. Topics `("expired", invoice_id)`, data
/// the `InvoiceExpired` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["expired"], data_format = "single-value")]
pub struct InvoiceExpiredEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: InvoiceExpired,
}

/// Issue #1431: emitted by `expire_invoice` when a past-due
/// `PartiallyFunded` invoice is expired and its partial funders refunded.
/// Always followed by `InvoiceExpired` for the same invoice in the same
/// invocation.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PartialFundingExpired {
    pub invoice_id: u64,
    pub freelancer: Address,
    pub token: Address,
    /// `amount_funded` at expiry (face value of the partial tranches).
    pub amount_funded: i128,
    /// Sum of what was paid or escrowed back to the funders; equals what they
    /// transferred in.
    pub refunded_total: i128,
    pub funder_count: u32,
}

/// Issue #1431: on-chain event for [`PartialFundingExpired`]. Topics
/// `("partial_expired", invoice_id)`.
#[contractevent(topics = ["partial_expired"], data_format = "single-value")]
pub struct PartialFundingExpiredEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: PartialFundingExpired,
}

/// Emitted by `mark_paid` on full settlement with the payer-score change the
/// late-settlement rule applied (Issue #1445). Emitted even when the score is
/// unchanged (late within the grace period), so indexers always see why.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct PayerSettlementScored {
    pub invoice_id: u64,
    pub payer: Address,
    /// `timestamp <= due_date`.
    pub paid_on_time: bool,
    /// Seconds past `due_date` at settlement (`0` when on time).
    pub seconds_late: u64,
    /// `+1` on time, `0` late within grace, `-penalty` beyond grace.
    pub score_delta: i32,
    pub old_score: u32,
    pub new_score: u32,
    /// Payer's late-settlement count after this settlement.
    pub invoices_paid_late: u32,
}

/// Emitted when an address's reputation score or counters are updated (Issue #32).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ReputationUpdated {
    pub address: Address,
    pub old_score: u32,
    pub new_score: u32,
    pub invoices_submitted: u32,
    pub invoices_paid: u32,
    pub invoices_defaulted: u32,
}

/// Issue #1448: on-chain event for [`ReputationUpdated`]. Topics `("reputation_updated", address)`, data
/// the `ReputationUpdated` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["reputation_updated"], data_format = "single-value")]
pub struct ReputationUpdatedEvent {
    #[topic]
    pub address: Address,
    pub data: ReputationUpdated,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceTokenChanged {
    pub invoice_id: u64,
    pub old_token: Address,
    pub new_token: Address,
}

/// Issue #1448: on-chain event for [`InvoiceTokenChanged`]. Topics `("token_changed", invoice_id)`, data
/// the `InvoiceTokenChanged` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["token_changed"], data_format = "single-value")]
pub struct InvoiceTokenChangedEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: InvoiceTokenChanged,
}

// ── Invoice NFT lifecycle events (nft.rs) ─────────────────────────────────────

/// Emitted when an invoice NFT is minted (invoice submitted).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceNftMinted {
    pub invoice_id: u64,
    pub owner: Address,
    pub amount: i128,
    pub due_date: u32,
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`InvoiceNftMinted`]. Topics `("invoice_nft_minted", invoice_id, owner)`, data
/// the `InvoiceNftMinted` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["invoice_nft_minted"], data_format = "single-value")]
pub struct InvoiceNftMintedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub owner: Address,
    pub data: InvoiceNftMinted,
}

/// Emitted when an invoice NFT is transferred (e.g. freelancer → LP on funding).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceNftTransferred {
    pub invoice_id: u64,
    pub from: Address,
    pub to: Address,
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`InvoiceNftTransferred`]. Topics `("invoice_nft_transferred", invoice_id, from, to)`, data
/// the `InvoiceNftTransferred` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["invoice_nft_transferred"], data_format = "single-value")]
pub struct InvoiceNftTransferredEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub from: Address,
    #[topic]
    pub to: Address,
    pub data: InvoiceNftTransferred,
}

/// Emitted when an invoice NFT is burned (invoice marked paid).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct InvoiceNftBurned {
    pub invoice_id: u64,
    pub owner: Address,
    pub timestamp: u64,
}

/// Issue #1448: on-chain event for [`InvoiceNftBurned`]. Topics `("invoice_nft_burned", invoice_id, owner)`, data
/// the `InvoiceNftBurned` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["invoice_nft_burned"], data_format = "single-value")]
pub struct InvoiceNftBurnedEvent {
    #[topic]
    pub invoice_id: u64,
    #[topic]
    pub owner: Address,
    pub data: InvoiceNftBurned,
}

// ── Issue #1448: scalar-payload events ─────────────────────────────────

/// `migrate` moved storage to a newer schema version. Topics
/// `("migrated")`, data `(from_version, to_version, timestamp)`, matching
/// the pre-`#[contractevent]` tuple.
#[contractevent(topics = ["migrated"], data_format = "vec")]
pub struct StorageMigrated {
    pub from_version: u32,
    pub to_version: u32,
    pub timestamp: u64,
}

/// Fee tiers replaced. Topics `("fee_tiers_updated", admin)`, data the
/// number of tiers.
#[contractevent(topics = ["fee_tiers_updated"], data_format = "single-value")]
pub struct FeeTiersUpdated {
    #[topic]
    pub admin: Address,
    pub tier_count: u32,
}

// ── Issue #1083: Rollback rehearsal events ────────────────────────────────────

/// The outcome of a `rehearse_rollback()` call.
///
/// Returned by `rehearse_rollback()` and included in the
/// `RollbackRehearsalCompleted` event so off-chain monitors can assess
/// rollback readiness without replaying the full storage scan.
///
/// # Fields
///
/// * `invoices_checked`   — total number of invoice IDs sampled
///   (capped at `ROLLBACK_SAMPLE_SIZE`).
/// * `split_format_count` — invoices stored as `InvoiceCore` + `InvoiceMetadata`
///   (new format, both halves present).
/// * `legacy_format_count`— invoices stored as monolithic `Invoice` key
///   (old format, fully rollback-safe by itself).
/// * `orphaned_count`     — invoices with only one half of the split format
///   (either `InvoiceCore` without `InvoiceMetadata`, or vice versa).
///   **Any non-zero value means rollback is unsafe.**
/// * `rollback_safe`      — `true` iff `orphaned_count == 0` AND every
///   checked invoice satisfies at least one of the two safe invariants.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct RollbackRehearsalReport {
    pub invoices_checked: u32,
    pub split_format_count: u32,
    pub legacy_format_count: u32,
    pub orphaned_count: u32,
    pub rollback_safe: bool,
}

/// Emitted by `rehearse_rollback()` when the rollback safety scan completes.
///
/// The `rollback_safe` field mirrors `RollbackRehearsalReport::rollback_safe`
/// and is surfaced as a top-level event field so indexers can filter on it
/// without deserializing the full report body.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct RollbackRehearsalCompleted {
    pub admin: Address,
    pub report: RollbackRehearsalReport,
    pub timestamp: u64,
}

// ----------------------------------------------------------------
// Issue #1031: Equal-score manipulation economics simulation
// ----------------------------------------------------------------

/// Emitted by `simulate_equal_score_attack()`.
///
/// Describes the economic cost–benefit breakdown of an equal-score
/// queue manipulation attempt. Off-chain analytics and dashboards can
/// consume this event to monitor whether the configured `tie_score_margin`
/// is producing an adequate deterrent.
///
/// # Fields
/// * `attacker_score`     — score the simulated attacker starts with
/// * `defender_score`     — score of the legitimate LP being challenged
/// * `n_attackers`        — number of colluding attacker accounts in the simulation
/// * `invoices_to_tie`    — funded invoices needed to reach `defender_score`
///                          (0 when `attacker_score >= defender_score`)
/// * `invoices_to_beat`   — funded invoices needed to outscore `defender_score`
///                          by at least 1 (including any active `tie_score_margin`)
/// * `tie_win_probability_pct` — expected win rate at `defender_score` with
///                          `n_attackers` colluding (0 when margin prevents joining)
/// * `tie_score_margin`   — active margin at simulation time
/// * `attacker_can_join`  — `true` iff the attacker score satisfies the margin
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct EqualScoreManipulationSimulated {
    pub attacker_score: u32,
    pub defender_score: u32,
    pub n_attackers: u32,
    pub invoices_to_tie: u32,
    pub invoices_to_beat: u32,
    pub tie_win_probability_pct: u32,
    pub tie_score_margin: u32,
    pub attacker_can_join: bool,
}

/// Emitted by `set_queue_tie_score_margin()` when an admin updates the margin.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct QueueTieScoreMarginUpdated {
    pub old_margin: u32,
    pub new_margin: u32,
    pub updated_by: Address,
}

// ── Issue #1165: invoice evidence commitment + verification events ────────────

/// Emitted when a freelancer attaches a versioned content commitment to an
/// invoice. `digest` is a SHA-256 commitment only — never the document or any
/// PII. Topic: `symbol!("evidence_submitted")`.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceSubmitted {
    pub invoice_id: u64,
    pub submitter: Address,
    /// Commitment scheme version the digest is encoded under.
    pub version: u32,
    pub digest: BytesN<32>,
    pub submitted_at: u64,
}

/// Emitted when an authorized verifier marks an invoice's evidence verified.
/// Topic: `symbol!("evidence_verified")`.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceVerified {
    pub invoice_id: u64,
    pub verifier: Address,
    pub version: u32,
    pub digest: BytesN<32>,
    pub verified_at: u64,
}

/// Emitted when an authorized verifier rejects an invoice's evidence.
/// Topic: `symbol!("evidence_rejected")`.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceRejected {
    pub invoice_id: u64,
    pub verifier: Address,
    pub version: u32,
    pub digest: BytesN<32>,
    pub rejected_at: u64,
}

/// Issue #1448: on-chain event for [`FeeRecipientChanged`], published under the
/// `"fee_recipient_changed"` topic.
#[contractevent(topics = ["fee_recipient_changed"], data_format = "single-value")]
pub struct FeeRecipientChangedEvent {
    pub data: FeeRecipientChanged,
}

/// Issue #1448: on-chain event for [`TokenDecimalsCorrected`], published under the
/// `"token_decimals_corrected"` topic.
#[contractevent(topics = ["token_decimals_corrected"], data_format = "single-value")]
pub struct TokenDecimalsCorrectedEvent {
    #[topic]
    pub token: Address,
    pub data: TokenDecimalsCorrected,
}

/// Issue #1448: on-chain event for [`RollbackRehearsalCompleted`], published under the
/// `"rollback_rehearsal"` topic.
#[contractevent(topics = ["rollback_rehearsal"], data_format = "single-value")]
pub struct RollbackRehearsalCompletedEvent {
    #[topic]
    pub admin: Address,
    pub data: RollbackRehearsalCompleted,
}

/// Issue #1448: on-chain event for [`FundQueueEntryDisplaced`], published under the
/// `"fund_queue_displaced"` topic.
#[contractevent(topics = ["fund_queue_displaced"], data_format = "single-value")]
pub struct FundQueueEntryDisplacedEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: FundQueueEntryDisplaced,
}

/// Issue #1448: on-chain event for [`FundQueueTieBroken`], published under the
/// `"fund_queue_tie_broken"` topic.
#[contractevent(topics = ["fund_queue_tie_broken"], data_format = "single-value")]
pub struct FundQueueTieBrokenEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: FundQueueTieBroken,
}

/// Issue #1448: on-chain event for [`FundQueueRecovered`], published under the
/// `"fund_queue_recovered"` topic.
#[contractevent(topics = ["fund_queue_recovered"], data_format = "single-value")]
pub struct FundQueueRecoveredEvent {
    #[topic]
    pub invoice_id: u64,
    pub data: FundQueueRecovered,
}

/// Issue #1448: on-chain event for [`OracleCircuitRecovered`], published under the
/// `"oracle_circuit_recovered"` topic.
#[contractevent(topics = ["oracle_circuit_recovered"], data_format = "single-value")]
pub struct OracleCircuitRecoveredEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: OracleCircuitRecovered,
}

/// Issue #1448: on-chain event for [`IdentityOracleAdded`], published under the
/// `"identity_oracle_added"` topic.
#[contractevent(topics = ["identity_oracle_added"], data_format = "single-value")]
pub struct IdentityOracleAddedEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: IdentityOracleAdded,
}

/// Issue #1448: on-chain event for [`IdentityOracleRemoved`], published under the
/// `"identity_oracle_removed"` topic.
#[contractevent(topics = ["identity_oracle_removed"], data_format = "single-value")]
pub struct IdentityOracleRemovedEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: IdentityOracleRemoved,
}

/// Issue #1448: on-chain event for [`OracleFeederDisagreement`], published under the
/// `"oracle_feeder_disagreement"` topic.
#[contractevent(topics = ["oracle_feeder_disagreement"], data_format = "single-value")]
pub struct OracleFeederDisagreementEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: OracleFeederDisagreement,
}

/// Issue #1448: on-chain event for [`OracleDataStaleRejected`], published under the
/// `"oracle_stale_data_rejected"` topic.
#[contractevent(topics = ["oracle_stale_data_rejected"], data_format = "single-value")]
pub struct OracleDataStaleRejectedEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: OracleDataStaleRejected,
}

/// Issue #1448: on-chain event for [`TwapEnabledForFeed`], published under the
/// `"twap_enabled"` topic.
#[contractevent(topics = ["twap_enabled"], data_format = "single-value")]
pub struct TwapEnabledForFeedEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: TwapEnabledForFeed,
}

/// Issue #1448: on-chain event for [`TwapWindowUpdated`], published under the
/// `"twap_window_updated"` topic.
#[contractevent(topics = ["twap_window_updated"], data_format = "single-value")]
pub struct TwapWindowUpdatedEvent {
    pub data: TwapWindowUpdated,
}

/// Issue #1448: on-chain event for [`TwapInsufficientData`], published under the
/// `"twap_insufficient_data"` topic.
#[contractevent(topics = ["twap_insufficient_data"], data_format = "single-value")]
pub struct TwapInsufficientDataEvent {
    #[topic]
    pub feed_type: OracleFeedType,
    pub data: TwapInsufficientData,
}

/// Issue #1448: on-chain event for [`PayoutEscrowed`], published under the
/// `"payout_escrowed"` topic.
#[contractevent(topics = ["payout_escrowed"], data_format = "single-value")]
pub struct PayoutEscrowedEvent {
    #[topic]
    pub recipient: Address,
    #[topic]
    pub token: Address,
    pub data: PayoutEscrowed,
}

/// Issue #1448: on-chain event for [`PendingPayoutClaimed`], published under the
/// `"pending_payout_claimed"` topic.
#[contractevent(topics = ["pending_payout_claimed"], data_format = "single-value")]
pub struct PendingPayoutClaimedEvent {
    #[topic]
    pub recipient: Address,
    #[topic]
    pub token: Address,
    pub data: PendingPayoutClaimed,
}
