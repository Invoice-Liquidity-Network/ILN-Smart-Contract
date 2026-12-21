//! Issue #1319: emission budget under worst-case accrual.
//!
//! The governance token is a Stellar Asset Contract minted by this contract;
//! it has no supply cap of its own, so the only limit on issuance is the
//! reward arithmetic here. These tests bound it with an exact integer model:
//!
//! * Every reward unit is valued once, at the rate in effect when it is
//!   recorded (#1316): `earned = Σ units_recorded_under_rate × rate`.
//! * Rounding happens in one place: LP volume becomes whole units by
//!   `cumulative_volume / 1_000_000_000`, rounded down; the remainder is
//!   carried to the next accrual, never lost or paid twice.
//! * `claim_tokens` mints `earned - claimed`, so for every participant
//!   `minted + claimable == earned`, and protocol-wide issuance (minted plus
//!   still-claimable) equals the model's total.
//!
//! The approved budget for a run is the worst case reachable with the
//! highest rate ever configured per role:
//! `budget = Σ_role max_rate(role) × units(role)`, where LP units are at most
//! `calls × MAX_LP_ACCRUAL_PER_CALL / 1e9` and settlement units are counts.
//! No runtime guard is added; these tests show the invariant holds and
//! report the first step that would break it.
#![cfg(test)]

extern crate std;

use super::*;
use proptest::prelude::*;
use soroban_sdk::{
    contract, contractimpl, testutils::Address as _, token::Client as TokenClient, Address, Env,
};
use std::vec::Vec as StdVec;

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

const PARTICIPANTS: usize = 3;
/// Highest rate the scenarios configure; also the per-role budget rate.
const MAX_RATE: i128 = 100_000_000;

#[derive(Clone, Copy, Debug)]
enum Op {
    /// Participant index, amount (may be out of range: contract ignores it).
    Lp(usize, i128),
    /// Freelancer index, payer index, on time.
    Settle(usize, usize, bool),
    Rate(RewardRole, i128),
    Claim(usize),
}

/// Exact model of the contract's accounting.
#[derive(Default)]
struct Model {
    rates: [i128; 3],
    max_rates: [i128; 3],
    volume: [i128; PARTICIPANTS],
    units: [[i128; 3]; PARTICIPANTS],
    earned: [i128; PARTICIPANTS],
    claimed: [i128; PARTICIPANTS],
}

fn idx(role: RewardRole) -> usize {
    match role {
        RewardRole::Lp => 0,
        RewardRole::Freelancer => 1,
        RewardRole::Payer => 2,
    }
}

impl Model {
    fn new() -> Self {
        let rates = [
            DEFAULT_LP_REWARD_RATE,
            DEFAULT_FREELANCER_REWARD_RATE,
            DEFAULT_PAYER_REWARD_RATE,
        ];
        Model {
            rates,
            max_rates: rates,
            ..Default::default()
        }
    }

    fn record(&mut self, p: usize, role: RewardRole, new_units: i128) {
        self.units[p][idx(role)] += new_units;
        self.earned[p] += new_units * self.rates[idx(role)];
    }

    fn apply(&mut self, op: Op) -> i128 {
        match op {
            Op::Lp(p, amount) => {
                if amount > 0 && amount <= MAX_LP_ACCRUAL_PER_CALL {
                    let before = self.volume[p] / HUNDRED_USDC_STROOPS;
                    self.volume[p] += amount;
                    let after = self.volume[p] / HUNDRED_USDC_STROOPS;
                    self.record(p, RewardRole::Lp, after - before);
                }
                0
            }
            Op::Settle(f, p, on_time) => {
                self.record(f, RewardRole::Freelancer, 1);
                if on_time {
                    self.record(p, RewardRole::Payer, 1);
                }
                0
            }
            Op::Rate(role, r) => {
                self.rates[idx(role)] = r;
                self.max_rates[idx(role)] = self.max_rates[idx(role)].max(r);
                0
            }
            Op::Claim(p) => {
                let minted = (self.earned[p] - self.claimed[p]).max(0);
                self.claimed[p] += minted;
                minted
            }
        }
    }

    fn total_earned(&self) -> i128 {
        self.earned.iter().sum()
    }

    /// Worst case for the activity recorded so far at the highest rates.
    fn budget(&self) -> i128 {
        let mut b = 0;
        for p in 0..PARTICIPANTS {
            for r in 0..3 {
                b += self.units[p][r] * self.max_rates[r];
            }
        }
        b
    }
}

struct Harness {
    dist: IlnDistributionClient<'static>,
    iln: MockIlnClient<'static>,
    token: TokenClient<'static>,
    who: StdVec<Address>,
}

impl Harness {
    fn new() -> Self {
        let env = Env::default();
        env.mock_all_auths();
        env.cost_estimate().budget().reset_unlimited();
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
        let who = (0..PARTICIPANTS).map(|_| Address::generate(&env)).collect();
        Harness {
            dist,
            iln,
            token,
            who,
        }
    }

    fn apply(&self, op: Op) -> i128 {
        match op {
            Op::Lp(p, amount) => {
                self.iln
                    .accrue_lp(&self.dist.address, &self.who[p], &amount);
                0
            }
            Op::Settle(f, p, on_time) => {
                self.iln.accrue_settlement(
                    &self.dist.address,
                    &self.who[f],
                    &self.who[p],
                    &on_time,
                );
                0
            }
            Op::Rate(RewardRole::Lp, r) => {
                self.dist.set_lp_reward_rate(&r);
                0
            }
            Op::Rate(RewardRole::Freelancer, r) => {
                self.dist.set_freelancer_reward_rate(&r);
                0
            }
            Op::Rate(RewardRole::Payer, r) => {
                self.dist.set_payer_reward_rate(&r);
                0
            }
            Op::Claim(p) => self.dist.claim_tokens(&self.who[p]),
        }
    }

    /// Run `ops`, checking contract against model and budget after each.
    /// Returns the error describing the first violating step, if any.
    fn run(&self, ops: &[Op]) -> Result<(), std::string::String> {
        let mut model = Model::new();
        for (step, op) in ops.iter().enumerate() {
            let minted = self.apply(*op);
            let expected = model.apply(*op);
            if minted != expected {
                return Err(std::format!(
                    "step {step} {op:?}: minted {minted}, model {expected}"
                ));
            }
            let mut issued = 0i128; // minted + still claimable
            for p in 0..PARTICIPANTS {
                let b = self.dist.get_reward_balance(&self.who[p]);
                let minted_to_p = self.token.balance(&self.who[p]);
                if b.total_earned != model.earned[p]
                    || b.total_claimed != minted_to_p
                    || minted_to_p + b.claimable != b.total_earned
                {
                    return Err(std::format!(
                        "step {step} {op:?}: participant {p} {b:?}, minted {minted_to_p}, model earned {}",
                        model.earned[p]
                    ));
                }
                issued += b.total_earned;
            }
            if issued != model.total_earned() || issued > model.budget() {
                return Err(std::format!(
                    "step {step} {op:?}: issued {issued}, model {}, budget {}",
                    model.total_earned(),
                    model.budget()
                ));
            }
        }
        Ok(())
    }
}

#[test]
fn worst_case_activity_at_max_rates_stays_within_budget() {
    let h = Harness::new();
    let mut ops = StdVec::new();
    // Every rate at its maximum, then max-size LP calls, settlements and
    // repeated claims for every participant, including rejected inputs.
    ops.push(Op::Rate(RewardRole::Lp, MAX_RATE));
    ops.push(Op::Rate(RewardRole::Freelancer, MAX_RATE));
    ops.push(Op::Rate(RewardRole::Payer, MAX_RATE));
    for round in 0..20 {
        for p in 0..PARTICIPANTS {
            ops.push(Op::Lp(p, MAX_LP_ACCRUAL_PER_CALL));
            ops.push(Op::Lp(p, MAX_LP_ACCRUAL_PER_CALL + 1)); // ignored
            ops.push(Op::Lp(p, HUNDRED_USDC_STROOPS - 1)); // rounding remainder
            ops.push(Op::Settle(p, (p + 1) % PARTICIPANTS, round % 2 == 0));
            if round % 3 == 0 {
                ops.push(Op::Claim(p));
                ops.push(Op::Claim(p));
            }
        }
    }
    h.run(&ops).unwrap();

    // Closed-form check of the worst case: each participant made 20 max-size
    // calls plus 20 calls of one unit minus one stroop.
    let lp_units =
        (20 * MAX_LP_ACCRUAL_PER_CALL + 20 * (HUNDRED_USDC_STROOPS - 1)) / HUNDRED_USDC_STROOPS;
    let per_participant = lp_units * MAX_RATE + 20 * MAX_RATE + 10 * MAX_RATE;
    for p in 0..PARTICIPANTS {
        assert_eq!(h.dist.get_accrual(&h.who[p]), per_participant);
    }
}

#[test]
fn rate_changes_between_claims_never_exceed_budget() {
    let h = Harness::new();
    let ops = [
        Op::Lp(0, 5 * HUNDRED_USDC_STROOPS),
        Op::Rate(RewardRole::Lp, MAX_RATE),
        Op::Lp(0, 5 * HUNDRED_USDC_STROOPS),
        Op::Claim(0),
        Op::Rate(RewardRole::Lp, 0),
        Op::Lp(0, 5 * HUNDRED_USDC_STROOPS),
        Op::Claim(0),
        Op::Rate(RewardRole::Lp, MAX_RATE),
        Op::Settle(0, 1, true),
        Op::Rate(RewardRole::Payer, 0),
        Op::Settle(0, 1, true),
        Op::Claim(1),
        Op::Claim(0),
    ];
    h.run(&ops).unwrap();
    // A rate raise after activity does not reprice it upward.
    assert_eq!(
        h.dist.get_accrual(&h.who[0]),
        5 * DEFAULT_LP_REWARD_RATE + 5 * MAX_RATE + 2 * DEFAULT_FREELANCER_REWARD_RATE
    );
}

#[test]
fn saturated_reward_never_mints_twice() {
    let h = Harness::new();
    h.dist.set_freelancer_reward_rate(&i128::MAX);
    h.apply(Op::Settle(0, 1, false));
    h.apply(Op::Settle(0, 1, false)); // saturates at i128::MAX
    assert_eq!(h.dist.get_accrual(&h.who[0]), i128::MAX);
    assert_eq!(h.dist.claim_tokens(&h.who[0]), i128::MAX);
    h.apply(Op::Settle(0, 1, false));
    let b = h.dist.get_reward_balance(&h.who[0]);
    assert_eq!(
        (b.total_earned, b.total_claimed, b.claimable),
        (i128::MAX, i128::MAX, 0)
    );
    assert_eq!(h.dist.claim_tokens(&h.who[0]), 0);
}

fn op_strategy() -> impl Strategy<Value = Op> {
    let p = 0..PARTICIPANTS;
    prop_oneof![
        (p.clone(), -1i128..=MAX_LP_ACCRUAL_PER_CALL + 1).prop_map(|(p, a)| Op::Lp(p, a)),
        (p.clone(), 1i128..=3 * HUNDRED_USDC_STROOPS).prop_map(|(p, a)| Op::Lp(p, a)),
        (p.clone(), p.clone(), any::<bool>()).prop_map(|(f, q, t)| Op::Settle(f, q, t)),
        (
            prop_oneof![
                Just(RewardRole::Lp),
                Just(RewardRole::Freelancer),
                Just(RewardRole::Payer)
            ],
            0i128..=MAX_RATE
        )
            .prop_map(|(r, v)| Op::Rate(r, v)),
        p.prop_map(Op::Claim),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn prop_issuance_matches_model_and_stays_within_budget(
        ops in proptest::collection::vec(op_strategy(), 1..60),
    ) {
        let h = Harness::new();
        if let Err(e) = h.run(&ops) {
            prop_assert!(false, "{}", e);
        }
    }
}
