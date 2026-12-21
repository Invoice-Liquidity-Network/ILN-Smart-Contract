//! Issue #1161 — governance-path rows (G1–G4) of `docs/authority-matrix.md`.
//!
//! The deployment model in `docs/multisig-admin-runbook.md` hands the
//! invoice-liquidity admin role to the governance contract. These tests run
//! that configuration and check that neither the old admin key nor a
//! governance proposal can get around the controls the matrix documents.
//!
//! Issue #1388 — rows G5–G7 cover the configured insurance-pool pointer:
//! rotating it while an invoice is active must route the later default claim
//! (enroll + claim) to the *new* pool, leave the superseded pool with no
//! further call, keep the operation closed on a rejecting replacement, and
//! behave as a plain core default when no pool is configured.

#![cfg(test)]

use iln_governance::{
    GovContract, GovContractClient, GovernanceError, ProposalAction, ProposalStatus,
};
use insurance_pool::{InsurancePool, InsurancePoolClient};
use invoice_liquidity::{
    ContractError, DataKey, InvoiceLiquidityContract, InvoiceLiquidityContractClient,
    InvoiceStatus, ReferralCode,
};
use soroban_sdk::{
    contract, contracterror, contractimpl, panic_with_error,
    testutils::{Address as _, Ledger, MockAuth, MockAuthInvoke},
    token::StellarAssetClient,
    Address, BytesN, Env, IntoVal, Symbol,
};

const VOTING_PERIOD_SECS: u64 = 259_200;
const EXECUTION_DELAY: u32 = 50;

// Issue #1388 fixtures.
const INVOICE_AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 30 * 24 * 60 * 60;
const COVERAGE_CAP: i128 = 1_000;
/// `>= 50%` of `COVERAGE_CAP` lands in the top tier, so the real pool pays a
/// deterministic amount bounded by its balance.
const PREMIUM: i128 = 600;
/// Payout returned by the recording mock — never actually transferred (it
/// holds no tokens); only `claim_default`'s reported outcome depends on it.
const RECORDING_PAYOUT: i128 = 250;

struct Gov {
    env: Env,
    old_admin: Address,
    /// Approved USDC SAC (6 decimals) — the token used by the #1388 fixtures.
    usdc: Address,
    iln: InvoiceLiquidityContractClient<'static>,
    gov: GovContractClient<'static>,
}

fn advance(env: &Env, ledgers: u32, secs: u64) {
    let mut info = env.ledger().get();
    info.sequence_number += ledgers;
    info.timestamp += secs;
    env.ledger().set(info);
}

fn setup() -> Gov {
    let env = Env::default();
    env.mock_all_auths_allowing_non_root_auth();
    let mut info = env.ledger().get();
    info.timestamp = 1_700_000_000;
    env.ledger().set(info);

    let old_admin = Address::generate(&env);
    let usdc = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let xlm = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let iln_id = Address::generate(&env);
    let iln = InvoiceLiquidityContractClient::new(&env, &iln_id);
    env.register_at(&iln_id, InvoiceLiquidityContract, (old_admin.clone(), usdc.clone(), Address::generate(&env), xlm.clone(),));

    let dist_id = Address::generate(&env);
    let gov_token = env
        .register_stellar_asset_contract_v2(dist_id.clone())
        .address();
    env.register_at(
        &dist_id,
        iln_distribution::IlnDistribution,
        (iln_id.clone(), gov_token.clone(), Address::generate(&env)),
    );
    StellarAssetClient::new(&env, &gov_token).mint(&old_admin, &10_000);

    let gov_id = Address::generate(&env);
    let gov = GovContractClient::new(&env, &gov_id);
    env.register_at(&gov_id, GovContract, (iln_id.clone(), dist_id.clone(), Address::generate(&env), gov_token.clone(), old_admin.clone(), 20_000_i128,));
    gov.set_execution_delay(&old_admin, &EXECUTION_DELAY);
    gov.checkpoint_balance(&old_admin);
    advance(&env, 12, 100);

    // Hand the ILN admin role to governance.
    iln.set_admin(&gov_id);

    Gov {
        env,
        old_admin,
        usdc,
        iln,
        gov,
    }
}

impl Gov {
    fn fee_rate(&self) -> u32 {
        self.env.as_contract(&self.iln.address, || {
            self.env
                .storage()
                .instance()
                .get::<_, u32>(&DataKey::FeeRate)
                .unwrap_or(0)
        })
    }

    /// Create, vote and pass a fee proposal; returns `(id, eta_ledger)`.
    fn pass_fee_proposal(&self, rate: u32) -> (u64, u32) {
        let id = self.gov.create_proposal(
            &self.old_admin,
            &ProposalAction::UpdateFeeRate(rate),
            &BytesN::from_array(&self.env, &[1u8; 32]),
            &(rate as i128),
        );
        self.gov.cast_vote(&self.old_admin, &id, &true);
        advance(&self.env, 100, VOTING_PERIOD_SECS + 1);
        self.gov.execute_proposal(&id);
        let p = self.gov.get_proposal(&id);
        assert_eq!(p.status, ProposalStatus::Passed);
        (id, p.eta_ledger)
    }

    fn reach(&self, eta: u32) {
        let now = self.env.ledger().sequence();
        if now < eta {
            advance(&self.env, eta - now, 10);
        }
    }
}

// ---------------------------------------------------------------------------
// Issue #1388 fixtures
// ---------------------------------------------------------------------------

/// A deliberately thin insurance-pool mock whose only job is to *count* the
/// enrollment probe and the claim call, so we can prove the superseded pool
/// receives none after the configured pointer changes. It holds no tokens.
#[contract]
struct RecordingPool;

#[contractimpl]
impl RecordingPool {
    pub fn interface_version(_env: Env) -> u32 {
        insurance_pool::INSURANCE_INTERFACE_VERSION
    }

    pub fn is_enrolled(env: Env, _lp: Address) -> bool {
        let n: u32 = env
            .storage()
            .instance()
            .get(&Symbol::new(&env, "enroll_calls"))
            .unwrap_or(0);
        env.storage()
            .instance()
            .set(&Symbol::new(&env, "enroll_calls"), &(n + 1));
        true
    }

    pub fn claim(env: Env, _invoice_id: u64, _lp: Address) -> i128 {
        let n: u32 = env
            .storage()
            .instance()
            .get(&Symbol::new(&env, "claim_calls"))
            .unwrap_or(0);
        env.storage()
            .instance()
            .set(&Symbol::new(&env, "claim_calls"), &(n + 1));
        RECORDING_PAYOUT
    }

    pub fn enroll(_env: Env, _lp: Address) {}
    pub fn deposit_premium(_env: Env, _lp: Address, _amount: i128) {}
    pub fn get_pool_balance(_env: Env) -> i128 {
        0
    }

    pub fn enroll_calls(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&Symbol::new(&env, "enroll_calls"))
            .unwrap_or(0)
    }

    pub fn claim_calls(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&Symbol::new(&env, "claim_calls"))
            .unwrap_or(0)
    }
}

/// A pool that reports the LP as enrolled but rejects every `claim`, used to
/// prove the default path stays closed without partially crediting anyone.
#[contract]
struct RejectingPool;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
enum RejectError {
    Rejected = 1,
}

#[contractimpl]
impl RejectingPool {
    pub fn interface_version(_env: Env) -> u32 {
        insurance_pool::INSURANCE_INTERFACE_VERSION
    }

    pub fn is_enrolled(env: Env, _lp: Address) -> bool {
        let n: u32 = env
            .storage()
            .instance()
            .get(&Symbol::new(&env, "enroll_calls"))
            .unwrap_or(0);
        env.storage()
            .instance()
            .set(&Symbol::new(&env, "enroll_calls"), &(n + 1));
        true
    }

    pub fn claim(env: Env, _invoice_id: u64, _lp: Address) -> i128 {
        // Fail before writing any state: the rejected invocation (and any
        // credit it might attempt) rolls back entirely.
        panic_with_error!(&env, RejectError::Rejected);
    }

    pub fn enroll(_env: Env, _lp: Address) {}
    pub fn deposit_premium(_env: Env, _lp: Address, _amount: i128) {}
    pub fn get_pool_balance(_env: Env) -> i128 {
        0
    }

    pub fn enroll_calls(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&Symbol::new(&env, "enroll_calls"))
            .unwrap_or(0)
    }
}

/// `set_insurance_pool` is rate-limited (120 ledgers); space consecutive calls.
fn advance_past_rate_limit(g: &Gov) {
    advance(&g.env, 150, 1_500);
}

/// Seed the ILN contract's pooled reserve so `claim_default` refunds can be
/// paid out rather than escrowed ([NE-2]); mirrors `crate::test::setup`.
fn seed_iln_reserve(g: &Gov) {
    StellarAssetClient::new(&g.env, &g.usdc).mint(&g.iln.address, &(INVOICE_AMOUNT * 100));
}

fn set_timestamp(g: &Gov, ts: u64) {
    let mut info = g.env.ledger().get();
    info.timestamp = ts;
    g.env.ledger().set(info);
}

/// Submit and fully fund a fresh invoice, leaving it `Funded` (active) with an
/// explicit due date — the fixture the rotation tests act on.
fn open_and_fund(
    g: &Gov,
    funder: &Address,
    freelancer: &Address,
    payer: &Address,
    due_date: u64,
) -> u64 {
    let id = g.iln.submit_invoice(
        freelancer,
        payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &g.usdc,
        &ReferralCode::None,
    );
    g.iln.fund_invoice(funder, &id, &INVOICE_AMOUNT, &false);
    id
}

#[test]
fn g1_old_admin_key_cannot_bypass_governance() {
    let g = setup();
    g.env.mock_auths(&[MockAuth {
        address: &g.old_admin,
        invoke: &MockAuthInvoke {
            contract: &g.iln.address,
            fn_name: "update_fee_rate",
            args: (999_u32,).into_val(&g.env),
            sub_invokes: &[],
        },
    }]);
    assert!(g.iln.try_update_fee_rate(&999).is_err());
    assert_eq!(g.fee_rate(), 0);
}

#[test]
fn g2_governance_applies_a_change_only_after_vote_and_timelock() {
    let g = setup();
    let (id, eta) = g.pass_fee_proposal(400);
    assert_eq!(g.fee_rate(), 0);

    g.reach(eta);
    assert_eq!(
        g.gov.try_execute_proposal(&id),
        Err(Ok(GovernanceError::TimelockNotExpired))
    );
    g.reach(eta + 1);
    g.gov.execute_proposal(&id);
    assert_eq!(g.fee_rate(), 400);
    assert_eq!(
        g.gov.try_execute_proposal(&id),
        Err(Ok(GovernanceError::ProposalAlreadyExecuted))
    );
}

#[test]
fn g3_governance_cannot_push_a_parameter_past_the_contract_bound() {
    // A proposal can pass its vote, but ILN still rejects an out-of-range fee
    // (finding F-01). The proposal stays `Passed` and nothing changes.
    let g = setup();
    let (id, eta) = g.pass_fee_proposal(10_001);
    g.reach(eta + 1);
    g.gov.execute_proposal(&id);
    assert_eq!(g.gov.get_proposal(&id).status, ProposalStatus::Passed);
    assert_eq!(g.fee_rate(), 0);
}

#[test]
fn g4_emergency_pause_holds_execution_without_shortening_the_timelock() {
    let g = setup();
    let (id, eta) = g.pass_fee_proposal(400);

    // While the proposal is scheduled, the admin cannot shorten the timelock.
    assert_eq!(g.gov.get_max_scheduled_eta(), eta);
    assert_eq!(
        g.gov
            .try_set_execution_delay(&g.old_admin, &(EXECUTION_DELAY - 1)),
        Err(Ok(GovernanceError::DelayReductionBypassesScheduled))
    );

    let imposter = Address::generate(&g.env);
    assert_eq!(
        g.gov.try_pause(&imposter),
        Err(Ok(GovernanceError::Unauthorized))
    );

    g.gov.pause(&g.old_admin);
    g.reach(eta + 1);
    assert_eq!(
        g.gov.try_execute_proposal(&id),
        Err(Ok(GovernanceError::ContractPaused))
    );
    assert_eq!(g.fee_rate(), 0);

    g.gov.unpause(&g.old_admin);
    g.gov.execute_proposal(&id);
    assert_eq!(g.fee_rate(), 400);
}

/// #1388 (AC 1–3): rotating the configured insurance-pool address while an
/// invoice is active routes the later default claim (enrollment + claim) to the
/// new pool, leaves the superseded pool with no further call, and does not
/// replay a claim or duplicate compensation.
#[test]
fn g5_default_claim_follows_the_rotated_insurance_pool() {
    let g = setup();
    let funder = Address::generate(&g.env);
    let freelancer = Address::generate(&g.env);
    let payer = Address::generate(&g.env);
    StellarAssetClient::new(&g.env, &g.usdc).mint(&funder, &(INVOICE_AMOUNT * 4));
    seed_iln_reserve(&g);

    // Old pool: a recording mock so every enrollment probe and claim is
    // observable. Reuse the ILN contract as its admin, like the real pool.
    let old_pool_id = g.env.register_contract(None, RecordingPool);
    let old_pool = RecordingPoolClient::new(&g.env, &old_pool_id);
    g.iln.set_insurance_pool(&old_pool_id);
    assert_eq!(g.iln.get_insurance_pool(), Some(old_pool_id.clone()));

    // Invoice #1 defaults while the OLD pool is live: it records exactly one
    // enrollment probe and one claim, proving the fixture is exercised.
    let due1 = g.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let id1 = open_and_fund(&g, &funder, &freelancer, &payer, due1);
    set_timestamp(&g, due1 + 1);
    g.iln.claim_default(&funder, &id1);
    assert_eq!(g.iln.get_invoice(&id1).status, InvoiceStatus::Defaulted);
    assert_eq!(old_pool.enroll_calls(), 1);
    assert_eq!(old_pool.claim_calls(), 1);

    // New pool: the REAL pool so its balance and `is_claimed` flag are the
    // single source of truth for the claim outcome.
    let new_pool_id = Address::generate(&g.env);
    let new_pool = InsurancePoolClient::new(&g.env, &new_pool_id);
    g.env.register_at(&new_pool_id, InsurancePool, (g.iln.address.clone(), COVERAGE_CAP, g.usdc.clone(), Address::generate(&g.env),));
    new_pool.deposit_premium(&funder, &PREMIUM);
    assert!(new_pool.is_enrolled(&funder));
    assert_eq!(new_pool.get_pool_balance(), PREMIUM);

    // Invoice #2 is active (Funded, not yet defaulted) when the pointer moves.
    let due2 = g.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let id2 = open_and_fund(&g, &funder, &freelancer, &payer, due2);
    assert_eq!(g.iln.get_invoice(&id2).status, InvoiceStatus::Funded);

    advance_past_rate_limit(&g);
    g.iln.set_insurance_pool(&new_pool_id);
    assert_eq!(g.iln.get_insurance_pool(), Some(new_pool_id.clone()));

    set_timestamp(&g, due2 + 1);
    g.iln.claim_default(&funder, &id2);

    // The new pool received the enrollment probe and the claim, and its own
    // state reflects the payout it made.
    assert!(new_pool.is_claimed(&id2));
    assert_eq!(new_pool.get_pool_balance(), 0);
    assert_eq!(g.iln.get_invoice(&id2).status, InvoiceStatus::Defaulted);

    // The superseded pool recorded NO enrollment or claim call after the
    // pointer changed — its counters are exactly where invoice #1 left them.
    assert_eq!(old_pool.enroll_calls(), 1);
    assert_eq!(old_pool.claim_calls(), 1);

    // No replay / no duplicate compensation: a second default claim is
    // rejected and the new pool's balance is untouched.
    assert_eq!(
        g.iln.try_claim_default(&funder, &id2),
        Err(Ok(ContractError::InvoiceDefaulted))
    );
    assert_eq!(new_pool.get_pool_balance(), 0);
}

/// #1388 (AC 4): a rejecting replacement pool leaves the default operation in
/// its committed core state without partially crediting either pool.
#[test]
fn g6_rejecting_replacement_pool_leaves_clean_state_without_partial_credit() {
    let g = setup();
    let funder = Address::generate(&g.env);
    let freelancer = Address::generate(&g.env);
    let payer = Address::generate(&g.env);
    StellarAssetClient::new(&g.env, &g.usdc).mint(&funder, &(INVOICE_AMOUNT * 4));
    seed_iln_reserve(&g);

    // Superseded pool (recording) — must never see the later default.
    let old_pool_id = g.env.register_contract(None, RecordingPool);
    let old_pool = RecordingPoolClient::new(&g.env, &old_pool_id);
    g.iln.set_insurance_pool(&old_pool_id);

    // Replacement pool rejects every claim.
    let reject_id = g.env.register_contract(None, RejectingPool);
    let reject_pool = RejectingPoolClient::new(&g.env, &reject_id);

    let due = g.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let id = open_and_fund(&g, &funder, &freelancer, &payer, due);

    // Rotate while the invoice is active, then trigger the default claim.
    advance_past_rate_limit(&g);
    g.iln.set_insurance_pool(&reject_id);
    set_timestamp(&g, due + 1);

    // The core default still completes: the optional insurance top-up is
    // isolated, so a rejecting replacement cannot revert the whole claim.
    g.iln.claim_default(&funder, &id);

    // The replacement pool was genuinely consulted (enrollment probe ran) ...
    assert_eq!(reject_pool.enroll_calls(), 1);
    // ... yet it credited nobody (its failed claim rolled back to a clean
    // state) and the superseded pool was never called.
    assert_eq!(reject_pool.get_pool_balance(), 0);
    assert_eq!(old_pool.enroll_calls(), 0);
    assert_eq!(old_pool.claim_calls(), 0);

    // The core keeps a committed, non-partial default.
    assert_eq!(g.iln.get_invoice(&id).status, InvoiceStatus::Defaulted);
}

/// #1388: with no pool configured, the default claim is a clean core-only
/// operation (no insurance probe, no error).
#[test]
fn g7_default_claim_without_a_configured_pool_is_core_only() {
    let g = setup();
    let funder = Address::generate(&g.env);
    let freelancer = Address::generate(&g.env);
    let payer = Address::generate(&g.env);
    StellarAssetClient::new(&g.env, &g.usdc).mint(&funder, &(INVOICE_AMOUNT * 2));
    seed_iln_reserve(&g);

    assert_eq!(g.iln.get_insurance_pool(), None);

    let due = g.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let id = open_and_fund(&g, &funder, &freelancer, &payer, due);
    set_timestamp(&g, due + 1);

    g.iln.claim_default(&funder, &id);
    assert_eq!(g.iln.get_invoice(&id).status, InvoiceStatus::Defaulted);
    assert_eq!(g.iln.get_insurance_pool(), None);
}
