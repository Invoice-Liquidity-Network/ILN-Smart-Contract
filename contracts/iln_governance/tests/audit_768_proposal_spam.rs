//! Issue #768 — governance proposal spam-resistance stress test.
//!
//! Pins the cost model in `docs/governance-proposal-spam-cost.md`: the
//! `MinProposalBalance` gate is not consumed by proposing, so it does not
//! scale with the number of proposals. The per-proposer cooldown bounds one
//! wallet to one proposal per window, and the forfeitable deposit makes a
//! multi-wallet flood cost real funds per proposal.

mod common;

use common::*;
use iln_governance::{GovernanceError, ProposalAction, ProposalStatus, MAX_PROPOSAL_COOLDOWN_SECS};
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    Address,
};

const SPAM_COUNT: u32 = 100;
/// Cooldown recommended for mainnet: one voting period.
const COOLDOWN: u64 = VOTING_PERIOD_SECS;

fn try_propose(h: &Harness, proposer: &Address) -> Result<u64, GovernanceError> {
    match h.gov.try_create_proposal(
        proposer,
        &ProposalAction::UpdateFeeRate(200),
        &hash(&h.env, 1),
        &200_i128,
    ) {
        Ok(Ok(id)) => Ok(id),
        Err(Ok(e)) => Err(e),
        other => panic!("unexpected result: {other:?}"),
    }
}

/// Walks every `list_proposals` page (capped at 20 per page) the way the
/// `/governance` list does, counting active proposals.
fn active_proposals(h: &Harness) -> (u32, u32) {
    let (mut total, mut pages) = (0, 0);
    let mut cursor = None;
    loop {
        let page = h
            .gov
            .list_proposals(&Some(ProposalStatus::Active), &cursor, &20);
        if page.is_empty() {
            return (total, pages);
        }
        total += page.len();
        pages += 1;
        cursor = Some(page.last().unwrap().id);
    }
}

fn advance_secs(h: &Harness, secs: u64) {
    let mut ledger = h.env.ledger().get();
    ledger.timestamp += secs;
    h.env.ledger().set(ledger);
}

// ── Cost model: the balance gate alone ───────────────────────────────────────

/// With the defaults, one wallet holding exactly `MinProposalBalance` floods
/// governance with 100 proposals in a single ledger, keeps every token, and
/// pushes any honest proposal five list pages deep.
#[test]
fn default_config_lets_one_wallet_flood_for_free() {
    let h = setup();
    assert_eq!(h.gov.get_proposal_cooldown(), 0);
    assert_eq!(h.gov.get_min_proposal_deposit(), 0);

    for i in 0..SPAM_COUNT {
        assert_eq!(try_propose(&h, &h.proposer), Ok(u64::from(i) + 1));
    }
    assert_eq!(active_proposals(&h), (SPAM_COUNT, SPAM_COUNT / 20));
    assert_eq!(h.token.balance(&h.proposer), PROPOSER_BALANCE);
}

/// Raising `MinProposalBalance` does not help on its own: a single balance is
/// passed between 100 wallets, each of which clears the live-balance gate.
#[test]
fn recycled_balance_clears_the_gate_from_many_wallets() {
    let h = setup();
    h.gov.set_proposal_cooldown(&COOLDOWN);

    let mut holder = h.proposer.clone();
    for i in 0..SPAM_COUNT {
        assert_eq!(try_propose(&h, &holder), Ok(u64::from(i) + 1));
        let next = Address::generate(&h.env);
        h.token.transfer(&holder, &next, &PROPOSER_BALANCE);
        holder = next;
    }
    assert_eq!(active_proposals(&h), (SPAM_COUNT, SPAM_COUNT / 20));
    // The whole flood was funded by one MinProposalBalance, still intact.
    assert_eq!(h.token.balance(&holder), PROPOSER_BALANCE);
}

// ── Mitigation: per-proposer cooldown ────────────────────────────────────────

#[test]
fn cooldown_caps_a_single_wallet_at_one_proposal_per_window() {
    let h = setup();
    h.gov.set_proposal_cooldown(&COOLDOWN);

    assert_eq!(try_propose(&h, &h.proposer), Ok(1));
    for _ in 1..SPAM_COUNT {
        assert_eq!(
            try_propose(&h, &h.proposer),
            Err(GovernanceError::ProposalCooldownActive)
        );
    }
    assert_eq!(active_proposals(&h), (1, 1));
}

#[test]
fn cooldown_boundary_is_inclusive_at_last_plus_cooldown() {
    let h = setup();
    h.gov.set_proposal_cooldown(&COOLDOWN);
    assert_eq!(h.gov.get_next_proposal_allowed_at(&h.proposer), None);

    assert_eq!(try_propose(&h, &h.proposer), Ok(1));
    let next = START_TIMESTAMP + COOLDOWN;
    assert_eq!(h.gov.get_next_proposal_allowed_at(&h.proposer), Some(next));

    advance_secs(&h, COOLDOWN - 1);
    assert_eq!(
        try_propose(&h, &h.proposer),
        Err(GovernanceError::ProposalCooldownActive)
    );

    advance_secs(&h, 1);
    assert_eq!(try_propose(&h, &h.proposer), Ok(2));
    assert_eq!(
        h.gov.get_next_proposal_allowed_at(&h.proposer),
        Some(next + COOLDOWN)
    );
}

#[test]
fn cooldown_is_per_address() {
    let h = setup();
    h.gov.set_proposal_cooldown(&COOLDOWN);
    let other = Address::generate(&h.env);
    h.token_admin.mint(&other, &PROPOSER_BALANCE);

    assert_eq!(try_propose(&h, &h.proposer), Ok(1));
    assert_eq!(try_propose(&h, &other), Ok(2));
    assert_eq!(
        h.gov.get_next_proposal_allowed_at(&other),
        Some(START_TIMESTAMP + COOLDOWN)
    );
}

/// A rejected creation must not start the proposer's cooldown.
#[test]
fn failed_creation_does_not_start_the_cooldown() {
    let h = setup();
    h.gov.set_proposal_cooldown(&COOLDOWN);
    let poor = Address::generate(&h.env);
    h.token_admin.mint(&poor, &(PROPOSER_BALANCE - 1));

    assert_eq!(
        try_propose(&h, &poor),
        Err(GovernanceError::InsufficientProposerBalance)
    );
    assert_eq!(h.gov.get_next_proposal_allowed_at(&poor), None);

    h.token_admin.mint(&poor, &1);
    assert!(try_propose(&h, &poor).is_ok());
}

/// Proposals made while the cooldown was off still count once it is enabled.
#[test]
fn enabling_the_cooldown_applies_to_recent_proposers() {
    let h = setup();
    assert_eq!(try_propose(&h, &h.proposer), Ok(1));
    assert_eq!(try_propose(&h, &h.proposer), Ok(2));

    h.gov.set_proposal_cooldown(&COOLDOWN);
    assert_eq!(
        try_propose(&h, &h.proposer),
        Err(GovernanceError::ProposalCooldownActive)
    );

    // Disabling it lifts the block again.
    h.gov.set_proposal_cooldown(&0);
    assert_eq!(h.gov.get_next_proposal_allowed_at(&h.proposer), None);
    assert_eq!(try_propose(&h, &h.proposer), Ok(3));
}

#[test]
fn set_proposal_cooldown_enforces_the_ceiling() {
    let h = setup();
    assert_eq!(
        h.gov
            .try_set_proposal_cooldown(&(MAX_PROPOSAL_COOLDOWN_SECS + 1)),
        Err(Ok(GovernanceError::InvalidProposalCooldown))
    );
    assert_eq!(h.gov.get_proposal_cooldown(), 0);

    h.gov.set_proposal_cooldown(&MAX_PROPOSAL_COOLDOWN_SECS);
    assert_eq!(h.gov.get_proposal_cooldown(), MAX_PROPOSAL_COOLDOWN_SECS);
}

#[test]
fn set_proposal_cooldown_requires_iln_contract_auth() {
    let h = setup();
    h.env.set_auths(&[]);
    assert!(h.gov.try_set_proposal_cooldown(&COOLDOWN).is_err());
    assert_eq!(h.gov.get_proposal_cooldown(), 0);
}

// ── Mitigation: deposit makes a multi-wallet flood cost real funds ───────────

/// With cooldown and deposit both on, recycling one balance no longer works:
/// each wallet's deposit is escrowed, so 100 proposals lock 100 deposits.
#[test]
fn deposit_scales_flood_cost_linearly_with_proposal_count() {
    let h = setup();
    const DEPOSIT: i128 = 500;
    h.gov.set_proposal_cooldown(&COOLDOWN);
    h.gov.set_min_proposal_balance(&PROPOSER_BALANCE);
    h.gov.set_min_proposal_deposit(&DEPOSIT);

    let per_wallet = PROPOSER_BALANCE + DEPOSIT;
    for i in 0..SPAM_COUNT {
        let wallet = Address::generate(&h.env);
        h.token_admin.mint(&wallet, &per_wallet);
        assert_eq!(try_propose(&h, &wallet), Ok(u64::from(i) + 1));
        assert_eq!(h.token.balance(&wallet), PROPOSER_BALANCE);
        // The deposit stays escrowed and the wallet is rate-limited.
        assert_eq!(
            try_propose(&h, &wallet),
            Err(GovernanceError::ProposalCooldownActive)
        );
    }
    assert_eq!(
        h.token.balance(&h.gov.address),
        DEPOSIT * i128::from(SPAM_COUNT)
    );
}
