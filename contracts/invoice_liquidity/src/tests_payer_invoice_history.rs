//! Issue #1354 — payer-scoped invoice history (`list_invoices_by_payer`).
#![cfg(test)]

use super::*;
use crate::test::{setup, TestEnv};
use soroban_sdk::testutils::{Address as _, Ledger};

const AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

fn submit_for(t: &TestEnv, freelancer: &Address, payer: &Address) -> u64 {
    let now = t.env.ledger().timestamp();
    t.contract.submit_invoice(
        freelancer,
        payer,
        &AMOUNT,
        &(now + DUE_DATE_OFFSET),
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    )
}

#[test]
fn a_submitted_invoice_is_discoverable_by_its_payer() {
    let t = setup();
    let id = submit_for(&t, &t.freelancer, &t.payer);

    let page = t.contract.list_invoices_by_payer(&t.payer, &0, &50);

    assert_eq!(page.len(), 1);
    assert_eq!(page.get(0).unwrap().id, id);
}

#[test]
fn a_payer_with_no_invoices_returns_an_explicit_empty_page() {
    let t = setup();
    let stranger = Address::generate(&t.env);

    let page = t.contract.list_invoices_by_payer(&stranger, &0, &50);

    assert_eq!(page.len(), 0);
}

#[test]
fn a_page_size_of_zero_returns_an_explicit_empty_page_deterministically() {
    let t = setup();
    submit_for(&t, &t.freelancer, &t.payer);

    let page = t.contract.list_invoices_by_payer(&t.payer, &0, &0);

    assert_eq!(page.len(), 0);
}

#[test]
fn adjacent_pages_cover_every_id_exactly_once_in_creation_order() {
    let t = setup();
    let mut expected_ids = std::vec::Vec::new();
    for _ in 0..5 {
        expected_ids.push(submit_for(&t, &t.freelancer, &t.payer));
    }

    let page_size = 2u32;
    let mut seen = std::vec::Vec::new();
    let mut page_index = 0u32;
    loop {
        let page = t.contract.list_invoices_by_payer(&t.payer, &page_index, &page_size);
        if page.is_empty() {
            break;
        }
        for invoice in page.iter() {
            seen.push(invoice.id);
        }
        page_index += 1;
    }

    assert_eq!(seen, expected_ids, "no duplicate or skipped ids across pages");
}

#[test]
fn two_different_payers_do_not_see_each_others_invoices() {
    let t = setup();
    let other_payer = Address::generate(&t.env);
    let id_for_payer = submit_for(&t, &t.freelancer, &t.payer);
    let id_for_other = submit_for(&t, &t.freelancer, &other_payer);

    let page_for_payer = t.contract.list_invoices_by_payer(&t.payer, &0, &50);
    let page_for_other = t.contract.list_invoices_by_payer(&other_payer, &0, &50);

    assert_eq!(page_for_payer.len(), 1);
    assert_eq!(page_for_payer.get(0).unwrap().id, id_for_payer);
    assert_eq!(page_for_other.len(), 1);
    assert_eq!(page_for_other.get(0).unwrap().id, id_for_other);
}

#[test]
fn the_invoice_remains_in_the_payer_index_after_a_terminal_transition() {
    let t = setup();
    let id = submit_for(&t, &t.freelancer, &t.payer);

    t.contract.fund_invoice(&t.funder, &id, &AMOUNT, &false);
    t.contract.mark_paid(&id, &AMOUNT);
    assert_eq!(t.contract.get_invoice(&id).status, InvoiceStatus::Paid);

    let page = t.contract.list_invoices_by_payer(&t.payer, &0, &50);
    assert_eq!(page.len(), 1, "a terminal (Paid) invoice must not be pruned from the payer index");
    assert_eq!(page.get(0).unwrap().id, id);
}

#[test]
fn submit_invoices_batch_also_populates_the_payer_index() {
    let t = setup();
    let now = t.env.ledger().timestamp();
    let params = soroban_sdk::vec![
        &t.env,
        InvoiceParams {
            freelancer: t.freelancer.clone(),
            payer: t.payer.clone(),
            amount: AMOUNT,
            due_date: now + DUE_DATE_OFFSET,
            discount_rate: DISCOUNT_RATE,
            token: t.token.address.clone(),
            referral_code: ReferralCode::None,
        },
        InvoiceParams {
            freelancer: t.freelancer.clone(),
            payer: t.payer.clone(),
            amount: AMOUNT,
            due_date: now + DUE_DATE_OFFSET,
            discount_rate: DISCOUNT_RATE,
            token: t.token.address.clone(),
            referral_code: ReferralCode::None,
        },
    ];

    let ids = t.contract.submit_invoices_batch(&params);

    let page = t.contract.list_invoices_by_payer(&t.payer, &0, &50);
    assert_eq!(page.len(), 2);
    assert_eq!(page.get(0).unwrap().id, ids.get(0).unwrap());
    assert_eq!(page.get(1).unwrap().id, ids.get(1).unwrap());
}
