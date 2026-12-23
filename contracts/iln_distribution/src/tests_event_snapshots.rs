#![cfg(test)]

//! Issue #1448: golden raw-XDR snapshot of every iln_distribution event.

#[path = "../../tests/event_snapshot.rs"]
mod event_snapshot;

use super::*;
use event_snapshot::EventRecorder;
use soroban_sdk::testutils::{Address as _, Ledger};

#[contract]
pub struct SnapshotIln;

#[contractimpl]
impl SnapshotIln {
    pub fn accrue_lp(env: Env, dist: Address, lp: Address, amount: i128) {
        IlnDistributionClient::new(&env, &dist).accrue_lp(&lp, &amount);
    }

    pub fn accrue_settlement(
        env: Env,
        dist: Address,
        freelancer: Address,
        payer: Address,
        on_time: bool,
    ) {
        IlnDistributionClient::new(&env, &dist).accrue_settlement(&freelancer, &payer, &on_time);
    }
}

const UPGRADE_PROBE_WASM: &[u8] = include_bytes!("../../tests/fixtures/upgrade_probe.wasm");

#[test]
fn event_snapshot_iln_distribution() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let iln_id = env.register(SnapshotIln, ());
    let iln = SnapshotIlnClient::new(&env, &iln_id);
    let dist_id = Address::generate(&env);
    let gov_token = env.register_stellar_asset_contract_v2(dist_id.clone()).address();
    let authority = Address::generate(&env);
    env.register_at(
        &dist_id,
        IlnDistribution,
        (iln_id.clone(), gov_token, authority),
    );
    let dist = IlnDistributionClient::new(&env, &dist_id);
    let mut rec = EventRecorder::new(&[&dist_id]);
    rec.capture(&env, "constructor");

    let lp = Address::generate(&env);
    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    iln.accrue_lp(&dist_id, &lp, &(HUNDRED_USDC_STROOPS * 2));
    rec.capture(&env, "accrue_lp");
    iln.accrue_settlement(&dist_id, &freelancer, &payer, &true);
    rec.capture(&env, "accrue_settlement_on_time");
    iln.accrue_settlement(&dist_id, &freelancer, &payer, &false);
    rec.capture(&env, "accrue_settlement_late");
    dist.claim_tokens(&lp);
    rec.capture(&env, "claim_tokens");

    dist.set_lp_reward_rate(&20_000_000);
    rec.capture(&env, "set_lp_reward_rate");
    dist.set_freelancer_reward_rate(&6_000_000);
    rec.capture(&env, "set_freelancer_reward_rate");
    dist.set_payer_reward_rate(&7_000_000);
    rec.capture(&env, "set_payer_reward_rate");

    let new_authority = Address::generate(&env);
    dist.set_upgrade_authority(&new_authority);
    rec.capture(&env, "set_upgrade_authority");
    let hash = env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM);
    dist.upgrade(&hash);
    rec.capture(&env, "upgrade");

    rec.assert_matches(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/event_snapshots/iln_distribution.txt"
    ));
}
