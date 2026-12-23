pub const MAX_DISCOUNT_RATE: u32 = 5000;
/// Issue #1160: upper bound on any configured protocol fee rate (flat, tiered
/// or multisig). `mark_paid` pays `amount * rate / 10_000` to the fee
/// recipient out of the contract's pooled balance, so a rate above 100% would
/// pay out more than the settling invoice brought in. This is the accounting
/// ceiling, not a policy target; governance may choose a far lower rate.
pub const MAX_PROTOCOL_FEE_BPS: u32 = 10_000;
pub const DEFAULT_PAYER_SCORE: u32 = 50;
pub const DEFAULT_LP_SCORE: u32 = 50;
/// Reputation points deducted from a payer when one of their invoices
/// defaults (Issue #1434). An upheld appeal adds back exactly the delta
/// that was actually applied, which is `min(DEFAULT_PENALTY_SCORE,
/// pre_default_score)` once the score floors at 0.
pub const DEFAULT_PENALTY_SCORE: u32 = 5;
pub const TOP_PAYERS_CAPACITY: u32 = 50;
pub const CONTRACT_VERSION: &str = "1.0.0";
/// Issue #539: Current storage schema version. Bump this whenever the
/// persistent/instance storage layout changes so that `migrate()` can
/// detect and apply incremental upgrades.
pub const CURRENT_STORAGE_VERSION: u32 = 3;

/// Issue #1385: interface version of the distribution contract that this ILN
/// build understands. `set_distribution_contract` queries the candidate's
/// `interface_version` via a raw cross-contract invoke and rejects any
/// address that reports a different value (or none at all) BEFORE the address
/// is stored, leaving a previously configured dependency untouched.
///
/// MUST stay in sync with `iln_distribution::DISTRIBUTION_INTERFACE_VERSION`.
pub const SUPPORTED_DISTRIBUTION_INTERFACE_VERSION: u32 = 1;

// ----------------------------------------------------------------
// Rate Limiting Defaults (Issue #541)
// ----------------------------------------------------------------

/// Default minimum delay between sensitive admin operations in ledgers.
/// At ~5 seconds per ledger, 120 ledgers ≈ 10 minutes.
pub const DEFAULT_RATE_LIMIT_LEDGERS: u64 = 120;

/// Rate limit cooldown for `set_admin` — 1 hour (720 ledgers at 5s).
///
/// Also applies to `propose_admin` (Issue #1435): both entry points share
/// this cooldown bucket so the deprecated `set_admin` alias cannot be used
/// to sidestep the rate limit.
pub const ADMIN_CHANGE_COOLDOWN_LEDGERS: u64 = 720;

/// Issue #1435: how long a `propose_admin` proposal remains acceptable, in
/// ledgers. 120_960 ledgers ≈ 7 days at ~5 s/ledger — long enough for a
/// governance contract to be deployed and accept, short enough that a stale
/// proposal cannot be accepted months later.
pub const ADMIN_TRANSFER_EXPIRY_LEDGERS: u32 = 120_960;

/// Rate limit cooldown for `upgrade` — 2 hours (1440 ledgers at 5s).
pub const UPGRADE_COOLDOWN_LEDGERS: u64 = 1440;

/// Rate limit cooldown for economic parameters — 30 minutes (360 ledgers).
pub const ECONOMIC_PARAM_COOLDOWN_LEDGERS: u64 = 360;

// ----------------------------------------------------------------
// Reputation Decay Bounds (Issue #601)
// ----------------------------------------------------------------

/// Maximum number of decay periods `get_payer_score` will iterate before
/// short-circuiting the score to zero. See invoice.rs for full rationale.
pub const MAX_REPUTATION_DECAY_PERIODS: u64 = 1000;

// ----------------------------------------------------------------
// Late Settlement Scoring (Issue #1445)
// ----------------------------------------------------------------

/// Default grace period after `due_date` during which a full settlement earns
/// no payer-score change (instead of the on-time +1): 7 days.
pub const DEFAULT_LATE_GRACE_PERIOD_SECS: u64 = 7 * 24 * 60 * 60;

/// Upper bound for the governance-configurable grace period: 90 days.
pub const MAX_LATE_GRACE_PERIOD_SECS: u64 = 90 * 24 * 60 * 60;

/// Default payer-score penalty for a settlement past the grace period.
pub const DEFAULT_LATE_PENALTY_POINTS: u32 = 1;

/// Upper bound for the late penalty: the `claim_default` payer penalty (5),
/// so even an extreme setting never punishes a payer who did settle more
/// harshly than one who defaulted.
pub const MAX_LATE_PENALTY_POINTS: u32 = 5;

/// Minimum number of ledgers that must elapse between the first LP joining the
/// fund queue and `resolve_fund_queue` being callable.  At ~5 s per ledger,
/// 120 ledgers ≈ 10 minutes, giving other LPs a fair window to join.
///
/// Prevents MEV / front-running: an attacker who observes a high-reputation LP
/// joining the queue can no longer immediately resolve the queue in the same
/// block to lock-out competing LPs (Issue #MEV-1).
pub const QUEUE_DELAY_LEDGERS: u32 = 120;

/// Issue #1022: hard cap on LPs per invoice fund queue. Bounds the persistent
/// `FundQueue` entry and the O(n) scans in `join_fund_queue` /
/// `resolve_fund_queue` regardless of how long the queue sits open.
pub const MAX_FUND_QUEUE_LEN: u32 = 50;

/// Issue #1020: ledgers an approved LP has, after `resolve_fund_queue`, to
/// fund before anyone may call `recover_fund_queue` to evict them (~1 hour).
pub const QUEUE_RESOLUTION_TTL_LEDGERS: u32 = 720;

/// Issue #1020: when the invoice is due within this many seconds, the
/// recovery grace period shortens from `QUEUE_RESOLUTION_TTL_LEDGERS` to
/// `QUEUE_DELAY_LEDGERS` so a stalled winner cannot run out the clock.
pub const NEAR_EXPIRY_WINDOW_SECS: u64 = 60 * 60 * 24;

/// Issue #1091: TTL policy for the fund-queue keys (`FundQueue`,
/// `FundQueueOpenedAt`, `QueueResolution`). Matches the invoice's own
/// `extend_ttl(1_000_000, 2_000_000)` in `storage::save_invoice` so the
/// queue cannot be archived while the invoice it gates is still live.
pub const FUND_QUEUE_TTL_THRESHOLD: u32 = 1_000_000;
pub const FUND_QUEUE_TTL_EXTEND_TO: u32 = 2_000_000;

/// Issue #1082: minimum remaining TTL (in ledgers) that every live persistent
/// storage entry must have before an upgrade is permitted.  At ~5 s per
/// ledger, 500_000 ledgers ≈ 29 days — long enough to safely complete a
/// migration without any data expiring mid-flight.
///
/// The pre-upgrade guard samples `InvoiceCore` / `InvoiceMetadata` for the
/// most-recent `TTL_UPGRADE_SAMPLE_SIZE` invoices plus every live
/// `FundQueue` / `FundQueueOpenedAt` / `QueueResolution` entry it can find
/// in that same range. If *any* sampled entry's remaining TTL falls below
/// this threshold the upgrade is rejected fail-closed, forcing the admin to
/// refresh TTLs before retrying.
pub const TTL_MIN_LEDGERS_BEFORE_UPGRADE: u32 = 500_000;

/// Issue #1064: maximum number of price sources that may be registered for a
/// single `OracleFeedType`.
///
/// `add_price_source` appended to a per-feed `Vec` with no upper bound, and
/// `get_verified_price` iterates that whole vector on every price read,
/// emitting one `PriceOutlierRejected` event *per* source that deviates past
/// the configured threshold. An unbounded source list therefore makes the
/// number of events a single `get_verified_price` invocation can emit — and
/// the storage/CPU cost of the iteration — unbounded, so governance (or a
/// compromised admin key) could grow a feed until a price read exceeds
/// Soroban's per-transaction resource limits and the price path fails for
/// every token on that feed.
///
/// Capping the list bounds the worst-case event fan-out and loop cost of a
/// price read to a fixed, measurable maximum. Deviation checking only needs a
/// handful of independent sources to establish a median, so the cap is set
/// well above any realistic quorum.
pub const MAX_PRICE_SOURCES_PER_FEED: u32 = 20;

/// Issue #1047: maximum number of Identity oracles that may be registered for
/// a single `OracleFeedType`'s multi-oracle quorum list.
///
/// `add_identity_oracle` appends to a per-feed `Vec` and `fund_invoice`'s
/// oracle-gated path iterates that whole vector on every funding call,
/// querying each registered oracle cross-contract. An unbounded list would
/// make the per-invocation cost of the funding gate — and the number of
/// `OracleFeederDisagreement` events a single call can emit — unbounded, so
/// governance (or a compromised admin key) could grow a feed until funding
/// exceeds Soroban's per-transaction resource limits and the payer-verified
/// path fails for every token on that feed.
///
/// Capping the list bounds the worst-case loop cost and event fan-out to a
/// fixed, measurable maximum. An N-of-M quorum needs only a handful of
/// independent feeders to establish agreement, so the cap mirrors
/// [`MAX_PRICE_SOURCES_PER_FEED`] and sits well above any realistic quorum.
pub const MAX_IDENTITY_ORACLES_PER_FEED: u32 = 20;

/// Issue #1061: maximum number of fee tiers that `update_fee_tiers` may store.
///
/// `update_fee_tiers` wrote an arbitrary-length `Vec<(i128, u32)>` into
/// `StorageKey::FeeTiers`, and `effective_fee_rate` walks the *whole* vector on
/// every settlement (`mark_paid`) to find the applicable bracket. An unbounded
/// tier list therefore makes the per-invocation cost of an unrelated entry
/// point — settlement — unbounded: governance (or a compromised admin key)
/// could grow the list until `mark_paid` exceeds Soroban's per-transaction
/// resource limits and the settlement path fails for *every* invoice.
///
/// Rejecting a configuration larger than this cap keeps the settlement
/// tier-walk within a fixed, measurable budget. A piecewise fee schedule needs
/// only a handful of brackets, so the cap sits well above any realistic
/// configuration while mirroring the other per-entity list caps
/// ([`MAX_PRICE_SOURCES_PER_FEED`], [`MAX_IDENTITY_ORACLES_PER_FEED`]).
pub const MAX_FEE_TIERS: u32 = 20;

/// Issue #1082: number of the most-recent invoice IDs to sample during the
/// pre-upgrade TTL check.  Bounded to cap the resource cost of the check;
/// the most-recently-written invoices are the most likely to still be
/// active.
pub const TTL_UPGRADE_SAMPLE_SIZE: u64 = 50;

/// Issue #1083: number of the most-recent invoice IDs sampled during a
/// rollback rehearsal.  Mirrors `TTL_UPGRADE_SAMPLE_SIZE` — the same
/// population that was TTL-checked before the upgrade is also checked for
/// storage-completeness before a rollback.  Bounded to keep the check
/// within per-transaction resource limits.
pub const ROLLBACK_SAMPLE_SIZE: u64 = 50;

/// Persistent-entry TTL threshold (ledgers) for the fund queue, its
/// `FundQueueOpenedAt` marker and the `QueueResolution` record: whenever one
/// is written or read and its remaining TTL is at or below this value, it is
/// bumped. Matches the invoice entries (`save_invoice`) so a queue entry can
/// never expire before the invoice it belongs to.
pub const QUEUE_TTL_THRESHOLD_LEDGERS: u32 = 1_000_000;

/// Persistent-entry TTL (ledgers) the queue entries are extended to.
pub const QUEUE_TTL_EXTEND_TO_LEDGERS: u32 = 2_000_000;

/// Issue #1356: maximum number of ids `get_invoices_batch` accepts in one
/// call. Matches the pagination page-size cap used elsewhere
/// (`list_invoices_by_lp`/`list_invoices_by_submitter`) — a read is cheaper
/// than `submit_invoices_batch`'s write cap of 10, but still bounded so a
/// caller cannot force an unbounded scan.
pub const MAX_BATCH_READ_INVOICES: u32 = 50;
