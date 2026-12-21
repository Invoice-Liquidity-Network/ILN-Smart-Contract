//! Rate checkpoints (#1316), reward balance view (#1317) and per-role
//! breakdown (#1318).
#![cfg(test)]

use super::*;
use soroban_sdk::{
    contract, contractimpl,
    testutils::{Address as _, Ledger as _},
    token::Client as TokenClient,
    Address, Env,
};

#[contract]
pub struct MockIln;

#[contractimpl]
impl MockIln {
    pub fn accrue_lp(env: Env, dist: Address, lp: Address, amount: i128) {
        IlnDistributionClient::new(&env, &dist).accrue_lp(&lp, &amount);
    }

    pub fn accrue_settlement(
        env: Env,
        dist: Address,
        freelancer: Address,
        payer: Address,
        on_time: bool,
    ) {
        IlnDistributionClient::new(&env, &dist).accrue_settlement(&freelancer, &payer, &on_time);
    }
}

struct T {
    env: Env,
    dist: IlnDistributionClient<'static>,
    iln: MockIlnClient<'static>,
    token: TokenClient<'static>,
}

impl T {
    fn new() -> Self {
        let env = Env::default();
        env.mock_all_auths();
        let iln_id = env.register(MockIln, ());
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);
        let iln = MockIlnClient::new(&env, &iln_id);
        let gov = env.register_stellar_asset_contract_v2(dist_id.clone());
        let token = TokenClient::new(&env, &gov.address());
        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov.address(), Address::generate(&env)),
        );
        T {
            env,
            dist,
            iln,
            token,
        }
    }

    fn lp(&self, who: &Address, amount: i128) {
        self.iln.accrue_lp(&self.dist.address, who, &amount);
    }

    fn settle(&self, freelancer: &Address, payer: &Address, on_time: bool) {
        self.iln
            .accrue_settlement(&self.dist.address, freelancer, payer, &on_time);
    }

    fn addr(&self) -> Address {
        Address::generate(&self.env)
    }

    /// Put the contract into the state a pre-#1316 deployment upgrades into:
    /// cumulative counters set, no checkpoints, nothing priced.
    fn as_legacy_deployment(&self, who: &Address, lp_volume: i128, settled: u64, on_time: u64) {
        self.env.as_contract(&self.dist.address, || {
            let p = self.env.storage().persistent();
            let i = self.env.storage().instance();
            for role in ALL_ROLES {
                for idx in 0..IlnDistribution::checkpoint_count(&self.env, role) {
                    p.remove(&StorageKey::RateCheckpoint(role, idx));
                }
                i.remove(&StorageKey::RateCheckpointCount(role));
                i.remove(&StorageKey::RecordedUnits(role));
            }
            p.set(&StorageKey::LpFundedVolume(who.clone()), &lp_volume);
            p.set(&StorageKey::FreelancerSettled(who.clone()), &settled);
            p.set(&StorageKey::PayerOnTimeSettled(who.clone()), &on_time);
        });
    }
}

const UNIT: i128 = HUNDRED_USDC_STROOPS;

// ── #1316: rate checkpoints ──────────────────────────────────────────────

#[test]
fn initialize_records_genesis_checkpoint_per_role() {
    let t = T::new();
    for (role, rate) in [
        (RewardRole::Lp, DEFAULT_LP_REWARD_RATE),
        (RewardRole::Freelancer, DEFAULT_FREELANCER_REWARD_RATE),
        (RewardRole::Payer, DEFAULT_PAYER_REWARD_RATE),
    ] {
        assert_eq!(t.dist.get_rate_checkpoint_count(&role), 1);
        let c = t.dist.get_rate_checkpoint(&role, &0).unwrap();
        assert_eq!(
            (c.role, c.index, c.rate, c.recorded_units),
            (role, 0, rate, 0)
        );
        assert_eq!(t.dist.get_rate_checkpoint(&role, &1), None);
    }
}

#[test]
fn rate_update_records_checkpoint_with_rate_ledger_and_units() {
    let t = T::new();
    let a = t.addr();
    t.lp(&a, 3 * UNIT);
    t.env.ledger().with_mut(|l| l.sequence_number = 777);
    t.dist.set_lp_reward_rate(&40_000_000);

    assert_eq!(t.dist.get_rate_checkpoint_count(&RewardRole::Lp), 2);
    let c = t.dist.get_rate_checkpoint(&RewardRole::Lp, &1).unwrap();
    assert_eq!(c.rate, 40_000_000);
    assert_eq!(c.ledger, 777);
    assert_eq!(c.recorded_units, 3);
    // Other roles are untouched.
    assert_eq!(t.dist.get_rate_checkpoint_count(&RewardRole::Payer), 1);
}

#[test]
fn activity_on_both_sides_of_rate_change_sums_old_and_new_accrual() {
    let t = T::new();
    let (lp, f, p) = (t.addr(), t.addr(), t.addr());

    t.lp(&lp, 2 * UNIT);
    t.settle(&f, &p, true);

    t.dist.set_lp_reward_rate(&30_000_000);
    t.dist.set_freelancer_reward_rate(&1_000_000);
    t.dist.set_payer_reward_rate(&0);

    // Earned before the change keeps its value.
    assert_eq!(t.dist.get_accrual(&lp), 2 * DEFAULT_LP_REWARD_RATE);
    assert_eq!(t.dist.get_accrual(&f), HALF_TOKEN);
    assert_eq!(t.dist.get_accrual(&p), HALF_TOKEN);

    t.lp(&lp, UNIT);
    t.settle(&f, &p, true);

    assert_eq!(
        t.dist.get_accrual(&lp),
        2 * DEFAULT_LP_REWARD_RATE + 30_000_000
    );
    assert_eq!(t.dist.get_accrual(&f), HALF_TOKEN + 1_000_000);
    assert_eq!(t.dist.get_accrual(&p), HALF_TOKEN);
}

#[test]
fn lp_unit_is_priced_at_the_rate_when_it_completes() {
    let t = T::new();
    let a = t.addr();
    // 0.6 units under the default rate, nothing earned yet (rounding down).
    t.lp(&a, UNIT * 6 / 10);
    assert_eq!(t.dist.get_accrual(&a), 0);

    t.dist.set_lp_reward_rate(&50_000_000);
    // Crossing the first whole unit after the change: priced at the new rate.
    t.lp(&a, UNIT * 6 / 10);
    assert_eq!(t.dist.get_accrual(&a), 50_000_000);
    // The leftover 0.2 unit still earns nothing.
    assert_eq!(t.dist.get_accrual_breakdown(&a).lp.reward_units, 1);
}

#[test]
fn rate_cut_after_claim_keeps_claimed_and_unclaimed_consistent() {
    let t = T::new();
    let a = t.addr();
    t.settle(&a, &a, true); // 5M + 5M
    assert_eq!(t.dist.claim_tokens(&a), 2 * HALF_TOKEN);

    t.settle(&a, &a, false); // +5M freelancer, unclaimed
    t.dist.set_freelancer_reward_rate(&0);
    t.dist.set_payer_reward_rate(&0);

    // A cut neither claws back the claim nor erases the unclaimed 5M.
    let b = t.dist.get_reward_balance(&a);
    assert_eq!(b.total_earned, 3 * HALF_TOKEN);
    assert_eq!(b.total_claimed, 2 * HALF_TOKEN);
    assert_eq!(b.claimable, HALF_TOKEN);

    t.dist.set_freelancer_reward_rate(&9_000_000);
    t.dist.set_freelancer_reward_rate(&1);
    assert_eq!(t.dist.get_reward_balance(&a), b);
    assert_eq!(t.dist.claim_tokens(&a), HALF_TOKEN);
    assert_eq!(t.token.balance(&a), 3 * HALF_TOKEN);
}

#[test]
fn legacy_deployment_lazy_migration_does_not_reprice_earned() {
    let t = T::new();
    let a = t.addr();
    t.as_legacy_deployment(&a, 4 * UNIT + 1, 2, 1);
    assert_eq!(t.dist.get_rate_checkpoint_count(&RewardRole::Lp), 0);

    let legacy =
        4 * DEFAULT_LP_REWARD_RATE + 2 * DEFAULT_FREELANCER_REWARD_RATE + DEFAULT_PAYER_REWARD_RATE;
    assert_eq!(t.dist.get_accrual(&a), legacy);

    // First rate change after the upgrade freezes the old rate as genesis.
    t.dist.set_lp_reward_rate(&99_000_000);
    let genesis = t.dist.get_rate_checkpoint(&RewardRole::Lp, &0).unwrap();
    assert_eq!(genesis.rate, DEFAULT_LP_REWARD_RATE);
    assert_eq!(t.dist.get_accrual(&a), legacy);

    // New activity: only the new unit uses the new rate.
    t.lp(&a, UNIT);
    assert_eq!(t.dist.get_accrual(&a), legacy + 99_000_000);

    // A later change still leaves everything already earned alone.
    t.dist.set_lp_reward_rate(&1);
    assert_eq!(t.dist.get_accrual(&a), legacy + 99_000_000);
}

#[test]
fn legacy_deployment_explicit_init_rate_checkpoints() {
    let t = T::new();
    let a = t.addr();
    t.as_legacy_deployment(&a, 0, 3, 0);

    assert_eq!(t.dist.init_rate_checkpoints(), 3);
    assert_eq!(t.dist.init_rate_checkpoints(), 0); // idempotent

    t.dist.set_freelancer_reward_rate(&1_000);
    assert_eq!(t.dist.get_accrual(&a), 3 * DEFAULT_FREELANCER_REWARD_RATE);
    t.settle(&a, &t.addr(), false);
    assert_eq!(
        t.dist.get_accrual(&a),
        3 * DEFAULT_FREELANCER_REWARD_RATE + 1_000
    );
    assert_eq!(t.dist.get_rate_checkpoint_count(&RewardRole::Freelancer), 2);
}

#[test]
#[should_panic]
fn init_rate_checkpoints_requires_iln_auth() {
    let env = Env::default();
    let iln_id = env.register(MockIln, ());
    let dist_id = Address::generate(&env);
    let dist = IlnDistributionClient::new(&env, &dist_id);
    let gov = env.register_stellar_asset_contract_v2(dist_id.clone());
    env.register_at(
        &dist_id,
        IlnDistribution,
        (iln_id.clone(), gov.address(), Address::generate(&env)),
    );
    dist.init_rate_checkpoints();
}

/// Small reference model: rewards fixed per unit at recording time, with
/// claims, several rate changes, and LP rounding.
#[test]
fn matches_reference_model_across_rate_changes_and_claims() {
    let t = T::new();
    let a = t.addr();
    let mut rate = DEFAULT_LP_REWARD_RATE;
    let mut vol = 0i128;
    let mut earned = 0i128;
    let mut claimed = 0i128;

    let steps: [(i128, Option<i128>, bool); 8] = [
        (UNIT / 3, None, false),
        (UNIT, Some(7), true),
        (UNIT * 5 / 2, None, false),
        (1, Some(123_456_789), true),
        (UNIT - 1, None, true),
        (UNIT * 3, Some(0), false),
        (UNIT * 11 / 10, Some(2), true),
        (UNIT * 9, None, true),
    ];
    for (amount, new_rate, claim) in steps {
        t.lp(&a, amount);
        let before = vol / UNIT;
        vol += amount;
        earned += (vol / UNIT - before) * rate;
        if let Some(r) = new_rate {
            t.dist.set_lp_reward_rate(&r);
            rate = r;
        }
        assert_eq!(t.dist.get_accrual(&a), earned);
        if claim {
            let minted = t.dist.claim_tokens(&a);
            assert_eq!(minted, earned - claimed);
            claimed = earned;
        }
        assert_eq!(t.token.balance(&a), claimed);
    }
}

// ── #1317: earned / claimed / claimable ──────────────────────────────────

#[test]
fn reward_balance_no_accrual() {
    let t = T::new();
    let b = t.dist.get_reward_balance(&t.addr());
    assert_eq!((b.total_earned, b.total_claimed, b.claimable), (0, 0, 0));
}

#[test]
fn reward_balance_unclaimed_then_fully_claimed() {
    let t = T::new();
    let a = t.addr();
    t.lp(&a, 3 * UNIT);
    let b = t.dist.get_reward_balance(&a);
    assert_eq!(b.total_earned, 3 * DEFAULT_LP_REWARD_RATE);
    assert_eq!(b.total_claimed, 0);
    assert_eq!(b.claimable, 3 * DEFAULT_LP_REWARD_RATE);

    // Claiming mints exactly the reported claimable amount.
    assert_eq!(t.dist.claim_tokens(&a), b.claimable);
    let after = t.dist.get_reward_balance(&a);
    assert_eq!(after.total_earned, b.total_earned);
    assert_eq!(after.total_claimed, b.claimable);
    assert_eq!(after.claimable, 0);

    // Repeated claim mints nothing and changes nothing.
    assert_eq!(t.dist.claim_tokens(&a), 0);
    assert_eq!(t.dist.get_reward_balance(&a), after);

    // New activity is claimable again.
    t.lp(&a, UNIT);
    assert_eq!(
        t.dist.get_reward_balance(&a).claimable,
        DEFAULT_LP_REWARD_RATE
    );
}

#[test]
fn reward_balance_is_read_only() {
    let t = T::new();
    let a = t.addr();
    t.lp(&a, UNIT);
    let balance_before = t.token.balance(&a);
    let first = t.dist.get_reward_balance(&a);
    let second = t.dist.get_reward_balance(&a);
    assert_eq!(first, second);
    assert_eq!(t.token.balance(&a), balance_before);
    t.env.as_contract(&t.dist.address, || {
        assert!(!t
            .env
            .storage()
            .persistent()
            .has(&StorageKey::Claimed(a.clone())));
    });
}

#[test]
fn reward_balance_fields_reconcile_for_legacy_participant() {
    let t = T::new();
    let a = t.addr();
    t.as_legacy_deployment(&a, 0, 1, 1);
    let b = t.dist.get_reward_balance(&a);
    assert_eq!(b.total_earned, b.total_claimed + b.claimable);
    assert_eq!(t.dist.claim_tokens(&a), b.claimable);
}

// ── #1318: per-role breakdown ────────────────────────────────────────────

fn assert_sums(t: &T, a: &Address) -> AccrualBreakdown {
    let b = t.dist.get_accrual_breakdown(a);
    assert_eq!(b.lp.role, RewardRole::Lp);
    assert_eq!(b.freelancer.role, RewardRole::Freelancer);
    assert_eq!(b.payer.role, RewardRole::Payer);
    assert_eq!(b.lp.reward + b.freelancer.reward + b.payer.reward, b.total);
    assert_eq!(b.total, t.dist.get_accrual(a));
    b
}

#[test]
fn breakdown_zero_activity_in_every_role() {
    let t = T::new();
    let b = assert_sums(&t, &t.addr());
    for r in [&b.lp, &b.freelancer, &b.payer] {
        assert_eq!((r.activity, r.reward_units, r.reward), (0, 0, 0));
    }
    assert_eq!(b.lp.current_rate, DEFAULT_LP_REWARD_RATE);
}

#[test]
fn breakdown_one_role() {
    let t = T::new();
    let a = t.addr();
    t.lp(&a, 2 * UNIT + 5);
    let b = assert_sums(&t, &a);
    assert_eq!(b.lp.activity, 2 * UNIT + 5);
    assert_eq!(b.lp.reward_units, 2);
    assert_eq!(b.lp.reward, 2 * DEFAULT_LP_REWARD_RATE);
    assert_eq!(b.freelancer.reward, 0);
    assert_eq!(b.payer.reward, 0);
}

#[test]
fn breakdown_two_and_three_roles() {
    let t = T::new();
    let a = t.addr();
    let other = t.addr();
    t.settle(&a, &other, true); // a: freelancer
    t.settle(&other, &a, true); // a: on-time payer
    let b = assert_sums(&t, &a);
    assert_eq!((b.freelancer.activity, b.payer.activity), (1, 1));
    assert_eq!(b.lp.reward, 0);

    t.lp(&a, UNIT);
    let b = assert_sums(&t, &a);
    assert_eq!(b.lp.reward, DEFAULT_LP_REWARD_RATE);
    assert_eq!(b.freelancer.reward, HALF_TOKEN);
    assert_eq!(b.payer.reward, HALF_TOKEN);
}

#[test]
fn breakdown_rounding_boundary_per_rate() {
    let t = T::new();
    let a = t.addr();
    t.dist.set_lp_reward_rate(&3);
    t.dist.set_freelancer_reward_rate(&7);
    t.dist.set_payer_reward_rate(&11);

    t.lp(&a, UNIT - 1);
    assert_eq!(assert_sums(&t, &a).lp.reward, 0);
    t.lp(&a, 1);
    let b = assert_sums(&t, &a);
    assert_eq!((b.lp.reward_units, b.lp.reward), (1, 3));

    t.settle(&a, &a, false);
    t.settle(&a, &a, true);
    let b = assert_sums(&t, &a);
    assert_eq!(b.freelancer.reward, 14);
    assert_eq!(b.payer.reward, 11);
    assert_eq!(b.total, 28);
}

#[test]
fn breakdown_keeps_role_and_rate_of_earlier_activity() {
    let t = T::new();
    let a = t.addr();
    t.lp(&a, UNIT); // earned as LP at the default rate
    t.dist.set_lp_reward_rate(&0);
    t.settle(&a, &t.addr(), false); // later earns as freelancer

    let b = assert_sums(&t, &a);
    assert_eq!(b.lp.reward, DEFAULT_LP_REWARD_RATE);
    assert_eq!(b.lp.current_rate, 0);
    assert_eq!(b.freelancer.reward, HALF_TOKEN);
}
