#![cfg(test)]

//! Issue #1448: golden raw-XDR snapshot of every insurance_pool event.

#[path = "../../tests/event_snapshot.rs"]
mod event_snapshot;

use super::*;
use event_snapshot::EventRecorder;
use soroban_sdk::testutils::{Address as _, Ledger};
use soroban_sdk::token::StellarAssetClient;

const UPGRADE_PROBE_WASM: &[u8] = include_bytes!("../../tests/fixtures/upgrade_probe.wasm");

#[test]
fn event_snapshot_insurance_pool() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let admin = Address::generate(&env);
    let authority = Address::generate(&env);
    let token = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let minter = StellarAssetClient::new(&env, &token);
    let id = env.register(
        InsurancePool,
        (admin.clone(), 1_000_i128, token.clone(), authority),
    );
    let pool = InsurancePoolClient::new(&env, &id);
    let mut rec = EventRecorder::new(&[&id]);
    rec.capture(&env, "constructor");

    let lp = Address::generate(&env);
    let payer = Address::generate(&env);
    minter.mint(&lp, &1_000_000);

    pool.enroll(&lp);
    rec.capture(&env, "enroll");
    pool.deposit_premium(&lp, &500);
    rec.capture(&env, "deposit_premium");
    pool.set_backstop_funding_bps(&2_000);
    rec.capture(&env, "set_backstop_funding_bps");
    pool.deposit_premium(&lp, &1_000);
    rec.capture(&env, "deposit_premium_with_backstop_share");
    pool.top_up_backstop(&lp, &300);
    rec.capture(&env, "top_up_backstop");

    pool.propose_coverage_change(&2_000);
    rec.capture(&env, "propose_coverage_change");
    pool.cancel_coverage_change();
    rec.capture(&env, "cancel_coverage_change");
    pool.propose_coverage_change(&1_500);
    env.ledger()
        .set_timestamp(env.ledger().timestamp() + TIMELOCK_DELAY_SECONDS + 1);
    pool.execute_coverage_change();
    rec.capture(&env, "execute_coverage_change");

    let new_admin = Address::generate(&env);
    pool.propose_admin_transfer(&new_admin);
    rec.capture(&env, "propose_admin_transfer");
    pool.cancel_admin_transfer();
    rec.capture(&env, "cancel_admin_transfer");

    pool.set_coverage_via_governance(&1_200);
    rec.capture(&env, "set_coverage_via_governance");
    pool.set_premium_rate_via_governance(&600);
    rec.capture(&env, "set_premium_rate_via_governance");
    pool.set_balance_cap(&10_000_000);
    rec.capture(&env, "set_balance_cap");
    pool.set_review_window_seconds(&0);
    rec.capture(&env, "set_review_window_seconds");
    pool.submit_claim_evidence(&7, &BytesN::from_array(&env, &[9u8; 32]));
    rec.capture(&env, "submit_claim_evidence");
    // Currently fails with Error(Auth, ExistingValue) (pre-existing; see the
    // failing pair_* tests), so it emits nothing. Kept so the snapshot
    // records `pair_def` once that is fixed.
    let _ = pool.try_record_pair_default(&lp, &payer);
    rec.capture(&env, "record_pair_default");

    // Trip the solvency breaker with a claim, then restore and reset it.
    pool.set_min_reserve_ratio_bps(&9_000);
    rec.capture(&env, "set_min_reserve_ratio_bps");
    pool.claim(&7, &lp);
    rec.capture(&env, "claim");
    pool.top_up_backstop(&lp, &100_000);
    let _ = pool.try_reset_solvency_circuit();
    rec.capture(&env, "reset_solvency_circuit");

    pool.propose_admin_transfer(&new_admin);
    env.ledger()
        .set_timestamp(env.ledger().timestamp() + TIMELOCK_DELAY_SECONDS + 1);
    pool.execute_admin_transfer();
    rec.capture(&env, "execute_admin_transfer");

    let hash = env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM);
    pool.set_upgrade_authority(&admin);
    rec.capture(&env, "set_upgrade_authority");
    pool.upgrade(&hash);
    rec.capture(&env, "upgrade");

    rec.assert_matches(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/event_snapshots/insurance_pool.txt"
    ));
}
