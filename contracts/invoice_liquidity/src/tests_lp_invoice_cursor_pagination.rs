#![cfg(test)]

//! Issue #1355 — cursor-based pagination for `list_invoices_by_lp`.
//!
//! `get_lp_invoices` is a live index: `add_invoice_to_lp` appends,
//! `remove_invoice_from_lp` rebuilds by filtering (preserving the relative
//! order of survivors). These tests verify `list_invoices_by_lp_cursor`
//! advances through that live index without skipping or repeating entries
//! across mutation, and that its one unrecoverable case — the cursor's own
//! entry disappearing — is rejected rather than guessed at.

use super::*;
use crate::invoice::{LpInvoiceCursor, LP_INVOICE_CURSOR_VERSION};
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    Address, Env,
};

const INVOICE_AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

struct T {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    usdc: Address,
    freelancer: Address,
    payer: Address,
    lp: Address,
    lp_other: Address,
}

fn setup() -> T {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let usdc_id = env.register_stellar_asset_contract_v2(admin.clone());
    let usdc_addr = usdc_id.address();
    let token_admin = StellarAssetClient::new(&env, &usdc_addr);

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let lp = Address::generate(&env);
    let lp_other = Address::generate(&env);

    token_admin.mint(&payer, &(INVOICE_AMOUNT * 100));
    token_admin.mint(&lp, &(INVOICE_AMOUNT * 100));
    token_admin.mint(&lp_other, &(INVOICE_AMOUNT * 100));

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);
    token_admin.mint(&contract.address, &(INVOICE_AMOUNT * 1000));

    let eurc_id = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let xlm_id = env.register_stellar_asset_contract_v2(Address::generate(&env));
    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), usdc_addr.clone(), eurc_id.address(), xlm_id.address(),));

    let mut ledger = env.ledger().get();
    ledger.timestamp = 1_700_000_000;
    env.ledger().set(ledger);

    T {
        env,
        contract,
        usdc: usdc_addr,
        freelancer,
        payer,
        lp,
        lp_other,
    }
}

/// Submits and fully funds one invoice by `lp`, appending it to `lp`'s
/// `LpInvoices` index. Returns the invoice id.
fn submit_and_fund(t: &T, lp: &Address) -> u64 {
    let due = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let id = t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due,
        &DISCOUNT_RATE,
        &t.usdc,
        &ReferralCode::None,
    );
    t.contract.fund_invoice(lp, &id, &INVOICE_AMOUNT, &false);
    id
}

#[test]
fn unchanged_list_pages_are_ordered_non_overlapping_and_cover_every_invoice_once() {
    let t = setup();
    let ids: std::vec::Vec<u64> = (0..5).map(|_| submit_and_fund(&t, &t.lp)).collect();

    let page1 = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &None, &2);
    assert_eq!(page1.invoices.len(), 2);
    assert_eq!(page1.invoices.get(0).unwrap().id, ids[0]);
    assert_eq!(page1.invoices.get(1).unwrap().id, ids[1]);
    assert!(page1.next_cursor.to_option().is_some());

    let page2 = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &page1.next_cursor.to_option(), &2);
    assert_eq!(page2.invoices.len(), 2);
    assert_eq!(page2.invoices.get(0).unwrap().id, ids[2]);
    assert_eq!(page2.invoices.get(1).unwrap().id, ids[3]);
    assert!(page2.next_cursor.to_option().is_some());

    let page3 = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &page2.next_cursor.to_option(), &2);
    assert_eq!(page3.invoices.len(), 1);
    assert_eq!(page3.invoices.get(0).unwrap().id, ids[4]);
    assert_eq!(page3.next_cursor.to_option(), None, "cursor is exhausted after the last page");

    // Covered every invoice exactly once, in order.
    let all: std::vec::Vec<u64> = [page1, page2, page3]
        .iter()
        .flat_map(|p| p.invoices.iter().map(|inv| inv.id))
        .collect();
    assert_eq!(all, ids);
}

#[test]
fn removing_an_earlier_entry_between_pages_does_not_skip_or_repeat_later_entries() {
    let t = setup();
    let ids: std::vec::Vec<u64> = (0..4).map(|_| submit_and_fund(&t, &t.lp)).collect();

    // First page: just the first entry.
    let page1 = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &None, &1);
    assert_eq!(page1.invoices.get(0).unwrap().id, ids[0]);
    let cursor = page1.next_cursor.to_option().unwrap();
    assert_eq!(cursor.last_invoice_id, ids[0]);

    // Transfer away an entry that is *after* the cursor but before the next
    // page's natural boundary — this shifts later indices down by one.
    t.contract
        .transfer_lp_position(&ids[1], &t.lp_other);

    // Resuming from the same cursor must still see ids[2] and ids[3], not
    // re-see ids[1] (now owned by lp_other) and not skip ids[2]/ids[3].
    let page2 = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &Some(cursor), &10);
    let remaining: std::vec::Vec<u64> = page2.invoices.iter().map(|inv| inv.id).collect();
    assert_eq!(remaining, std::vec![ids[2], ids[3]]);
    assert_eq!(page2.next_cursor.to_option(), None);
}

#[test]
fn the_cursors_own_entry_disappearing_is_rejected_not_guessed() {
    let t = setup();
    let ids: std::vec::Vec<u64> = (0..3).map(|_| submit_and_fund(&t, &t.lp)).collect();

    let page1 = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &None, &2);
    let cursor = page1.next_cursor.to_option().unwrap();
    assert_eq!(cursor.last_invoice_id, ids[1]);

    // The cursor's own entry (ids[1]) is transferred away before the next
    // page is requested — there is no safe resume point.
    t.contract
        .transfer_lp_position(&ids[1], &t.lp_other);

    let res = t
        .contract
        .try_list_invoices_by_lp_cursor(&t.lp, &Some(cursor), &10);
    assert_eq!(res, Err(Ok(ContractError::StaleCursor)));

    // Restarting from the beginning is always safe.
    let restarted = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &None, &10);
    let remaining: std::vec::Vec<u64> = restarted.invoices.iter().map(|inv| inv.id).collect();
    assert_eq!(remaining, std::vec![ids[0], ids[2]]);
}

#[test]
fn rejects_a_cursor_with_an_incompatible_version() {
    let t = setup();
    submit_and_fund(&t, &t.lp);

    let bad_cursor = LpInvoiceCursor {
        version: LP_INVOICE_CURSOR_VERSION + 1,
        last_invoice_id: 0,
    };
    let res = t
        .contract
        .try_list_invoices_by_lp_cursor(&t.lp, &Some(bad_cursor), &10);
    assert_eq!(res, Err(Ok(ContractError::IncompatibleCursorVersion)));
}

#[test]
fn zero_page_size_returns_empty_and_echoes_the_cursor_back_unchanged() {
    let t = setup();
    submit_and_fund(&t, &t.lp);

    let cursor = Some(LpInvoiceCursor {
        version: LP_INVOICE_CURSOR_VERSION,
        last_invoice_id: 7,
    });
    let page = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &cursor, &0);
    assert_eq!(page.invoices.len(), 0);
    assert_eq!(page.next_cursor.to_option(), cursor);
}

#[test]
fn an_above_maximum_page_size_is_clamped_not_rejected() {
    let t = setup();
    let ids: std::vec::Vec<u64> = (0..3).map(|_| submit_and_fund(&t, &t.lp)).collect();

    let page = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &None, &10_000);
    let got: std::vec::Vec<u64> = page.invoices.iter().map(|inv| inv.id).collect();
    assert_eq!(got, ids);
    assert_eq!(page.next_cursor.to_option(), None);
}

#[test]
fn an_lp_with_no_invoices_gets_an_empty_first_page() {
    let t = setup();
    let page = t
        .contract
        .list_invoices_by_lp_cursor(&t.lp, &None, &10);
    assert_eq!(page.invoices.len(), 0);
    assert_eq!(page.next_cursor.to_option(), None);
}
