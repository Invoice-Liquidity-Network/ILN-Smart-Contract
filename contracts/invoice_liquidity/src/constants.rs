pub const MAX_DISCOUNT_RATE: u32 = 5000;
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
pub const CURRENT_STORAGE_VERSION: u32 = 2;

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

/// Minimum number of ledgers that must elapse between the first LP joining the
/// fund queue and `resolve_fund_queue` being callable.  At ~5 s per ledger,
/// 120 ledgers ≈ 10 minutes, giving other LPs a fair window to join.
///
/// Prevents MEV / front-running: an attacker who observes a high-reputation LP
/// joining the queue can no longer immediately resolve the queue in the same
/// block to lock-out competing LPs (Issue #MEV-1).
pub const QUEUE_DELAY_LEDGERS: u32 = 120;
