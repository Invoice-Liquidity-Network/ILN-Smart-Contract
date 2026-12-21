//! Issue #1448: golden raw-XDR snapshot of every reputation_bonus event.

#[path = "../../tests/event_snapshot.rs"]
mod event_snapshot;

use event_snapshot::EventRecorder;
use reputation_bonus::config::Config;
use reputation_bonus::{ReputationBonusContract, ReputationBonusContractClient};
use soroban_sdk::testutils::{Address as _, Ledger};
use soroban_sdk::{Address, Env};

#[test]
fn event_snapshot_reputation_bonus() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);

    let admin = Address::generate(&env);
    let id = env.register(ReputationBonusContract, (admin.clone(),));
    let client = ReputationBonusContractClient::new(&env, &id);
    let mut rec = EventRecorder::new(&[&id]);
    rec.capture(&env, "constructor");

    client.set_config(&Config {
        high_rep_threshold: 80,
        bonus_bps: 200,
        min_discount_rate_bps: 100,
    });
    rec.capture(&env, "set_config");

    client.update_config(&admin, &70, &150, &120);
    rec.capture(&env, "update_config");

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let paid = client.submit_invoice(&freelancer, &payer, &1_000, &1_800_000_000, &500);
    rec.capture(&env, "submit_invoice");
    client.mark_paid(&paid.id);
    rec.capture(&env, "mark_paid");

    let defaulted = client.submit_invoice(&freelancer, &payer, &2_000, &1_800_000_000, &500);
    rec.capture(&env, "submit_invoice_2");
    // Defaults are only accepted once the invoice is overdue.
    env.ledger().set_timestamp(1_800_000_001);
    client.handle_default(&defaulted.id);
    rec.capture(&env, "handle_default");

    let hash = env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM);
    client.migrate();
    rec.capture(&env, "migrate");
    client.upgrade(&hash);
    rec.capture(&env, "upgrade");

    rec.assert_matches(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/event_snapshots/reputation_bonus.txt"
    ));
}

const UPGRADE_PROBE_WASM: &[u8] = include_bytes!("../../tests/fixtures/upgrade_probe.wasm");
