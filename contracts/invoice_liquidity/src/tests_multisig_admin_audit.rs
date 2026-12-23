//! Issue #1439: the multisig admin path (`execute_proposal`) writes to the
//! admin action audit log and shares cooldown keys with the direct-admin
//! path. Emergency pause/unpause is cooldown-exempt on both paths.

#![cfg(test)]

use crate::access::AdminActionRecord;
use crate::test::{setup, TestEnv};
use crate::ContractError;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    Address, Symbol, Vec,
};

struct Ms {
    t: TestEnv,
    s1: Address,
    s2: Address,
    s3: Address,
}

/// 2-of-3 multisig on top of the standard fixture.
fn setup_ms() -> Ms {
    let t = setup();
    let s1 = Address::generate(&t.env);
    let s2 = Address::generate(&t.env);
    let s3 = Address::generate(&t.env);
    let mut signers = Vec::new(&t.env);
    signers.push_back(s1.clone());
    signers.push_back(s2.clone());
    signers.push_back(s3.clone());
    t.contract.initialize_multisig_admin(&signers, &2);
    Ms { t, s1, s2, s3 }
}

/// s1 proposes (counts as an approval), s2 signs; returns the proposal id.
fn approve(ms: &Ms, id: u64) -> u64 {
    ms.t.contract.sign_proposal(&ms.s2, &id);
    id
}

fn latest(ms: &Ms) -> AdminActionRecord {
    ms.t.contract.get_recent_admin_actions(&1).get(0).unwrap()
}

fn sym(ms: &Ms, name: &str) -> Symbol {
    Symbol::new(&ms.t.env, name)
}

fn fee_rate(ms: &Ms) -> u32 {
    ms.t.env.as_contract(&ms.t.contract.address, || {
        ms.t.env
            .storage()
            .instance()
            .get(&crate::storage::DataKey::FeeRate)
            .unwrap_or(0)
    })
}

fn advance_economic_cooldown(ms: &Ms) {
    let mut info = ms.t.env.ledger().get();
    info.sequence_number += crate::constants::ECONOMIC_PARAM_COOLDOWN_LEDGERS as u32 + 1;
    ms.t.env.ledger().set(info);
}

/// Execute `id` as s3 (not an approver) and assert the log entry it adds.
fn execute_and_assert_logged(ms: &Ms, id: u64, action: &str) {
    ms.t.contract.execute_proposal(&ms.s3, &id);
    let rec = latest(ms);
    assert_eq!(rec.action, sym(ms, action), "action name for {}", action);
    assert_eq!(rec.admin, ms.s3, "executor is the recorded actor");
    let origin = ms
        .t
        .contract
        .get_admin_action_origin(&rec.seq)
        .expect("multisig entries carry an origin");
    assert_eq!(origin.seq, rec.seq);
    assert_eq!(origin.proposal_id, id);
    assert_eq!(origin.executor, ms.s3);
    assert_eq!(origin.signer_count, 2);
}

#[test]
fn every_multisig_proposal_kind_is_logged() {
    let ms = setup_ms();
    let c = &ms.t.contract;

    let id = approve(&ms, c.propose_pause(&ms.s1));
    execute_and_assert_logged(&ms, id, "pause");

    let id = approve(&ms, c.propose_unpause(&ms.s1));
    execute_and_assert_logged(&ms, id, "unpause");

    let id = approve(&ms, c.propose_set_fee_rate(&ms.s1, &150));
    execute_and_assert_logged(&ms, id, "update_fee_rate");

    let id = approve(&ms, c.propose_set_max_discount(&ms.s1, &2_000));
    execute_and_assert_logged(&ms, id, "update_max_discount");

    let id = approve(&ms, c.propose_remove_token(&ms.s1, &ms.t.token.address));
    execute_and_assert_logged(&ms, id, "remove_token");

    let new_signer = Address::generate(&ms.t.env);
    let id = approve(&ms, c.propose_rotate_signer(&ms.s1, &ms.s3, &new_signer));
    execute_and_assert_logged(&ms, id, "rotate_signer");

    let mut signers = Vec::new(&ms.t.env);
    signers.push_back(ms.s1.clone());
    signers.push_back(ms.s2.clone());
    signers.push_back(ms.s3.clone());
    let id = approve(&ms, c.propose_update_multisig(&ms.s1, &signers, &2));
    execute_and_assert_logged(&ms, id, "update_multisig");
}

#[test]
fn direct_admin_entries_have_no_multisig_origin() {
    let ms = setup_ms();
    ms.t.contract.update_fee_rate(&100);
    let rec = latest(&ms);
    assert_eq!(rec.action, sym(&ms, "update_fee_rate"));
    assert_eq!(ms.t.contract.get_admin_action_origin(&rec.seq), None);
}

#[test]
fn direct_then_multisig_fee_change_in_one_window_is_rate_limited() {
    let ms = setup_ms();
    let c = &ms.t.contract;
    c.update_fee_rate(&100);

    let id = approve(&ms, c.propose_set_fee_rate(&ms.s1, &200));
    assert_eq!(
        c.try_execute_proposal(&ms.s3, &id),
        Err(Ok(ContractError::RateLimited))
    );
    assert_eq!(fee_rate(&ms), 100);

    // The rejected execution rolled back, so the proposal is still pending
    // and executes once the shared cooldown has elapsed.
    advance_economic_cooldown(&ms);
    c.execute_proposal(&ms.s3, &id);
    assert_eq!(fee_rate(&ms), 200);
}

#[test]
fn multisig_then_direct_fee_change_in_one_window_is_rate_limited() {
    let ms = setup_ms();
    let c = &ms.t.contract;

    let id = approve(&ms, c.propose_set_fee_rate(&ms.s1, &200));
    c.execute_proposal(&ms.s3, &id);

    assert_eq!(c.try_update_fee_rate(&300), Err(Ok(ContractError::RateLimited)));
    assert_eq!(fee_rate(&ms), 200);

    advance_economic_cooldown(&ms);
    c.update_fee_rate(&300);
    assert_eq!(fee_rate(&ms), 300);
}

#[test]
fn two_multisig_fee_changes_in_one_window_are_rate_limited() {
    let ms = setup_ms();
    let c = &ms.t.contract;

    let first = approve(&ms, c.propose_set_fee_rate(&ms.s1, &200));
    c.execute_proposal(&ms.s3, &first);

    let second = approve(&ms, c.propose_set_fee_rate(&ms.s1, &300));
    assert_eq!(
        c.try_execute_proposal(&ms.s3, &second),
        Err(Ok(ContractError::RateLimited))
    );
}

#[test]
fn max_discount_cooldown_is_shared_across_paths() {
    let ms = setup_ms();
    let c = &ms.t.contract;
    c.update_max_discount(&2_000);

    let id = approve(&ms, c.propose_set_max_discount(&ms.s1, &2_500));
    assert_eq!(
        c.try_execute_proposal(&ms.s3, &id),
        Err(Ok(ContractError::RateLimited))
    );
}

#[test]
fn emergency_pause_is_cooldown_exempt_on_both_paths() {
    let ms = setup_ms();
    let c = &ms.t.contract;

    // Alternate paths repeatedly inside a single ledger: none is throttled.
    c.pause();
    let id = approve(&ms, c.propose_unpause(&ms.s1));
    c.execute_proposal(&ms.s3, &id);
    let id = approve(&ms, c.propose_pause(&ms.s1));
    c.execute_proposal(&ms.s3, &id);
    c.unpause();
    c.pause();
    assert!(c.is_paused());

    // ... and every one of them is in the audit log, newest first.
    let log = c.get_recent_admin_actions(&5);
    let names: std::vec::Vec<Symbol> = log.iter().map(|r| r.action).collect();
    assert_eq!(
        names,
        std::vec![
            sym(&ms, "pause"),
            sym(&ms, "unpause"),
            sym(&ms, "pause"),
            sym(&ms, "unpause"),
            sym(&ms, "pause"),
        ]
    );
    assert_eq!(c.get_admin_action_origin(&log.get(0).unwrap().seq), None);
    assert!(c
        .get_admin_action_origin(&log.get(2).unwrap().seq)
        .is_some());
}
