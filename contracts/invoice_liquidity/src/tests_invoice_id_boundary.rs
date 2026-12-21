//! Issue #1369 — invoice-id allocation at the `u64` boundary.
//!
//! `next_invoice_id` (`invoice.rs`) is the single allocator `submit_invoice`
//! drives. It reads the instance counter `StorageKey::NextInvoiceId` (the id
//! to hand out next), returns it, and stores `id + 1` through a **checked**
//! add. Ordinary lifecycle tests never approach the top of the id space, so
//! nothing pinned the cases that matter there: the final valid identifier is
//! handed out at most once, and once the counter saturates the allocation
//! fails with the documented overflow error without mutating anything.
//!
//! The counter is driven directly through `write_next_invoice_id` — the same
//! storage helper `submit_invoice` uses — so the property is independent of
//! token, auth and event plumbing, and every failure replays deterministically
//! from the generated starting value.

#![cfg(test)]

use super::*;
use crate::invoice::{read_next_invoice_id, write_next_invoice_id};
use proptest::prelude::*;
use soroban_sdk::testutils::Address as _;

/// Register a bare contract so `env.as_contract` gives the allocator a real
/// instance-storage namespace to act on.
fn register_contract(env: &Env) -> Address {
    let usdc = env
        .register_stellar_asset_contract_v2(Address::generate(env))
        .address();
    let xlm = env
        .register_stellar_asset_contract_v2(Address::generate(env))
        .address();
    env.register(
        InvoiceLiquidityContract,
        (Address::generate(env), usdc, Address::generate(env), xlm),
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Drain the allocator from a starting counter at the very top of the
    /// `u64` range and assert the boundary behaviour.
    ///
    /// `start` is bounded to the last four ids so shrinking always lands on
    /// the boundary itself and every case is replayable from `start` alone.
    #[test]
    fn prop_allocation_at_u64_boundary_is_side_effect_free(start in (u64::MAX - 3)..=u64::MAX) {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = register_contract(&env);

        env.as_contract(&contract_id, || {
            write_next_invoice_id(&env, start);

            // Drain allocations until the checked add overflows.
            let mut successes: u64 = 0;
            let mut last_ok: u64 = 0;
            loop {
                let before = read_next_invoice_id(&env);
                match next_invoice_id(&env) {
                    Ok(id) => {
                        // The allocator returns the stored counter unchanged
                        // and advances it by exactly one.
                        assert_eq!(id, before);
                        assert_eq!(read_next_invoice_id(&env), id + 1);
                        last_ok = id;
                        successes += 1;
                    }
                    Err(err) => {
                        // The only documented failure at the boundary.
                        assert_eq!(err, ContractError::ArithmeticOverflow);
                        // A rejected allocation leaves the counter untouched.
                        assert_eq!(read_next_invoice_id(&env), before);
                        break;
                    }
                }
            }

            if start < u64::MAX {
                // The run reaches the final valid identifier exactly once
                // and saturates the counter there.
                assert!(successes >= 1);
                assert_eq!(last_ok, u64::MAX - 1);
            } else {
                // Starting already saturated: nothing is allocatable.
                assert_eq!(successes, 0);
            }

            // Whatever the path, the final valid id can never exceed u64::MAX-1
            // and the counter rests on u64::MAX.
            assert!(last_ok <= u64::MAX - 1);
            assert_eq!(read_next_invoice_id(&env), u64::MAX);

            // Repeated failed allocations must not increment the counter or
            // leave an invoice record for the overflowing id.
            let frozen = read_next_invoice_id(&env);
            for _ in 0..3 {
                assert_eq!(next_invoice_id(&env), Err(ContractError::ArithmeticOverflow));
                assert_eq!(read_next_invoice_id(&env), frozen);
            }
            assert!(!invoice_exists(&env, u64::MAX));
        });
    }
}

/// Control case: in the ordinary range the allocator hands out consecutive,
/// unique identifiers and leaves the counter one past the last one.
#[test]
fn test_normal_range_allocates_consecutive_unique_ids() {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = register_contract(&env);

    env.as_contract(&contract_id, || {
        write_next_invoice_id(&env, 1);
        assert_eq!(next_invoice_id(&env), Ok(1));
        assert_eq!(next_invoice_id(&env), Ok(2));
        assert_eq!(next_invoice_id(&env), Ok(3));
        assert_eq!(read_next_invoice_id(&env), 4);
    });
}
