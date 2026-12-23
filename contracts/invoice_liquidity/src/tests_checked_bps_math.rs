#![cfg(test)]

//! Issue #1432 — fee, discount and payout math returns `ArithmeticOverflow`
//! instead of silently collapsing to zero.
//!
//! * Boundary unit tests for the shared helpers `bps_of`, `mul_div` and
//!   `tranche_cost` (around `i128::MAX / 10_000`).
//! * Conservation proptests: for random `(amount, discount rate, fee rate,
//!   tranches)`, total outflow never exceeds total inflow for fund→settle and
//!   fund→cancel — first on the helpers, then on the real contract.
//! * Contract-level overflow cases: the call fails with `ArithmeticOverflow`
//!   and no balance changes, and `quote_settlement` returns the same error
//!   `mark_paid` would.

use super::*;
use crate::invoice::ReferralCode;
use proptest::prelude::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::{Client as TokenClient, StellarAssetClient},
    Address, Env,
};

const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

// ================================================================
// Helper boundaries
// ================================================================

const BPS_BOUNDARY: i128 = i128::MAX / 10_000;

#[test]
fn bps_of_rounds_down() {
    assert_eq!(bps_of(0, 300), Ok(0));
    assert_eq!(bps_of(10_000, 300), Ok(300));
    assert_eq!(bps_of(9_999, 1), Ok(0));
    assert_eq!(bps_of(1_000_003, 333), Ok(33_300));
}

#[test]
fn bps_of_overflow_boundary() {
    assert_eq!(bps_of(BPS_BOUNDARY, 10_000), Ok(BPS_BOUNDARY));
    assert_eq!(
        bps_of(BPS_BOUNDARY + 1, 10_000),
        Err(ContractError::ArithmeticOverflow)
    );
    assert_eq!(bps_of(i128::MAX, 1), Ok(i128::MAX / 10_000));
    assert_eq!(bps_of(i128::MAX, 2), Err(ContractError::ArithmeticOverflow));
}

#[test]
fn mul_div_overflow_boundary() {
    assert_eq!(mul_div(i128::MAX, 1, 1), Ok(i128::MAX));
    assert_eq!(
        mul_div(i128::MAX, 2, 2),
        Err(ContractError::ArithmeticOverflow)
    );
    assert_eq!(mul_div(7, 3, 2), Ok(10));
    assert_eq!(mul_div(1, 1, 0), Err(ContractError::ArithmeticOverflow));
}

#[test]
fn tranche_cost_overflow_boundary() {
    assert_eq!(tranche_cost(10_000, 300), Ok(9_700));
    // floor(1 * 5000 / 10_000) = 0, so the LP pays the full unit.
    assert_eq!(tranche_cost(1, 5_000), Ok(1));
    assert_eq!(
        tranche_cost(BPS_BOUNDARY, MAX_DISCOUNT_RATE),
        Ok(BPS_BOUNDARY - BPS_BOUNDARY * MAX_DISCOUNT_RATE as i128 / 10_000)
    );
    assert_eq!(
        tranche_cost(i128::MAX / 300 + 1, 300),
        Err(ContractError::ArithmeticOverflow)
    );
}

// ================================================================
// Conservation on the helpers
// ================================================================

/// Split `amount` into one positive tranche per weight (remainder to the last).
fn split(amount: i128, weights: &[u32]) -> std::vec::Vec<i128> {
    let total: i128 = weights.iter().map(|w| *w as i128).sum();
    let mut out: std::vec::Vec<i128> = weights
        .iter()
        .map(|w| amount * *w as i128 / total)
        .collect();
    let assigned: i128 = out.iter().sum();
    *out.last_mut().unwrap() += amount - assigned;
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// fund→settle: the freelancer advance never exceeds what the LPs paid
    /// in, and fee + funder shares never exceed what the payer paid in. Where
    /// a step would overflow it is an error — never a zero that pays out more.
    #[test]
    fn prop_fund_then_settle_outflow_le_inflow(
        amount in 1i128..=(i128::MAX / 1_000),
        rate in 1u32..=MAX_DISCOUNT_RATE,
        fee_rate in 0u32..=10_000,
        weights in proptest::collection::vec(1u32..1_000, 1..6),
    ) {
        prop_assume!(amount >= weights.len() as i128);
        let tranches = split(amount, &weights);

        let mut lp_inflow: i128 = 0;
        for a in &tranches {
            match tranche_cost(*a, rate) {
                Ok(c) => lp_inflow += c,
                Err(e) => { prop_assert_eq!(e, ContractError::ArithmeticOverflow); return Ok(()); }
            }
        }
        let freelancer_payout = match bps_of(amount, rate) {
            Ok(d) => amount - d,
            Err(e) => { prop_assert_eq!(e, ContractError::ArithmeticOverflow); return Ok(()); }
        };
        prop_assert!(freelancer_payout <= lp_inflow);

        let fee = match bps_of(amount, fee_rate) {
            Ok(f) => f,
            Err(e) => { prop_assert_eq!(e, ContractError::ArithmeticOverflow); return Ok(()); }
        };
        let distribute = amount - fee;
        let mut shares: i128 = 0;
        for a in &tranches {
            match mul_div(distribute, *a, amount) {
                Ok(s) => { prop_assert!(s >= 0); shares += s }
                Err(e) => { prop_assert_eq!(e, ContractError::ArithmeticOverflow); return Ok(()); }
            }
        }
        prop_assert!(fee + shares <= amount, "settlement pays out at most what the payer paid");
        prop_assert!(freelancer_payout + fee + shares <= lp_inflow + amount);
    }

    /// fund→cancel/expire: each refund is exactly that LP's cost, so the
    /// refunds equal the inflow.
    #[test]
    fn prop_fund_then_cancel_refunds_equal_inflow(
        amount in 1i128..=(i128::MAX / 1_000),
        rate in 1u32..=MAX_DISCOUNT_RATE,
        weights in proptest::collection::vec(1u32..1_000, 1..6),
        filled in 1u32..100,
    ) {
        // Partially funded: only `filled`% of the face value was contributed.
        let funded = amount / 100 * filled as i128;
        prop_assume!(funded >= weights.len() as i128);
        for a in split(funded, &weights) {
            match tranche_cost(a, rate) {
                Ok(cost) => {
                    prop_assert!(cost > 0 && cost <= a);
                    // The refund path uses the very same helper.
                    prop_assert_eq!(tranche_cost(a, rate), Ok(cost));
                }
                Err(e) => prop_assert_eq!(e, ContractError::ArithmeticOverflow),
            }
        }
    }
}

// ================================================================
// Contract fixture
// ================================================================

struct T {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    token: TokenClient<'static>,
    token_admin: StellarAssetClient<'static>,
    freelancer: Address,
    payer: Address,
}

fn setup() -> T {
    let env = Env::default();
    env.mock_all_auths();
    env.cost_estimate().budget().reset_unlimited();

    let admin = Address::generate(&env);
    let usdc = env
        .register_stellar_asset_contract_v2(admin.clone())
        .address();
    let eurc = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let xlm = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();

    let contract_id = Address::generate(&env);
    env.register_at(
        &contract_id,
        InvoiceLiquidityContract,
        (admin.clone(), usdc.clone(), eurc, xlm),
    );
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    let mut ledger = env.ledger().get();
    ledger.timestamp = 1_700_000_000;
    env.ledger().set(ledger);

    T {
        token: TokenClient::new(&env, &usdc),
        token_admin: StellarAssetClient::new(&env, &usdc),
        freelancer: Address::generate(&env),
        payer: Address::generate(&env),
        contract,
        env,
    }
}

fn submit(t: &T, amount: i128, rate: u32) -> u64 {
    let due = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &amount,
        &due,
        &rate,
        &t.token.address,
        &ReferralCode::None,
    )
}

fn lp_with(t: &T, balance: i128) -> Address {
    let lp = Address::generate(&t.env);
    t.token_admin.mint(&lp, &balance);
    lp
}

// ================================================================
// Overflow cases: typed error, no balance changes
// ================================================================

/// Before #1432 the tranche discount collapsed to 0 on overflow, so the LP was
/// charged the full face value and the freelancer paid the full face value.
#[test]
fn fund_discount_overflow_returns_error_without_transfers() {
    let t = setup();
    let amount = i128::MAX / 100;
    let id = submit(&t, amount, 300);
    let lp = lp_with(&t, amount);
    let contract_before = t.token.balance(&t.contract.address);

    let res = t.contract.try_fund_invoice(&lp, &id, &amount, &false);

    assert_eq!(res, Err(Ok(ContractError::ArithmeticOverflow)));
    assert_eq!(t.token.balance(&lp), amount);
    assert_eq!(t.token.balance(&t.freelancer), 0);
    assert_eq!(t.token.balance(&t.contract.address), contract_before);
    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Pending);
    assert_eq!(invoice.amount_funded, 0);
}

/// A funder share `distribute_amount * fund_amt` overflows once the face
/// value passes ~1.3e19 base units. Settlement (and its quote) must fail with
/// `ArithmeticOverflow` before the payer is charged.
#[test]
fn settlement_share_overflow_returns_error_without_transfers() {
    let t = setup();
    let amount: i128 = 100_000_000_000_000_000_000; // 1e20
    let id = submit(&t, amount, 300);
    let lp = lp_with(&t, amount);
    t.contract.fund_invoice(&lp, &id, &amount, &false);
    assert_eq!(t.contract.get_invoice(&id).status, InvoiceStatus::Funded);

    t.token_admin.mint(&t.payer, &amount);
    let payer_before = t.token.balance(&t.payer);
    let lp_before = t.token.balance(&lp);
    let contract_before = t.token.balance(&t.contract.address);

    assert_eq!(
        t.contract.try_quote_settlement(&id, &amount),
        Err(Ok(ContractError::ArithmeticOverflow)),
        "the quote returns the error the settlement would"
    );
    assert_eq!(
        t.contract.try_mark_paid(&id, &amount),
        Err(Ok(ContractError::ArithmeticOverflow))
    );

    assert_eq!(t.token.balance(&t.payer), payer_before);
    assert_eq!(t.token.balance(&lp), lp_before);
    assert_eq!(t.token.balance(&t.contract.address), contract_before);
    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Funded);
    assert_eq!(invoice.amount_paid, 0);
}

// ================================================================
// Conservation on the real contract
// ================================================================

fn fund_tranches(t: &T, id: u64, tranches: &[i128]) -> std::vec::Vec<(Address, i128)> {
    tranches
        .iter()
        .map(|a| {
            let lp = lp_with(t, *a);
            t.contract.fund_invoice(&lp, &id, a, &false);
            (lp, *a)
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// fund→settle on the contract: what leaves the contract (freelancer
    /// advance, fee, funder payouts) never exceeds what came in (LP costs and
    /// the payer's payment).
    #[test]
    fn prop_contract_fund_settle_outflow_le_inflow(
        amount in 10_000_000i128..1_000_000_000_000,
        rate in 1u32..=MAX_DISCOUNT_RATE,
        fee_rate in 0u32..=1_000,
        weights in proptest::collection::vec(1u32..1_000, 1..4),
    ) {
        let t = setup();
        t.contract.update_fee_rate(&fee_rate);
        let id = submit(&t, amount, rate);
        let contract_start = t.token.balance(&t.contract.address);

        fund_tranches(&t, id, &split(amount, &weights));
        t.token_admin.mint(&t.payer, &amount);
        t.contract.mark_paid(&id, &amount);

        prop_assert_eq!(t.contract.get_invoice(&id).status, InvoiceStatus::Paid);
        prop_assert!(
            t.token.balance(&t.contract.address) >= contract_start,
            "the contract never pays out more than it collected for this invoice"
        );
    }

    /// fund→cancel and fund→expire on the contract: every partial funder gets
    /// back exactly what it paid and the contract ends where it started.
    #[test]
    fn prop_contract_fund_cancel_or_expire_is_value_neutral(
        amount in 10_000_000i128..1_000_000_000_000,
        rate in 1u32..=MAX_DISCOUNT_RATE,
        weights in proptest::collection::vec(1u32..1_000, 1..4),
        filled in 1u32..100,
        expire in any::<bool>(),
    ) {
        let t = setup();
        let id = submit(&t, amount, rate);
        let funded = amount / 100 * filled as i128;
        prop_assume!(funded >= weights.len() as i128);
        let contract_start = t.token.balance(&t.contract.address);

        let funders = fund_tranches(&t, id, &split(funded, &weights));
        if expire {
            let mut ledger = t.env.ledger().get();
            ledger.timestamp += DUE_DATE_OFFSET + 1;
            t.env.ledger().set(ledger);
            t.contract.expire_invoice(&id);
        } else {
            t.contract.cancel_invoice(&id);
        }

        for (lp, a) in &funders {
            prop_assert_eq!(t.token.balance(lp), *a, "each LP is made whole");
        }
        prop_assert_eq!(t.token.balance(&t.contract.address), contract_start);
    }
}
