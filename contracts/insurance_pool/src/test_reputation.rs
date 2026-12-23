#![cfg(test)]

//! ADR-015 / Issue #1442: premium discount from authoritative LP reputation.
//!
//! The cross-contract test against the real `invoice_liquidity` contract
//! lives in `contracts/tests/insurance_reputation_integration.rs`. These
//! tests cover the pool side: config validation, score clamping and
//! fail-closed lookups.

use super::*;
use crate::reputation_source::discount_pct_for_score;
use soroban_sdk::{contract, contractimpl, testutils::Address as _, testutils::Events as _};

/// Answers `lp_score` with whatever score was stored, or panics when told
/// to, which simulates a source that breaks after configuration.
#[contract]
struct ScoreSource;

#[contracttype]
enum ScoreKey {
    Score,
    Broken,
}

#[contractimpl]
impl ScoreSource {
    pub fn set(env: Env, score: u32, broken: bool) {
        env.storage().instance().set(&ScoreKey::Score, &score);
        env.storage().instance().set(&ScoreKey::Broken, &broken);
    }

    pub fn lp_score(env: Env, _lp: Address) -> u32 {
        if env.storage().instance().get(&ScoreKey::Broken).unwrap_or(false) {
            panic!("source unavailable");
        }
        env.storage().instance().get(&ScoreKey::Score).unwrap_or(50)
    }
}

/// Same method name, but returns a struct, like `reputation_bonus`'s
/// `get_reputation`. The pre-#1442 code would have decoded this as `0`.
#[contracttype]
#[derive(Clone)]
struct StructScore {
    pub invoices_paid: u32,
    pub score: u32,
}

#[contract]
struct StructScoreSource;

#[contractimpl]
impl StructScoreSource {
    pub fn lp_score(_env: Env, _lp: Address) -> StructScore {
        StructScore {
            invoices_paid: 10,
            score: 100,
        }
    }
}

struct RepSetup {
    env: Env,
    pool: InsurancePoolClient<'static>,
    source: ScoreSourceClient<'static>,
    lp: Address,
}

/// Base 500 bps, +100 bps per default, LP with 4 defaults, source wired.
fn rep_setup(score: u32) -> RepSetup {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let token = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let pool_id = env.register(
        InsurancePool,
        (admin.clone(), 1_000_000_000_i128, token, admin),
    );
    let pool = InsurancePoolClient::new(&env, &pool_id);
    pool.set_risk_multiplier(&1, &100);

    let source_id = env.register_contract(None, ScoreSource);
    let source = ScoreSourceClient::new(&env, &source_id);
    source.set(&score, &false);
    pool.set_lp_reputation_source(&source_id);

    let lp = Address::generate(&env);
    for _ in 0..4 {
        pool.increment_default_count(&lp);
    }

    RepSetup {
        env,
        pool,
        source,
        lp,
    }
}

#[test]
fn reputation_discount_mapping_is_anchored_at_neutral_and_clamped() {
    assert_eq!(discount_pct_for_score(0), 0);
    assert_eq!(discount_pct_for_score(50), 0);
    assert_eq!(discount_pct_for_score(51), 2);
    assert_eq!(discount_pct_for_score(75), 50);
    assert_eq!(discount_pct_for_score(100), 100);
    assert_eq!(discount_pct_for_score(101), 100);
    assert_eq!(discount_pct_for_score(u32::MAX), 100);
}

#[test]
fn reputation_high_score_lowers_premium_for_same_default_count() {
    let neutral = rep_setup(50);
    let good = rep_setup(75);
    let best = rep_setup(100);

    assert_eq!(neutral.pool.calculate_premium_rate_bps(&neutral.lp), 900);
    assert_eq!(good.pool.calculate_premium_rate_bps(&good.lp), 700);
    assert_eq!(best.pool.calculate_premium_rate_bps(&best.lp), 500);
}

#[test]
fn reputation_score_above_100_cannot_push_premium_below_base() {
    let s = rep_setup(250);
    assert_eq!(s.pool.get_reputation_discount_pct(&s.lp), 100);
    // Effective default count is 0, never negative: premium == base rate.
    assert_eq!(s.pool.calculate_premium_rate_bps(&s.lp), 500);

    s.source.set(&u32::MAX, &false);
    assert_eq!(s.pool.calculate_premium_rate_bps(&s.lp), 500);
}

#[test]
fn reputation_no_defaults_means_no_discount_needed() {
    let s = rep_setup(100);
    let fresh = Address::generate(&s.env);
    assert_eq!(s.pool.calculate_premium_rate_bps(&fresh), 500);
}

#[test]
fn reputation_lookup_failure_fails_closed_and_is_observable() {
    let s = rep_setup(100);
    s.source.set(&100, &true);

    // Full, undiscounted risk premium.
    assert_eq!(s.pool.calculate_premium_rate_bps(&s.lp), 900);
    let emitted = s
        .env
        .events()
        .all()
        .events()
        .iter()
        .any(|e| std::format!("{:?}", e).contains("rep_fail"));
    assert!(emitted, "rep_fail event expected on lookup failure");

    assert_eq!(
        s.pool.try_get_reputation_discount_pct(&s.lp),
        Err(Ok(InsuranceError::ReputationLookupFailed))
    );
}

#[test]
fn reputation_source_unset_gives_no_discount() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let token = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let pool = InsurancePoolClient::new(
        &env,
        &env.register(
            InsurancePool,
            (admin.clone(), 1_000_000_000_i128, token, admin),
        ),
    );
    pool.set_risk_multiplier(&1, &100);
    let lp = Address::generate(&env);
    pool.increment_default_count(&lp);

    assert_eq!(pool.get_lp_reputation_source(), None);
    assert_eq!(pool.calculate_premium_rate_bps(&lp), 600);
    assert_eq!(
        pool.try_get_reputation_discount_pct(&lp),
        Err(Ok(InsuranceError::ReputationSourceNotSet))
    );
}

#[test]
fn reputation_source_rejects_struct_returning_target() {
    let s = rep_setup(50);
    let wrong = s.env.register_contract(None, StructScoreSource);
    assert_eq!(
        s.pool.try_set_lp_reputation_source(&wrong),
        Err(Ok(InsuranceError::InvalidReputationSource))
    );
}

/// ADR-011: `reputation_bonus` is not a protocol reputation source. The real
/// contract has no `lp_score`, so it cannot be configured.
#[test]
fn reputation_source_rejects_reputation_bonus_contract() {
    let s = rep_setup(50);
    let bonus = s
        .env
        .register_contract(None, reputation_bonus::ReputationBonusContract);
    assert_eq!(
        s.pool.try_set_lp_reputation_source(&bonus),
        Err(Ok(InsuranceError::InvalidReputationSource))
    );
    // The previously configured source is kept.
    assert_eq!(s.pool.get_reputation_discount_pct(&s.lp), 0);
}

#[test]
fn reputation_source_rejects_non_contract_address() {
    let s = rep_setup(50);
    assert_eq!(
        s.pool
            .try_set_lp_reputation_source(&Address::generate(&s.env)),
        Err(Ok(InsuranceError::InvalidReputationSource))
    );
}
