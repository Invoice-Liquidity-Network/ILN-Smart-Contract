//! Issue #1356 — bounded multi-invoice read endpoint (`get_invoices_batch`).
#![cfg(test)]

use super::*;
use crate::test::{setup, TestEnv};
use soroban_sdk::{testutils::Ledger, vec};

const AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

fn submit(t: &TestEnv) -> u64 {
    let now = t.env.ledger().timestamp();
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(now + DUE_DATE_OFFSET),
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    )
}

#[test]
fn preserves_input_order_and_represents_a_missing_id_as_none() {
    let t = setup();
    let id1 = submit(&t);
    let id2 = submit(&t);
    let missing = id2 + 1_000_000;

    let result = t.contract.get_invoices_batch(&vec![&t.env, missing, id2, id1]);

    assert_eq!(result.len(), 3);
    assert_eq!(result.get(0).unwrap(), None, "unknown id resolves to None, not dropped");
    assert_eq!(result.get(1).unwrap().unwrap().id, id2);
    assert_eq!(result.get(2).unwrap().unwrap().id, id1);
}

#[test]
fn empty_input_returns_an_explicit_empty_result() {
    let t = setup();
    let result = t.contract.get_invoices_batch(&vec![&t.env]);
    assert_eq!(result.len(), 0);
}

#[test]
fn duplicate_ids_resolve_independently_at_each_position() {
    let t = setup();
    let id = submit(&t);

    let result = t.contract.get_invoices_batch(&vec![&t.env, id, id, id]);

    assert_eq!(result.len(), 3);
    for i in 0..3 {
        assert_eq!(result.get(i).unwrap().unwrap().id, id);
    }
}

#[test]
fn a_request_at_the_cap_succeeds() {
    let t = setup();
    let id = submit(&t);
    let mut ids: Vec<u64> = Vec::new(&t.env);
    for _ in 0..crate::constants::MAX_BATCH_READ_INVOICES {
        ids.push_back(id);
    }

    let result = t.contract.get_invoices_batch(&ids);

    assert_eq!(result.len(), crate::constants::MAX_BATCH_READ_INVOICES);
}

#[test]
fn a_request_one_above_the_cap_fails_before_processing_the_list() {
    let t = setup();
    // Not even a real invoice id — if the cap check ran after processing
    // started, this would still have to resolve every entry first.
    let mut ids: Vec<u64> = Vec::new(&t.env);
    for i in 0..(crate::constants::MAX_BATCH_READ_INVOICES + 1) {
        ids.push_back(i as u64);
    }

    let result = t.contract.try_get_invoices_batch(&ids);

    assert_eq!(result, Err(Ok(ContractError::BatchTooLarge)));
}
