//! Issue #1370 — durable aggregate counters survive invoice-record archival.
//!
//! Invoice records are persistent keyed entries with an explicit TTL policy
//! (`save_invoice` extends `InvoiceCore`/`InvoiceMetadata` to the ~2M-ledger
//! target), while the cumulative protocol counters (`TotalInvoices`,
//! `TotalFunded`, `TotalPaid`) live under their own persistent keys written by
//! `increment_total_*`. `get_contract_stats` reads those counters directly — it
//! never scans the per-invoice records. This test pins that independence: once
//! a record is no longer directly queryable, the lifetime totals are still
//! exactly what they were before, with no decrement and no double count.
//!
//! The mock test host does not model ledger-close eviction of persistent
//! entries, so the archive step is simulated by removing the record's keys —
//! from the contract's point of view an entry evicted by TTL lapse and one
//! explicitly removed are indistinguishable (both read as absent). The write
//! path's TTL extension is asserted separately so the test is explicit that
//! archival only happens after the extension lapses, not spontaneously.

#![cfg(test)]

use super::*;
use soroban_sdk::testutils::storage::Persistent as _;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    Address, Env,
};

const INVOICE_AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30; // 30 days

/// The TTL-extension *threshold* `save_invoice` uses: while an entry's
/// remaining TTL is below this, a write tops it up. Archival therefore only
/// follows a lapse, never a write.
const INVOICE_TTL_THRESHOLD_LEDGERS: u32 = 1_000_000;

struct DurableCounterEnv {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    token_address: Address,
    freelancer: Address,
    payer: Address,
    funder: Address,
}

fn setup() -> DurableCounterEnv {
    let env = Env::default();
    env.mock_all_auths();

    let usdc_admin = Address::generate(&env);
    let usdc_id = env.register_stellar_asset_contract_v2(usdc_admin.clone());
    let usdc_address = usdc_id.address();
    let token_admin = StellarAssetClient::new(&env, &usdc_address);

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let funder = Address::generate(&env);

    token_admin.mint(&funder, &1_000_000_000_000);
    token_admin.mint(&payer, &1_000_000_000_000);

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    let xlm_admin = Address::generate(&env);
    let xlm_address = env.register_stellar_asset_contract_v2(xlm_admin).address();
    let eurc_address = Address::generate(&env);

    env.register_at(&contract_id, InvoiceLiquidityContract, (usdc_admin.clone(), usdc_address.clone(), eurc_address.clone(), xlm_address.clone(),));

    let mut ledger = env.ledger().get();
    ledger.timestamp = 1_700_000_000;
    ledger.sequence_number = 100;
    env.ledger().set(ledger);

    DurableCounterEnv {
        env,
        contract,
        token_address: usdc_address,
        freelancer,
        payer,
        funder,
    }
}

fn submit(t: &DurableCounterEnv) -> u64 {
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token_address,
        &ReferralCode::None,
    )
}

fn advance_ledgers(env: &Env, delta: u32) {
    let mut info = env.ledger().get();
    info.sequence_number += delta;
    info.timestamp += u64::from(delta) * 5;
    env.ledger().set(info);
}

/// Archival reproduction: remove every key class any invoice write format
/// could have populated (`Invoice` legacy monolithic, `InvoiceCore` +
/// `InvoiceMetadata` split). The read path then sees the record as absent.
fn simulate_invoice_record_archived(t: &DurableCounterEnv, id: u64) {
    t.env.as_contract(&t.contract.address, || {
        t.env.storage().persistent().remove(&StorageKey::Invoice(id));
        t.env
            .storage()
            .persistent()
            .remove(&StorageKey::InvoiceCore(id));
        t.env
            .storage()
            .persistent()
            .remove(&StorageKey::InvoiceMetadata(id));
    });
}

fn invoice_ttl(t: &DurableCounterEnv, id: u64) -> u32 {
    t.env.as_contract(&t.contract.address, || {
        t.env
            .storage()
            .persistent()
            .get_ttl(&StorageKey::Invoice(id))
    })
}

/// Archival is a *lapse*, not a spontaneous event: a freshly written invoice
/// record carries the extended TTL, so it survives ordinary ledger
/// advancement until that TTL actually runs out.
#[test]
fn test_invoice_write_extends_ttl_so_archival_requires_lapse() {
    let t = setup();
    let id = submit(&t);

    let ttl = invoice_ttl(&t, id);
    assert!(
        ttl >= INVOICE_TTL_THRESHOLD_LEDGERS,
        "a written invoice record must carry at least the {INVOICE_TTL_THRESHOLD_LEDGERS}-ledger TTL, got {ttl}"
    );

    // Advance the ledger but stay well inside the extended TTL: the record is
    // still returned, proving archival is not triggered by advancement alone.
    advance_ledgers(&t.env, INVOICE_TTL_THRESHOLD_LEDGERS - 1);
    assert!(
        t.contract.try_get_invoice(&id).is_ok(),
        "record must remain queryable while its TTL is unexpired"
    );
}

#[test]
fn test_durable_counters_survive_invoice_record_archival() {
    let t = setup();

    // ── Mixed set: one unpaid, one funded, one funded-and-paid. ──────────
    let unpaid_id = submit(&t); // invoice-created only
    let funded_id = submit(&t);
    t.contract
        .fund_invoice(&t.funder, &funded_id, &INVOICE_AMOUNT, &false);
    let paid_id = submit(&t);
    t.contract
        .fund_invoice(&t.funder, &paid_id, &INVOICE_AMOUNT, &false);
    t.contract.mark_paid(&paid_id, &INVOICE_AMOUNT);

    let before = t.contract.get_contract_stats();
    assert_eq!(before.total_invoices, 3, "three invoices created");
    assert_eq!(before.total_funded, 2, "two invoices fully funded");
    assert_eq!(before.total_paid, 1, "one invoice settled");

    // Deterministic advancement past the invoice TTL extension target. On the
    // mock host this does not evict persistent entries, so the records are
    // still present here — archival is simulated explicitly below.
    advance_ledgers(&t.env, INVOICE_TTL_THRESHOLD_LEDGERS + 1);
    assert!(t.contract.try_get_invoice(&unpaid_id).is_ok());
    assert!(t.contract.try_get_invoice(&funded_id).is_ok());
    assert!(t.contract.try_get_invoice(&paid_id).is_ok());

    // ── Archive every record and confirm it is no longer returned. ───────
    for id in [unpaid_id, funded_id, paid_id] {
        simulate_invoice_record_archived(&t, id);
        assert_eq!(
            t.contract.try_get_invoice(&id),
            Err(Ok(ContractError::InvoiceNotFound)),
            "an archived record must no longer be returned by the storage query"
        );
    }

    // ── Independent cumulative counters are unchanged (no drift). ────────
    let after = t.contract.get_contract_stats();
    assert_eq!(after.total_invoices, before.total_invoices);
    assert_eq!(after.total_funded, before.total_funded);
    assert_eq!(after.total_paid, before.total_paid);

    // ── The submitter index is likewise independent of the record. ───────
    let indexed = t.env.as_contract(&t.contract.address, || {
        crate::invoice::get_submitter_invoices(&t.env, &t.freelancer)
    });
    assert_eq!(
        indexed.len(),
        3,
        "the submitter index must retain its ids after record archival"
    );
}
