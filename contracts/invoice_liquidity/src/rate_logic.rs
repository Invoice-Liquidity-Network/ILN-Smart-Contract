#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum RateError {
    ArithmeticUnderflow,
    ArithmeticOverflow,
}

pub fn calculate_effective_rate(
    base_rate_bps: u32,
    reputation_score: u8,
    high_rep_threshold: u8,
    bonus_bps: u32,
    min_discount_rate_bps: u32,
) -> Result<u32, RateError> {
    if reputation_score >= high_rep_threshold {
        let reduced_rate = base_rate_bps.saturating_sub(bonus_bps);
        let effective_rate = core::cmp::max(reduced_rate, min_discount_rate_bps);
        Ok(effective_rate)
    } else {
        let effective_rate = core::cmp::max(base_rate_bps, min_discount_rate_bps);
        Ok(effective_rate)
    }
}

/// Seconds in a 365-day year, the day-count basis for annualized yields.
pub const SECONDS_PER_YEAR: u64 = 365 * 24 * 60 * 60;

/// Basis-point denominator (100% = 10_000 bps).
const BPS_DENOMINATOR: i128 = 10_000;

/// Simple annualized return (APR, no compounding) on the LP's cost, in bps
/// (Issue #1441). Reported as `InvoiceFunded.effective_yield_bps`.
///
/// The LP pays `amount − discount` and receives `amount` at the due date:
///
/// ```text
/// yield_bps = discount / (amount − discount) × SECONDS_PER_YEAR / seconds_to_due × 10_000
///           = discount_rate_bps × 10_000 × SECONDS_PER_YEAR
///             / ((10_000 − discount_rate_bps) × seconds_to_due)
/// ```
///
/// The ratio depends only on the discount rate, so the invoice amount drops
/// out. The result is floored to whole bps and computed in `i128` with
/// checked math. It saturates to `u32::MAX` when:
/// - `seconds_to_due == 0` (funded on or after the due date; the annualized
///   return is unbounded), or
/// - `discount_rate_bps >= 10_000` (the LP's cost is zero or negative), or
/// - the true value exceeds `u32::MAX`.
///
/// A `discount_rate_bps` of `0` yields `0`.
pub fn annualized_yield_bps(discount_rate_bps: u32, seconds_to_due: u64) -> u32 {
    if discount_rate_bps == 0 {
        return 0;
    }
    let rate = i128::from(discount_rate_bps);
    let cost_bps = BPS_DENOMINATOR - rate;
    if seconds_to_due == 0 || cost_bps <= 0 {
        return u32::MAX;
    }

    let numerator = rate
        .checked_mul(BPS_DENOMINATOR)
        .and_then(|v| v.checked_mul(i128::from(SECONDS_PER_YEAR)));
    let denominator = cost_bps.checked_mul(i128::from(seconds_to_due));

    match (numerator, denominator) {
        (Some(n), Some(d)) => n
            .checked_div(d)
            .and_then(|q| u32::try_from(q).ok())
            .unwrap_or(u32::MAX),
        _ => u32::MAX,
    }
}
