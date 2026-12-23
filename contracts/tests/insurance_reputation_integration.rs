//! ADR-015 / Issue #1442: the insurance pool's premium discount reads the
//! real, deployed `invoice_liquidity` contract's `lp_score`.
//!
//! The original bug was a type mismatch (a struct decoded as `u32`), which a
//! mock returning `u32` would hide. So this test wires the pool to the real
//! ILN contract, raises an LP's score through actual funding, and checks the
//! premium it is charged.

use insurance_pool::{InsuranceError, InsurancePool, InsurancePoolClient};
use invoice_liquidity::{InvoiceLiquidityContract, InvoiceLiquidityContractClient, ReferralCode};
use reputation_bonus::ReputationBonusContract;
use soroban_sdk::{
    testutils::{Address as _, Ledger as _},
    token::StellarAssetClient,
    Address, Env,
};

const INVOICE_AMOUNT: i128 = 10_000_000;
const DISCOUNT_RATE: u32 = 300;

struct World {
    env: Env,
    iln: InvoiceLiquidityContractClient<'static>,
    pool: InsurancePoolClient<'static>,
    token: Address,
    freelancer: Address,
    payer: Address,
}

fn setup() -> World {
    let env = Env::default();
    env.mock_all_auths();
    env.cost_estimate().budget().reset_unlimited();

    let mut info = env.ledger().get();
    info.timestamp = 1_700_000_000;
    info.sequence_number = 100;
    env.ledger().set(info);

    let admin = Address::generate(&env);
    let usdc = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let eurc = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let xlm = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();

    let iln = InvoiceLiquidityContractClient::new(
        &env,
        &env.register_contract(None, InvoiceLiquidityContract),
    );
    iln.initialize(&admin, &usdc, &eurc, &xlm);

    let pool = InsurancePoolClient::new(&env, &env.register_contract(None, InsurancePool));
    pool.initialize(&admin, &1_000_000_000, &usdc);
    // +100 bps per default on top of the 500 bps base rate.
    pool.set_risk_multiplier(&1, &100);
    pool.set_lp_reputation_source(&iln.address);

    World {
        env: env.clone(),
        iln,
        pool,
        token: usdc,
        freelancer: Address::generate(&env),
        payer: Address::generate(&env),
    }
}

/// Fully fund `n` invoices with `lp`; ILN adds +1 LP score per full funding.
fn build_lp_record(w: &World, lp: &Address, n: u32) {
    StellarAssetClient::new(&w.env, &w.token).mint(lp, &(INVOICE_AMOUNT * i128::from(n)));
    let due_date = w.env.ledger().timestamp() + 30 * 24 * 60 * 60;
    for _ in 0..n {
        let id = w.iln.submit_invoice(
            &w.freelancer,
            &w.payer,
            &INVOICE_AMOUNT,
            &due_date,
            &DISCOUNT_RATE,
            &w.token,
            &ReferralCode::None,
        );
        w.iln.fund_invoice(lp, &id, &INVOICE_AMOUNT, &false);
    }
}

fn record_defaults(w: &World, lp: &Address, n: u32) {
    for _ in 0..n {
        w.pool.increment_default_count(lp);
    }
}

#[test]
fn insurance_reputation_high_iln_score_pays_lower_premium_than_zero_discount_lp() {
    let w = setup();
    let veteran = Address::generate(&w.env);
    let newcomer = Address::generate(&w.env);

    build_lp_record(&w, &veteran, 50);
    assert_eq!(w.iln.lp_score(&veteran), 100);
    assert_eq!(w.iln.lp_score(&newcomer), 50);

    record_defaults(&w, &veteran, 4);
    record_defaults(&w, &newcomer, 4);
    assert_eq!(
        w.pool.get_default_count(&veteran),
        w.pool.get_default_count(&newcomer)
    );

    assert_eq!(w.pool.get_reputation_discount_pct(&veteran), 100);
    assert_eq!(w.pool.get_reputation_discount_pct(&newcomer), 0);

    let veteran_rate = w.pool.calculate_premium_rate_bps(&veteran);
    let newcomer_rate = w.pool.calculate_premium_rate_bps(&newcomer);
    assert_eq!(newcomer_rate, 900);
    assert_eq!(veteran_rate, 500);
    assert!(veteran_rate < newcomer_rate);
    assert!(
        w.pool.calculate_premium_amount(&veteran, &INVOICE_AMOUNT)
            < w.pool.calculate_premium_amount(&newcomer, &INVOICE_AMOUNT)
    );
}

#[test]
fn insurance_reputation_partial_record_gives_partial_discount() {
    let w = setup();
    let lp = Address::generate(&w.env);
    build_lp_record(&w, &lp, 25);
    assert_eq!(w.iln.lp_score(&lp), 75);
    record_defaults(&w, &lp, 4);

    assert_eq!(w.pool.get_reputation_discount_pct(&lp), 50);
    assert_eq!(w.pool.calculate_premium_rate_bps(&lp), 700);
}

#[test]
fn insurance_reputation_rejects_reputation_bonus_as_source() {
    let w = setup();
    let bonus = w.env.register_contract(None, ReputationBonusContract);
    assert_eq!(
        w.pool.try_set_lp_reputation_source(&bonus),
        Err(Ok(InsuranceError::InvalidReputationSource))
    );
    assert_eq!(w.pool.get_lp_reputation_source(), Some(w.iln.address.clone()));
}

/// Budget check: the discount costs one cross-contract call, and only for
/// LPs with defaults.
#[test]
fn insurance_reputation_premium_calculation_cost() {
    let w = setup();
    let clean = Address::generate(&w.env);
    let defaulted = Address::generate(&w.env);
    record_defaults(&w, &defaulted, 1);

    let mut budget = w.env.cost_estimate().budget();
    budget.reset_unlimited();
    w.pool.calculate_premium_rate_bps(&clean);
    let cpu_clean = budget.cpu_instruction_cost();

    budget.reset_unlimited();
    w.pool.calculate_premium_rate_bps(&defaulted);
    let cpu_lookup = budget.cpu_instruction_cost();

    std::println!("BENCHMARK calculate_premium_rate_bps cpu={cpu_clean}");
    std::println!("BENCHMARK calculate_premium_rate_bps_with_reputation cpu={cpu_lookup}");
    // Soroban's per-transaction CPU limit is 100M instructions; the lookup
    // must stay a small fraction of it.
    assert!(cpu_lookup < 5_000_000, "reputation lookup cost {cpu_lookup}");
}
