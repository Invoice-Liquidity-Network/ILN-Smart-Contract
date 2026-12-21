//! Authoritative LP reputation input for premium discounts (ADR-015, Issue #1442).
//!
//! Declares the one method the pool needs from `invoice_liquidity`, with the
//! exact ILN signature, so the cross-contract result is decoded as the type
//! ILN actually returns. Depending on the `invoice_liquidity` crate directly
//! is not possible: it already depends on this crate.

use soroban_sdk::{contractclient, Address, Env};

/// Neutral LP score (`invoice_liquidity::constants::DEFAULT_LP_SCORE`).
/// Scores at or below it earn no premium discount.
pub const NEUTRAL_LP_SCORE: u32 = 50;

/// Upper bound of the ILN LP score domain.
pub const MAX_LP_SCORE: u32 = 100;

#[contractclient(name = "LpReputationSourceClient")]
pub trait LpReputationSource {
    /// `invoice_liquidity::lp_score`: settlement-backed LP reputation in
    /// `0..=100`, `50` for LPs with no history.
    fn lp_score(env: Env, lp: Address) -> u32;
}

/// Map an LP score to a premium-discount percentage in `0..=100`.
///
/// The score is clamped to `[0, MAX_LP_SCORE]` first, then
/// `discount_pct = (score − NEUTRAL_LP_SCORE) × 2`, floored at 0.
pub fn discount_pct_for_score(score: u32) -> u32 {
    score
        .min(MAX_LP_SCORE)
        .saturating_sub(NEUTRAL_LP_SCORE)
        .saturating_mul(100)
        / (MAX_LP_SCORE - NEUTRAL_LP_SCORE)
}
