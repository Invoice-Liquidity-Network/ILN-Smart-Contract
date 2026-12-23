//! Issue #1438: every locked entry point goes through
//! `access::with_reentrancy_lock`, so the lock is clear after every
//! successful call (including the early-return partial `mark_paid`) and a
//! nested call into a locked entry point still fails with `Reentrancy`.

#![cfg(test)]

use crate::access::{is_reentrancy_locked, lock_reentrancy, unlock_reentrancy, with_reentrancy_lock};
use crate::test::{setup, TestEnv};
use crate::{ContractError, InvoiceStatus, ReferralCode};
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    Address, BytesN,
};

const AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

fn lock_is_clear(t: &TestEnv) -> bool {
    t.env
        .as_contract(&t.contract.address, || !is_reentrancy_locked(&t.env))
}

fn submit(t: &TestEnv) -> u64 {
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    )
}

fn funded(t: &TestEnv) -> u64 {
    let id = submit(t);
    t.contract.fund_invoice(&t.funder, &id, &AMOUNT, &false);
    id
}

fn advance_rate_limit(t: &TestEnv) {
    let mut info = t.env.ledger().get();
    info.sequence_number += crate::constants::ECONOMIC_PARAM_COOLDOWN_LEDGERS as u32 + 1;
    t.env.ledger().set(info);
}

/// One success-path call per locked entry point. Each case runs on a fresh
/// environment and asserts the lock is clear afterwards.
#[test]
fn lock_is_clear_after_every_locked_entry_point_succeeds() {
    let cases: [(&str, fn(&TestEnv)); 8] = [
        ("fund_invoice (partial)", |t| {
            let id = submit(t);
            t.contract.fund_invoice(&t.funder, &id, &(AMOUNT / 2), &false);
        }),
        ("fund_invoice (full)", |t| {
            funded(t);
        }),
        ("cancel_invoice", |t| {
            let id = submit(t);
            t.contract.cancel_invoice(&id);
        }),
        ("mark_paid (partial, early return)", |t| {
            let id = funded(t);
            t.contract.mark_paid(&id, &(AMOUNT / 2));
            assert_eq!(t.contract.get_invoice(&id).status, InvoiceStatus::Funded);
        }),
        ("mark_paid (full)", |t| {
            let id = funded(t);
            t.contract.mark_paid(&id, &AMOUNT);
            assert_eq!(t.contract.get_invoice(&id).status, InvoiceStatus::Paid);
        }),
        ("claim_default", |t| {
            let id = funded(t);
            let mut ledger = t.env.ledger().get();
            ledger.timestamp += DUE_DATE_OFFSET + 1;
            t.env.ledger().set(ledger);
            t.contract.claim_default(&t.funder, &id);
        }),
        ("resolve_dispute", |t| {
            let id = funded(t);
            t.contract
                .dispute_invoice(&id, &BytesN::from_array(&t.env, &[1u8; 32]));
            t.contract
                .resolve_dispute(&id, &BytesN::from_array(&t.env, &[2u8; 32]), &2);
        }),
        ("claim_pending_payout", |t| {
            // A frozen fee recipient gets its fee escrowed at settlement,
            // then claims it once re-authorized.
            let sac = StellarAssetClient::new(&t.env, &t.token.address);
            t.contract.update_fee_rate(&100);
            advance_rate_limit(t);
            let treasury = Address::generate(&t.env);
            t.contract.set_fee_recipient(&treasury);
            sac.set_authorized(&treasury, &false);
            let id = funded(t);
            t.contract.mark_paid(&id, &AMOUNT);
            sac.set_authorized(&treasury, &true);
            assert_eq!(
                t.contract.claim_pending_payout(&treasury, &t.token.address),
                AMOUNT / 100
            );
        }),
    ];

    for (name, run) in cases.iter() {
        let t = setup();
        run(&t);
        assert!(lock_is_clear(&t), "lock left set after {}", name);
    }
}

/// A call made while the lock is held (what a re-entrant callback would
/// observe) fails with `Reentrancy` on every locked entry point — before
/// any other check, including the pause check.
#[test]
fn locked_entry_points_reject_while_lock_is_held() {
    let t = setup();
    let id = funded(&t);
    t.contract.pause();

    t.env.as_contract(&t.contract.address, || {
        lock_reentrancy(&t.env).unwrap();
    });

    // The `try_*` wrappers do not agree on their `Ok` payload —
    // `fund_invoice` and the cancel/mark/claim entry points return `()`,
    // `claim_pending_payout` returns `i128` — so the expected error is
    // spelled out per call instead of bound once to a shared `r`.
    macro_rules! rejected {
        ($call:expr) => {
            assert_eq!($call, Err(Ok(ContractError::Reentrancy)));
        };
    }

    rejected!(t.contract.try_fund_invoice(&t.funder, &id, &AMOUNT, &false));
    rejected!(t.contract.try_cancel_invoice(&id));
    rejected!(t.contract.try_mark_paid(&id, &AMOUNT));
    rejected!(t.contract.try_claim_default(&t.funder, &id));
    rejected!(
        t.contract
            .try_resolve_dispute(&id, &BytesN::from_array(&t.env, &[2u8; 32]), &2)
    );
    rejected!(t.contract.try_claim_pending_payout(&t.funder, &t.token.address));

    t.env.as_contract(&t.contract.address, || {
        unlock_reentrancy(&t.env);
    });
    assert!(lock_is_clear(&t));
}

/// A nested entry into a locked section fails with `Reentrancy`, and the
/// outer section still clears the lock when it returns.
#[test]
fn nested_with_reentrancy_lock_returns_reentrancy() {
    let t = setup();
    t.env.as_contract(&t.contract.address, || {
        let outer = with_reentrancy_lock(&t.env, || {
            assert!(is_reentrancy_locked(&t.env));
            let inner = with_reentrancy_lock(&t.env, || Ok(()));
            assert_eq!(inner, Err(ContractError::Reentrancy));
            Ok(7u32)
        });
        assert_eq!(outer, Ok(7));
        assert!(!is_reentrancy_locked(&t.env));
    });
}

/// The wrapper clears the lock on `Err` too, so it never depends on the
/// host rolling back the lock write.
#[test]
fn with_reentrancy_lock_clears_lock_on_error() {
    let t = setup();
    t.env.as_contract(&t.contract.address, || {
        let res: Result<(), ContractError> =
            with_reentrancy_lock(&t.env, || Err(ContractError::InvalidAmount));
        assert_eq!(res, Err(ContractError::InvalidAmount));
        assert!(!is_reentrancy_locked(&t.env));
    });
}
