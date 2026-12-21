#![cfg(test)]

//! Issue #1448: golden raw-XDR snapshot of every iln_governance event.

#[path = "../../tests/event_snapshot.rs"]
mod event_snapshot;

use super::*;
use crate::test::setup;
use event_snapshot::EventRecorder;
use soroban_sdk::testutils::Ledger;

fn advance_seq(env: &Env, delta: u32) {
    env.ledger().set_sequence_number(env.ledger().sequence() + delta);
}

fn past_voting(env: &Env) {
    env.ledger()
        .set_timestamp(env.ledger().timestamp() + VOTING_PERIOD_SECS + 1);
}

#[test]
fn event_snapshot_iln_governance() {
    let t = setup();
    let env = &t.env;
    let gov = &t.contract;
    let mut rec = EventRecorder::new(&[&gov.address]);

    // Constructor events were emitted inside setup(); re-deploy a second
    // instance to capture them.
    let fresh = env.register(
        GovContract,
        (
            t.iln_contract.clone(),
            t.iln_contract.clone(),
            t.rep_contract.address.clone(),
            t.gov_token.address.clone(),
            t.admin.clone(),
            10_000_i128,
        ),
    );
    let mut fresh_rec = EventRecorder::new(&[&fresh]);
    fresh_rec.capture(env, "constructor");

    gov.set_max_delegation_depth(&5);
    rec.capture(env, "set_max_delegation_depth");
    gov.set_gov_token_total_supply(&10_000);
    rec.capture(env, "set_gov_token_total_supply");
    gov.set_min_quorum_bps(&1_000);
    rec.capture(env, "set_min_quorum_bps");
    gov.set_min_proposal_balance(&500);
    rec.capture(env, "set_min_proposal_balance");
    gov.set_quadratic_voting_enabled(&false);
    rec.capture(env, "set_quadratic_voting_enabled");
    gov.set_execution_delay(&t.admin, &2);
    rec.capture(env, "set_execution_delay");
    gov.set_min_proposal_deposit(&100);
    rec.capture(env, "set_min_proposal_deposit");

    gov.delegate_votes(&t.voter_b, &t.voter_a);
    rec.capture(env, "delegate_votes");
    gov.undelegate_votes(&t.voter_b);
    rec.capture(env, "undelegate_votes");

    // A proposal that passes and executes (reputation_bonus params).
    let id = gov.create_proposal(
        &t.proposer,
        &ProposalAction::UpdateReputationBonusParams(65, 120, 60),
        &BytesN::from_array(env, &[1u8; 32]),
        &0_i128,
    );
    rec.capture(env, "create_proposal");
    gov.cast_vote(&t.voter_a, &id, &true);
    rec.capture(env, "cast_vote");
    past_voting(env);
    gov.execute_proposal(&id);
    rec.capture(env, "execute_proposal_pass");
    advance_seq(env, 3);
    gov.execute_proposal(&id);
    rec.capture(env, "execute_proposal_execute");

    // A proposal that is vetoed.
    let veto_id = gov.create_proposal(
        &t.proposer,
        &ProposalAction::UpdateFeeRate(300),
        &BytesN::from_array(env, &[2u8; 32]),
        &0_i128,
    );
    rec.capture(env, "create_proposal_2");
    gov.configure_veto_multisig(&soroban_sdk::vec![env, t.admin.clone()], &1);
    rec.capture(env, "configure_veto_multisig");
    gov.veto_proposal(&t.admin, &veto_id, &BytesN::from_array(env, &[3u8; 32]));
    rec.capture(env, "veto_proposal");
    // Issue #981: retiring the veto needs an active timelock.
    gov.set_execution_delay(&t.admin, &MIN_ACTIVE_TIMELOCK_LEDGERS);
    rec.capture(env, "set_execution_delay_2");
    gov.disable_veto_power();
    rec.capture(env, "disable_veto_power");

    fresh_rec.assert_matches(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/event_snapshots/iln_governance_constructor.txt"
    ));
    rec.assert_matches(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/event_snapshots/iln_governance.txt"
    ));
}
