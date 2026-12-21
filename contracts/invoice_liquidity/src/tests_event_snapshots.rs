#![cfg(test)]

//! Issue #1448: golden raw-XDR snapshot of invoice_liquidity events.
//!
//! Walks the contract through its admin, invoice-lifecycle, dispute/appeal,
//! fund-queue, oracle-registry, multisig and upgrade paths and records every
//! event it emits. Steps use `try_*` so a step whose preconditions are not
//! met records nothing instead of aborting the walk; the golden file shows
//! which events each step produced.

#[path = "../../tests/event_snapshot.rs"]
mod event_snapshot;

use super::*;
use crate::oracle_registry::OracleFeedType;
use crate::test::{register_iln, setup};
use event_snapshot::EventRecorder;
use soroban_sdk::testutils::{Address as _, Ledger};
use soroban_sdk::token::StellarAssetClient;

const AMOUNT: i128 = 1_000_000_000;
const RATE: u32 = 300;
const DUE: u64 = 60 * 60 * 24 * 30;

/// Issue #1385: `set_distribution_contract` checks the interface version.
#[contract]
struct SnapshotDistribution;

#[contractimpl]
impl SnapshotDistribution {
    pub fn interface_version(_env: Env) -> u32 {
        crate::SUPPORTED_DISTRIBUTION_INTERFACE_VERSION
    }
}

#[contract]
struct SnapshotOracle;

#[contractimpl]
impl SnapshotOracle {
    pub fn interface_version(_env: Env) -> u32 {
        crate::oracle_interface::ORACLE_INTERFACE_VERSION
    }

    pub fn get_payer_data(env: Env, _payer: Address) -> OracleVerificationResponse {
        OracleVerificationResponse {
            is_verified: true,
            timestamp: env.ledger().sequence(),
        }
    }

    pub fn get_price(_env: Env, _token: Address) -> i128 {
        10_000
    }
}

fn advance(env: &Env, ledgers: u32, seconds: u64) {
    env.ledger().set_sequence_number(env.ledger().sequence() + ledgers);
    env.ledger().set_timestamp(env.ledger().timestamp() + seconds);
}

const UPGRADE_PROBE_WASM: &[u8] = include_bytes!("../../tests/fixtures/upgrade_probe.wasm");

#[test]
fn event_snapshot_invoice_liquidity() {
    let t = setup();
    let env = &t.env;
    let c = &t.contract;
    let usdc = t.token.address.clone();
    let mut rec = EventRecorder::new(&[&c.address]);

    // Constructor of a second instance.
    let fresh = register_iln(env);
    let mut ctor = EventRecorder::new(&[&fresh]);
    ctor.capture(env, "constructor");
    ctor.assert_matches(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/event_snapshots/invoice_liquidity_constructor.txt"
    ));

    // Clear the admin rate limits.
    advance(env, 5_000, 10);
    let minter = StellarAssetClient::new(env, &usdc);
    let admin = c.get_protocol_status().admin;

    // ── Invoice lifecycle: fund, transfer LP, pay ─────────────────────
    let now = env.ledger().timestamp();
    let a = c.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(now + DUE),
        &RATE,
        &usdc,
        &ReferralCode::None,
    );
    rec.capture(env, "submit_invoice");
    let _ = c.try_update_invoice(&t.freelancer, &a, &(AMOUNT * 2), &(now + DUE), &RATE);
    rec.capture(env, "update_invoice");
    let _ = c.try_convert_invoice_token(&t.freelancer, &a, &usdc);
    rec.capture(env, "convert_invoice_token");
    let _ = c.try_fund_invoice(&t.funder, &a, &(AMOUNT * 2), &false);
    rec.capture(env, "fund_invoice");
    let new_lp = Address::generate(env);
    let _ = c.try_transfer_lp_position(&a, &new_lp);
    rec.capture(env, "transfer_lp_position");
    let _ = c.try_mark_paid(&a, &AMOUNT);
    rec.capture(env, "mark_paid_partial");
    let _ = c.try_mark_paid(&a, &AMOUNT);
    rec.capture(env, "mark_paid_rest");

    // ── Transfer and cancel ───────────────────────────────────────────
    let b = c.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(now + DUE),
        &RATE,
        &usdc,
        &ReferralCode::None,
    );
    let new_freelancer = Address::generate(env);
    let _ = c.try_transfer_invoice(&b, &new_freelancer);
    rec.capture(env, "transfer_invoice");
    let _ = c.try_cancel_invoice(&b);
    rec.capture(env, "cancel_invoice");

    // ── Fund queue ────────────────────────────────────────────────────
    let q = c.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(now + DUE),
        &RATE,
        &usdc,
        &ReferralCode::None,
    );
    let lp2 = Address::generate(env);
    minter.mint(&lp2, &(AMOUNT * 10));
    let _ = c.try_join_fund_queue(&t.funder, &q);
    rec.capture(env, "join_fund_queue");
    let _ = c.try_join_fund_queue(&lp2, &q);
    rec.capture(env, "join_fund_queue_2");
    let _ = c.try_resolve_fund_queue(&q);
    rec.capture(env, "resolve_fund_queue_early");
    advance(env, 200, 10);
    let _ = c.try_resolve_fund_queue(&q);
    rec.capture(env, "resolve_fund_queue");

    // ── Disputes ──────────────────────────────────────────────────────
    let d1 = c.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(now + DUE),
        &RATE,
        &usdc,
        &ReferralCode::None,
    );
    let _ = c.try_fund_invoice(&t.funder, &d1, &AMOUNT, &false);
    let _ = c.try_dispute_invoice(&d1, &BytesN::from_array(env, &[4u8; 32]));
    rec.capture(env, "dispute_invoice");
    let _ = c.try_resolve_dispute(&d1, &BytesN::from_array(env, &[5u8; 32]), &1);
    rec.capture(env, "resolve_dispute_upheld");
    let d2 = c.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(now + DUE),
        &RATE,
        &usdc,
        &ReferralCode::None,
    );
    let _ = c.try_fund_invoice(&t.funder, &d2, &AMOUNT, &false);
    let _ = c.try_dispute_invoice(&d2, &BytesN::from_array(env, &[6u8; 32]));
    advance(env, 20_000, 60 * 60 * 24 * 60);
    let _ = c.try_auto_resolve_dispute(&d2);
    rec.capture(env, "auto_resolve_dispute");

    // ── Expiry, default and appeal ────────────────────────────────────
    let now = env.ledger().timestamp();
    let e = c.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(now + DUE),
        &RATE,
        &usdc,
        &ReferralCode::None,
    );
    let f = c.submit_invoice(
        &t.freelancer,
        &t.payer,
        &AMOUNT,
        &(now + DUE),
        &RATE,
        &usdc,
        &ReferralCode::None,
    );
    let _ = c.try_fund_invoice(&t.funder, &f, &AMOUNT, &false);
    advance(env, 1_000, DUE + 1);
    let _ = c.try_expire_invoice(&e);
    rec.capture(env, "expire_invoice");
    let _ = c.try_claim_default(&t.funder, &f);
    rec.capture(env, "claim_default");
    let _ = c.try_appeal_default(&f, &BytesN::from_array(env, &[7u8; 32]));
    rec.capture(env, "appeal_default");
    let _ = c.try_resolve_appeal(&f, &true);
    rec.capture(env, "resolve_appeal");

    // ── Admin and parameters ──────────────────────────────────────────
    advance(env, 5_000, 10);
    let _ = c.try_update_fee_rate(&100);
    rec.capture(env, "update_fee_rate");
    let _ = c.try_update_max_discount(&4_000);
    rec.capture(env, "update_max_discount");
    let _ = c.try_update_decay_params(&60, &20_000);
    rec.capture(env, "update_decay_params");
    let dist = env.register(SnapshotDistribution, ());
    let _ = c.try_set_distribution_contract(&dist);
    rec.capture(env, "set_distribution_contract");
    let oracle = env.register(SnapshotOracle, ());
    let _ = c.try_set_price_oracle(&oracle);
    rec.capture(env, "set_price_oracle");
    let _ = c.try_set_max_oracle_age(&500);
    rec.capture(env, "set_max_oracle_age");
    let extra = env
        .register_stellar_asset_contract_v2(Address::generate(env))
        .address();
    // add_token round-trips 1_000_000 units from the admin (fee-on-transfer probe).
    StellarAssetClient::new(env, &extra).mint(&admin, &1_000_000);
    let _ = c.try_add_token(&extra, &7);
    rec.capture(env, "add_token");
    advance(env, 5_000, 10);
    let _ = c.try_remove_token(&extra);
    rec.capture(env, "remove_token");
    let _ = c.try_update_fee_tiers(&soroban_sdk::vec![env, (0_i128, 100_u32), (AMOUNT, 50_u32)]);
    rec.capture(env, "update_fee_tiers");
    let _ = c.try_set_min_payer_reputation(&0);
    rec.capture(env, "set_min_payer_reputation");
    let _ = c.try_set_max_invoice_amount(&(AMOUNT * 1_000));
    rec.capture(env, "set_max_invoice_amount");
    let _ = c.try_set_token_volume_cap(&usdc, &(AMOUNT * 1_000));
    rec.capture(env, "set_token_volume_cap");
    let _ = c.try_pause();
    rec.capture(env, "pause");
    let _ = c.try_unpause();
    rec.capture(env, "unpause");

    // ── Oracle registry ───────────────────────────────────────────────
    let _ = c.try_register_oracle(&OracleFeedType::Identity, &oracle);
    rec.capture(env, "register_oracle");
    let _ = c.try_register_token_oracle(&OracleFeedType::Price, &usdc, &oracle);
    rec.capture(env, "register_token_oracle");
    let _ = c.try_check_oracle_health(&OracleFeedType::Price, &usdc, &t.payer);
    rec.capture(env, "check_oracle_health");
    let _ = c.try_reset_oracle_circuit(&OracleFeedType::Price, &usdc);
    rec.capture(env, "reset_oracle_circuit");
    let _ = c.try_add_price_source(&OracleFeedType::Price, &oracle);
    rec.capture(env, "add_price_source");
    let _ = c.try_remove_price_source(&OracleFeedType::Price, &oracle);
    rec.capture(env, "remove_price_source");
    let _ = c.try_remove_token_oracle(&OracleFeedType::Price, &usdc);
    rec.capture(env, "remove_token_oracle");
    let _ = c.try_remove_oracle(&OracleFeedType::Identity);
    rec.capture(env, "remove_oracle");

    // ── Multisig admin ────────────────────────────────────────────────
    let s1 = Address::generate(env);
    let s2 = Address::generate(env);
    let s3 = Address::generate(env);
    let _ = c.try_initialize_multisig_admin(&soroban_sdk::vec![env, s1.clone(), s2.clone()], &1);
    rec.capture(env, "initialize_multisig_admin");
    if let Ok(Ok(pid)) = c.try_propose_pause(&s1) {
        rec.capture(env, "propose_pause");
        let _ = c.try_sign_proposal(&s1, &pid);
        let _ = c.try_execute_proposal(&s1, &pid);
        rec.capture(env, "execute_multisig_pause");
    }
    if let Ok(Ok(pid)) = c.try_propose_unpause(&s1) {
        let _ = c.try_sign_proposal(&s1, &pid);
        let _ = c.try_execute_proposal(&s1, &pid);
        rec.capture(env, "execute_multisig_unpause");
    }
    if let Ok(Ok(pid)) = c.try_propose_rotate_signer(&s1, &s2, &s3) {
        let _ = c.try_sign_proposal(&s1, &pid);
        let _ = c.try_execute_proposal(&s1, &pid);
        rec.capture(env, "execute_rotate_signer");
        let _ = c.try_cancel_signer_rotation(&s1);
        rec.capture(env, "cancel_signer_rotation");
    }
    if let Ok(Ok(pid)) = c.try_propose_rotate_signer(&s1, &s2, &s3) {
        let _ = c.try_sign_proposal(&s1, &pid);
        let _ = c.try_execute_proposal(&s1, &pid);
        advance(env, 100_000, 60 * 60 * 24 * 30);
        let _ = c.try_finalize_signer_rotation(&s1);
        rec.capture(env, "finalize_signer_rotation");
    }

    // ── Admin handover and upgrade ────────────────────────────────────
    advance(env, 5_000, 10);
    let new_admin = Address::generate(env);
    let _ = c.try_set_admin(&new_admin);
    rec.capture(env, "set_admin");
    advance(env, 5_000, 10);
    let hash = env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM);
    let _ = c.try_upgrade(&hash);
    rec.capture(env, "upgrade");

    rec.assert_matches(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/event_snapshots/invoice_liquidity.txt"
    ));
}
