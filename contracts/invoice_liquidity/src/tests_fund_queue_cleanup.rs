//! Issue #1440 — fund-queue state is cleared inline on cancel / expire, and
//! `recover_fund_queue` still reclaims state left behind by legacy invoices.
//!
//! Queue keys covered (the full set `clear_fund_queue_state` removes):
//!  - `FundQueue(id)`
//!  - `QueueResolution(id)`
//!  - `FundQueueOpenedAt(id)`

#![cfg(test)]

use super::*;
use crate::storage::DataKey;
use crate::test::setup;
use soroban_sdk::testutils::{Address as _, Events as _, Ledger as _};

const INVOICE_AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

fn submit(t: &crate::test::TestEnv) -> u64 {
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    )
}

fn advance_ledgers(env: &Env, delta: u32) {
    let mut info = env.ledger().get();
    info.sequence_number += delta;
    info.timestamp += u64::from(delta) * 5;
    env.ledger().set(info);
}

/// Join with two LPs and resolve, so all three queue keys exist.
fn open_and_resolve_queue(t: &crate::test::TestEnv, id: u64) {
    let lp2 = Address::generate(&t.env);
    t.contract.join_fund_queue(&t.funder, &id);
    t.contract.join_fund_queue(&lp2, &id);
    advance_ledgers(&t.env, QUEUE_DELAY_LEDGERS);
    t.contract.resolve_fund_queue(&id);
}

/// `(FundQueue, QueueResolution, FundQueueOpenedAt)` presence.
fn queue_keys(t: &crate::test::TestEnv, id: u64) -> (bool, bool, bool) {
    t.env.as_contract(&t.contract.address, || {
        let s = t.env.storage().persistent();
        (
            s.has(&DataKey::FundQueue(id)),
            s.has(&DataKey::QueueResolution(id)),
            s.has(&DataKey::FundQueueOpenedAt(id)),
        )
    })
}

fn last_call_emitted(t: &crate::test::TestEnv, topic: &str) -> bool {
    t.env
        .events()
        .all()
        .events()
        .iter()
        .any(|e| std::format!("{:?}", e).contains(topic))
}

#[test]
fn test_cancel_pending_clears_every_queue_key() {
    let t = setup();
    let id = submit(&t);
    open_and_resolve_queue(&t, id);
    assert_eq!(queue_keys(&t, id), (true, true, true));

    t.contract.cancel_invoice(&id);
    assert!(last_call_emitted(&t, "fund_queue_recovered"));

    assert_eq!(queue_keys(&t, id), (false, false, false));
    assert_eq!(t.contract.get_invoice(&id).status, InvoiceStatus::Cancelled);
}

#[test]
fn test_cancel_partially_funded_clears_queue_keys() {
    let t = setup();
    let id = submit(&t);
    t.contract.join_fund_queue(&t.funder, &id);
    advance_ledgers(&t.env, QUEUE_DELAY_LEDGERS);
    t.contract.resolve_fund_queue(&id);
    t.contract
        .fund_invoice(&t.funder, &id, &(INVOICE_AMOUNT / 2), &false);
    assert_eq!(
        t.contract.get_invoice(&id).status,
        InvoiceStatus::PartiallyFunded
    );

    t.contract.cancel_invoice(&id);

    assert_eq!(queue_keys(&t, id), (false, false, false));
}

#[test]
fn test_expire_clears_every_queue_key() {
    let t = setup();
    let id = submit(&t);
    open_and_resolve_queue(&t, id);

    let mut info = t.env.ledger().get();
    info.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(info);

    t.contract.expire_invoice(&id);
    assert!(last_call_emitted(&t, "fund_queue_recovered"));

    assert_eq!(queue_keys(&t, id), (false, false, false));
    assert_eq!(t.contract.get_invoice(&id).status, InvoiceStatus::Expired);
}

#[test]
fn test_cancel_without_queue_emits_no_recovery_event() {
    let t = setup();
    let id = submit(&t);

    t.contract.cancel_invoice(&id);

    assert!(!last_call_emitted(&t, "fund_queue_recovered"));
    assert_eq!(queue_keys(&t, id), (false, false, false));
}

/// Invoices cancelled before inline cleanup still carry their queue keys.
/// Reproduce that by writing the keys back after cancellation.
#[test]
fn test_recover_fund_queue_purges_legacy_cancelled_invoice() {
    let t = setup();
    let id = submit(&t);
    t.contract.cancel_invoice(&id);

    t.env.as_contract(&t.contract.address, || {
        let mut queue = soroban_sdk::Vec::new(&t.env);
        queue.push_back(crate::invoice::LpFundRequest {
            lp: t.funder.clone(),
            score: 50,
        });
        crate::storage::save_fund_queue(&t.env, id, &queue);
        crate::storage::save_queue_resolution(&t.env, id, &t.funder);
        crate::storage::try_set_fund_queue_opened_at(&t.env, id);
    });
    assert_eq!(queue_keys(&t, id), (true, true, true));

    assert!(t.contract.recover_fund_queue(&id));
    assert!(last_call_emitted(&t, "fund_queue_recovered"));
    assert_eq!(queue_keys(&t, id), (false, false, false));

    // Idempotent: nothing left to purge.
    assert!(!t.contract.recover_fund_queue(&id));
}

#[test]
fn test_recover_fund_queue_purges_after_full_funding() {
    let t = setup();
    let id = submit(&t);
    t.contract.join_fund_queue(&t.funder, &id);
    advance_ledgers(&t.env, QUEUE_DELAY_LEDGERS);
    t.contract.resolve_fund_queue(&id);
    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    assert!(t.contract.recover_fund_queue(&id));
    assert_eq!(queue_keys(&t, id), (false, false, false));
}

#[test]
fn test_recover_fund_queue_rejects_live_queue() {
    let t = setup();
    let id = submit(&t);
    t.contract.join_fund_queue(&t.funder, &id);

    assert_eq!(
        t.contract.try_recover_fund_queue(&id),
        Err(Ok(ContractError::FundQueueStillActive))
    );
    assert_eq!(queue_keys(&t, id), (true, false, true));
}

#[test]
fn test_recover_fund_queue_unknown_invoice() {
    let t = setup();
    assert_eq!(
        t.contract.try_recover_fund_queue(&999),
        Err(Ok(ContractError::InvoiceNotFound))
    );
}

/// Resource envelope: clearing three persistent keys adds a bounded amount of
/// work to `cancel_invoice`. Prints `BENCHMARK` lines in the same format as
/// `tests_benchmarks.rs`.
#[test]
fn benchmark_cancel_invoice_with_and_without_queue() {
    fn measure_cancel(with_queue: bool) -> (u64, u64) {
        let t = setup();
        let id = submit(&t);
        if with_queue {
            open_and_resolve_queue(&t, id);
        }
        let mut budget = t.env.cost_estimate().budget();
        budget.reset_unlimited();
        t.contract.cancel_invoice(&id);
        (budget.cpu_instruction_cost(), budget.memory_bytes_cost())
    }

    let (cpu_plain, mem_plain) = measure_cancel(false);
    let (cpu_queue, mem_queue) = measure_cancel(true);
    std::println!("BENCHMARK cancel_invoice cpu={cpu_plain} mem={mem_plain}");
    std::println!("BENCHMARK cancel_invoice_with_queue cpu={cpu_queue} mem={mem_queue}");

    // Documented envelope (docs/benchmarks.md): queue cleanup costs at most
    // 50% on top of a plain cancel.
    assert!(cpu_queue <= cpu_plain + cpu_plain / 2, "cpu {cpu_queue} vs {cpu_plain}");
    assert!(mem_queue <= mem_plain + mem_plain / 2, "mem {mem_queue} vs {mem_plain}");
}
