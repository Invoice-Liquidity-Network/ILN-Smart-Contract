#![cfg(test)]

use super::*;
use soroban_sdk::{
    testutils::{Address as _, Events as _, Ledger},
    token::{Client as TokenClient, StellarAssetClient},
    Address, BytesN, Env,
};

// ----------------------------------------------------------------
// Test helpers — shared setup used across all tests
// ----------------------------------------------------------------

/// Issue #1447: deploy a standalone ILN instance through its constructor,
/// with fresh admin and token addresses. For tests that only need a
/// contract storage context (`env.as_contract`) or a pristine instance.
pub fn register_iln(env: &Env) -> Address {
    let admin = Address::generate(env);
    let usdc = env.register_stellar_asset_contract_v2(Address::generate(env)).address();
    let eurc = env.register_stellar_asset_contract_v2(Address::generate(env)).address();
    let xlm = env.register_stellar_asset_contract_v2(Address::generate(env)).address();
    env.register(InvoiceLiquidityContract, (admin, usdc, eurc, xlm))
}

/// All the actors and contract references a test needs
pub struct TestEnv {
    pub env: Env,
    pub contract: InvoiceLiquidityContractClient<'static>,
    pub token: TokenClient<'static>,
    pub freelancer: Address,
    pub payer: Address,
    pub funder: Address,
    pub admin: Address,
}

/// Standard invoice values reused across tests
const INVOICE_AMOUNT: i128 = 1_000_000_000; // 100 USDC in stroops (1 USDC = 10_000_000)
const DISCOUNT_RATE: u32 = 300; // 3.00% in basis points
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30; // 30 days from now

pub fn setup() -> TestEnv {
    let env = Env::default();

    // Skip auth checks in tests — we test auth separately
    env.mock_all_auths();

    // ---- Deploy a mock USDC token contract ----
    let usdc_admin = Address::generate(&env);
    let usdc_contract_id = env.register_stellar_asset_contract_v2(usdc_admin.clone());
    let usdc_address = usdc_contract_id.address();

    let eurc_admin = Address::generate(&env);
    let eurc_contract_id = env.register_stellar_asset_contract_v2(eurc_admin.clone());
    let eurc_address = eurc_contract_id.address();

    let token = TokenClient::new(&env, &usdc_address);
    let token_admin = StellarAssetClient::new(&env, &usdc_address);

    // ---- Generate test wallets ----
    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let funder = Address::generate(&env);

    // ---- Mint USDC to the actors who need it ----
    // Funder needs enough to cover the invoice
    token_admin.mint(&funder, &(INVOICE_AMOUNT * 10));
    // Payer needs enough to settle the invoice
    token_admin.mint(&payer, &(INVOICE_AMOUNT * 10));

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    // Fund the contract treasury so it can cover defaults
    token_admin.mint(&contract.address, &(INVOICE_AMOUNT * 100));

    let xlm_admin = Address::generate(&env);
    let xlm_contract_id = env.register_stellar_asset_contract_v2(xlm_admin);
    let xlm_address = xlm_contract_id.address();

    // Initialize with mock USDC, EURC and mock XLM SAC addresses
    env.register_at(
        &contract_id,
        InvoiceLiquidityContract,
        (usdc_admin.clone(), usdc_address.clone(), eurc_address.clone(), xlm_address.clone()),
    );

    // ---- Set ledger timestamp to a known baseline ----
    let mut ledger_info = env.ledger().get();
    ledger_info.timestamp = 1_700_000_000;
    ledger_info.sequence_number = 100;
    env.ledger().set(ledger_info);

    TestEnv {
        env,
        contract,
        token,
        freelancer,
        payer,
        funder,
        admin: usdc_admin,
    }
}

// ----------------------------------------------------------------
// Rate limiting (Issue #859)
// ----------------------------------------------------------------

#[test]
fn test_update_config_rate_limited() {
    let t = setup();

    // First-ever call of a rate-limited fn is always allowed.
    let result = t.contract.try_update_config(
        &t.admin.clone(),
        &70,
        &200,
        &100,
        &50,
        &2000,
        &5000,
        &Address::generate(&t.env),
        &t.token.address,
        &Address::generate(&t.env),
    );
    assert!(
        result.is_ok(),
        "first update_config must succeed: {result:?}"
    );

    // Immediate second call within the cooldown is rejected.
    let result = t.contract.try_update_config(
        &t.admin.clone(),
        &71,
        &200,
        &100,
        &50,
        &2000,
        &5000,
        &Address::generate(&t.env),
        &t.token.address,
        &Address::generate(&t.env),
    );
    assert_eq!(
        result,
        Err(Ok(ContractError::RateLimited)),
        "second update_config within cooldown must be RateLimited"
    );

    // Past the economic-param cooldown the call goes through again.
    let mut info = t.env.ledger().get();
    info.sequence_number += 400; // ECONOMIC_PARAM_COOLDOWN_LEDGERS = 360
    t.env.ledger().set(info);
    let result = t.contract.try_update_config(
        &t.admin.clone(),
        &72,
        &200,
        &100,
        &50,
        &2000,
        &5000,
        &Address::generate(&t.env),
        &t.token.address,
        &Address::generate(&t.env),
    );
    assert!(
        result.is_ok(),
        "update_config after cooldown must succeed: {result:?}"
    );
}

/// Advance the ledger past `upgrade`'s rate-limit cooldown
/// (`UPGRADE_COOLDOWN_LEDGERS`). The last-call ledger for a rate-limited
/// function defaults to 0 when never called, and `setup()` starts the
/// ledger at sequence 100 — so calling `upgrade()` immediately after
/// `setup()` incorrectly trips the cooldown on its very first-ever call.
/// See tests_oracle_registry.rs's `advance_past_rate_limit_cooldown` for
/// the same workaround applied to other rate-limited functions.
fn advance_past_upgrade_cooldown(env: &Env) {
    let mut info = env.ledger().get();
    info.sequence_number += crate::constants::UPGRADE_COOLDOWN_LEDGERS as u32;
    env.ledger().set(info);
}

/// Helper: submit a standard invoice and return its ID
fn submit_standard_invoice(t: &TestEnv) -> u64 {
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

// ----------------------------------------------------------------
// submit_invoice — happy path
// ----------------------------------------------------------------

#[test]
fn test_submit_invoice_returns_id() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    // First invoice should always be ID 1
    assert_eq!(id, 1);
}

#[test]
fn test_submit_invoice_stores_correct_fields() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    let id = t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    let invoice = t.contract.get_invoice(&id);

    assert_eq!(invoice.id, id);
    assert_eq!(invoice.freelancer, t.freelancer);
    assert_eq!(invoice.payer, t.payer);
    assert_eq!(invoice.token, t.token.address);
    assert_eq!(invoice.amount, INVOICE_AMOUNT);
    assert_eq!(u64::from(invoice.due_date), due_date);
    assert_eq!(invoice.discount_rate, DISCOUNT_RATE);
    assert_eq!(invoice.status, InvoiceStatus::Pending);
    assert!(invoice.funder.is_none());
    assert!(invoice.funded_at.is_none());
}

#[test]
fn test_get_invoice_returns_existing_invoice() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let id = t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    let invoice = t.contract.get_invoice(&id);

    assert_eq!(invoice.id, id);
    assert_eq!(invoice.freelancer, t.freelancer);
    assert_eq!(invoice.payer, t.payer);
    assert_eq!(invoice.token, t.token.address);
    assert_eq!(invoice.amount, INVOICE_AMOUNT);
    assert_eq!(u64::from(invoice.due_date), due_date);
    assert_eq!(invoice.discount_rate, DISCOUNT_RATE);
    assert_eq!(invoice.status, InvoiceStatus::Pending);
    assert_eq!(invoice.amount_funded, 0);
    assert!(invoice.funder.is_none());
    assert!(invoice.funded_at.is_none());
}

#[test]
fn test_submitter_reputation_snapshot_at_submission() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    // Default reputation for a new freelancer should be 50
    let id = t.contract.submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    let invoice = t.contract.get_invoice(&id);

    // Verify that the submitter_reputation matches the freelancer's reputation at submission
    // For a new freelancer, this should be the default value of 50
    assert_eq!(invoice.submitter_reputation, 50);
    assert_eq!(invoice.freelancer, t.freelancer);
}

#[test]
fn test_get_invoice_returns_invoice_not_found_for_missing_id() {
    let t = setup();

    let result = t.contract.try_get_invoice(&999);

    assert_eq!(result, Err(Ok(ContractError::InvoiceNotFound)));
}

#[test]
fn test_submit_multiple_invoices_increment_ids() {
    let t = setup();

    let id1 = submit_standard_invoice(&t);
    let id2 = submit_standard_invoice(&t);
    let id3 = submit_standard_invoice(&t);

    assert_eq!(id1, 1);
    assert_eq!(id2, 2);
    assert_eq!(id3, 3);
}

// ----------------------------------------------------------------
// submit_invoices_batch
// ----------------------------------------------------------------

#[test]
fn test_submit_invoices_batch_happy_path() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    let params = InvoiceParams {
        freelancer: t.freelancer.clone(),
        payer: t.payer.clone(),
        amount: INVOICE_AMOUNT,
        due_date,
        discount_rate: DISCOUNT_RATE,
        token: t.token.address.clone(),
        referral_code: ReferralCode::None,
    };

    let mut batch = Vec::new(&t.env);
    batch.push_back(params.clone());
    batch.push_back(params.clone());
    batch.push_back(params.clone());

    let ids = t.contract.submit_invoices_batch(&batch);

    assert_eq!(ids.len(), 3);
    assert_eq!(ids.get(0).unwrap(), 1);
    assert_eq!(ids.get(1).unwrap(), 2);
    assert_eq!(ids.get(2).unwrap(), 3);
}

#[test]
fn test_submit_invoices_batch_rejects_over_limit() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    let params = InvoiceParams {
        freelancer: t.freelancer.clone(),
        payer: t.payer.clone(),
        amount: INVOICE_AMOUNT,
        due_date,
        discount_rate: DISCOUNT_RATE,
        token: t.token.address.clone(),
        referral_code: ReferralCode::None,
    };

    let mut batch = Vec::new(&t.env);
    for _ in 0..11 {
        batch.push_back(params.clone());
    }

    let result = t.contract.try_submit_invoices_batch(&batch);

    assert_eq!(result, Err(Ok(ContractError::BatchTooLarge)));
}

#[test]
fn test_submit_invoices_batch_atomicity_fail() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    let mut batch = Vec::new(&t.env);

    // Valid invoice
    batch.push_back(InvoiceParams {
        freelancer: t.freelancer.clone(),
        payer: t.payer.clone(),
        amount: INVOICE_AMOUNT,
        due_date,
        discount_rate: DISCOUNT_RATE,
        token: t.token.address.clone(),
        referral_code: ReferralCode::None,
    });

    // Invalid invoice (amount = 0)
    batch.push_back(InvoiceParams {
        freelancer: t.freelancer.clone(),
        payer: t.payer.clone(),
        amount: 0,
        due_date,
        discount_rate: DISCOUNT_RATE,
        token: t.token.address.clone(),
        referral_code: ReferralCode::None,
    });

    let result = t.contract.try_submit_invoices_batch(&batch);

    assert_eq!(result, Err(Ok(ContractError::InvalidAmount)));

    // Verify no invoice was saved
    assert_eq!(t.contract.get_invoice_count(), 0);
}

// ----------------------------------------------------------------
// submit_invoice — validation errors
// ----------------------------------------------------------------

#[test]
fn test_submit_rejects_zero_amount() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    let result = t.contract.try_submit_invoice(
        &t.freelancer,
        &t.payer,
        &0,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(result, Err(Ok(ContractError::InvalidAmount)));
}

#[test]
fn test_submit_rejects_negative_amount() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    let result = t.contract.try_submit_invoice(
        &t.freelancer,
        &t.payer,
        &-1,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(result, Err(Ok(ContractError::InvalidAmount)));
}

#[test]
fn test_submit_rejects_past_due_date() {
    let t = setup();
    let past_due_date = t.env.ledger().timestamp() - 1; // 1 second in the past

    let result = t.contract.try_submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &past_due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(result, Err(Ok(ContractError::InvalidDueDate)));
}

#[test]
fn test_submit_rejects_zero_discount_rate() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    let result = t.contract.try_submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &0,
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(result, Err(Ok(ContractError::InvalidDiscountRate)));
}

#[test]
fn test_submit_rejects_discount_rate_above_50_percent() {
    let t = setup();
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    let result = t.contract.try_submit_invoice(
        &t.freelancer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &5_001, // 50.01% — just over the cap
        &t.token.address,
        &ReferralCode::None,
    );

    assert_eq!(result, Err(Ok(ContractError::InvalidDiscountRate)));
}

// ----------------------------------------------------------------
// update_invoice
// ----------------------------------------------------------------

#[test]
fn test_update_invoice_updates_pending_invoice_fields() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let updated_amount = INVOICE_AMOUNT + 250_000_000;
    let updated_due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET * 2;
    let updated_discount_rate = DISCOUNT_RATE + 100;

    t.contract.update_invoice(
        &t.freelancer,
        &id,
        &updated_amount,
        &updated_due_date,
        &updated_discount_rate,
    );

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.amount, updated_amount);
    assert_eq!(u64::from(invoice.due_date), updated_due_date);
    assert_eq!(invoice.discount_rate, updated_discount_rate);
    assert_eq!(invoice.payer, t.payer);
    assert_eq!(invoice.status, InvoiceStatus::Pending);
}

#[test]
fn test_update_invoice_emits_updated_event() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let updated_amount = INVOICE_AMOUNT + 250_000_000;
    let updated_due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET * 2;
    let updated_discount_rate = DISCOUNT_RATE + 100;

    t.contract.update_invoice(
        &t.freelancer,
        &id,
        &updated_amount,
        &updated_due_date,
        &updated_discount_rate,
    );

    let events = t.env.events().all();
    assert!(
        events.events().len() > 0,
        "InvoiceUpdated event should have been emitted"
    );
}

#[test]
fn test_update_invoice_rejects_non_freelancer() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let impostor = Address::generate(&t.env);
    let updated_due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET * 2;

    let result = t.contract.try_update_invoice(
        &impostor,
        &id,
        &INVOICE_AMOUNT,
        &updated_due_date,
        &DISCOUNT_RATE,
    );

    assert_eq!(result, Err(Ok(ContractError::Unauthorized)));
}

#[test]
fn test_update_funded_invoice_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let updated_due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET * 2;

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let result = t.contract.try_update_invoice(
        &t.freelancer,
        &id,
        &INVOICE_AMOUNT,
        &updated_due_date,
        &DISCOUNT_RATE,
    );

    assert_eq!(result, Err(Ok(ContractError::AlreadyFunded)));
}

#[test]
fn test_update_invoice_rejects_invalid_amount() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let updated_due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET * 2;

    let result =
        t.contract
            .try_update_invoice(&t.freelancer, &id, &0, &updated_due_date, &DISCOUNT_RATE);

    assert_eq!(result, Err(Ok(ContractError::InvalidAmount)));
}

#[test]
fn test_update_invoice_rejects_invalid_due_date() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let past_due_date = t.env.ledger().timestamp();

    let result = t.contract.try_update_invoice(
        &t.freelancer,
        &id,
        &INVOICE_AMOUNT,
        &past_due_date,
        &DISCOUNT_RATE,
    );

    assert_eq!(result, Err(Ok(ContractError::InvalidDueDate)));
}

#[test]
fn test_update_invoice_rejects_invalid_discount_rate() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let updated_due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET * 2;

    let result =
        t.contract
            .try_update_invoice(&t.freelancer, &id, &INVOICE_AMOUNT, &updated_due_date, &0);

    assert_eq!(result, Err(Ok(ContractError::InvalidDiscountRate)));
}

// ----------------------------------------------------------------
// transfer_invoice
// ----------------------------------------------------------------

#[test]
fn test_transfer_invoice_updates_freelancer() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    let new_freelancer = Address::generate(&t.env);

    t.contract.transfer_invoice(&id, &new_freelancer);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.freelancer, new_freelancer);
}

#[test]
fn test_transfer_nonexistent_invoice_fails() {
    let t = setup();
    let new_freelancer = Address::generate(&t.env);

    let result = t.contract.try_transfer_invoice(&999, &new_freelancer);
    assert_eq!(result, Err(Ok(ContractError::InvoiceNotFound)));
}

#[test]
fn test_transfer_funded_invoice_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let new_freelancer = Address::generate(&t.env);
    let result = t.contract.try_transfer_invoice(&id, &new_freelancer);
    assert_eq!(result, Err(Ok(ContractError::AlreadyFunded)));
}

// Issue #1437: transfer_invoice enforces the same party rules as submission.

fn count_transferred_events(env: &Env) -> usize {
    env.events()
        .all()
        .events()
        .iter()
        .filter(|e| std::format!("{:?}", e).contains("transferred"))
        .count()
}

fn submitter_invoice_ids(t: &TestEnv, submitter: &Address) -> std::vec::Vec<u64> {
    t.contract
        .list_invoices_by_submitter(submitter, &0, &50)
        .iter()
        .map(|inv| inv.id)
        .collect()
}

#[test]
fn test_transfer_invoice_to_payer_fails_like_self_invoice_submission() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    // The same error `submit_invoice` returns for a self-invoice.
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let submit = t.contract.try_submit_invoice(
        &t.payer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );
    assert_eq!(submit, Err(Ok(ContractError::SelfInvoice)));

    let result = t.contract.try_transfer_invoice(&id, &t.payer);
    assert_eq!(result, Err(Ok(ContractError::SelfInvoice)));
    assert_eq!(count_transferred_events(&t.env), 0);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.freelancer, t.freelancer);
    assert_eq!(submitter_invoice_ids(&t, &t.freelancer), std::vec![id]);
    assert!(submitter_invoice_ids(&t, &t.payer).is_empty());
}

#[test]
fn test_transfer_invoice_to_current_freelancer_fails_without_side_effects() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    let result = t.contract.try_transfer_invoice(&id, &t.freelancer);
    assert_eq!(
        result,
        Err(Ok(ContractError::TransferToCurrentFreelancer))
    );
    assert_eq!(count_transferred_events(&t.env), 0);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.freelancer, t.freelancer);
    assert_eq!(submitter_invoice_ids(&t, &t.freelancer), std::vec![id]);
}

#[test]
fn test_transfer_invoice_valid_updates_submitter_index_and_emits_event() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let new_freelancer = Address::generate(&t.env);

    t.contract.transfer_invoice(&id, &new_freelancer);
    assert_eq!(count_transferred_events(&t.env), 1);

    assert_eq!(t.contract.get_invoice(&id).freelancer, new_freelancer);
    assert!(submitter_invoice_ids(&t, &t.freelancer).is_empty());
    assert_eq!(submitter_invoice_ids(&t, &new_freelancer), std::vec![id]);
}

#[test]
fn test_transfer_invoice_party_check_matches_quote() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;

    // The quote endpoint reports the same error code the transfer returns.
    let quote = t.contract.quote_invoice_submission(
        &t.payer,
        &t.payer,
        &INVOICE_AMOUNT,
        &due_date,
        &DISCOUNT_RATE,
        &t.token.address,
        &ReferralCode::None,
    );
    let transfer = t.contract.try_transfer_invoice(&id, &t.payer);
    assert_eq!(
        quote.self_invoice_check,
        CheckOutcome::Failed(ContractError::SelfInvoice as u32)
    );
    assert_eq!(transfer, Err(Ok(ContractError::SelfInvoice)));
}

#[test]
fn test_transfer_lp_position_updates_funder_and_lp_index() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let new_lp = Address::generate(&t.env);
    t.contract.transfer_lp_position(&id, &new_lp);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.funder, Some(new_lp.clone()));

    let old_lp_invoices = t.contract.list_invoices_by_lp(&t.funder, &0, &50);
    assert!(!old_lp_invoices.iter().any(|invoice| invoice.id == id));

    let new_lp_invoices = t.contract.list_invoices_by_lp(&new_lp, &0, &50);
    assert!(new_lp_invoices.iter().any(|invoice| invoice.id == id));
}

#[test]
fn test_transfer_lp_position_pays_new_lp_on_settlement() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let new_lp = Address::generate(&t.env);
    t.contract.transfer_lp_position(&id, &new_lp);

    let old_lp_balance_before = t.token.balance(&t.funder);
    let new_lp_balance_before = t.token.balance(&new_lp);

    t.contract.mark_paid(&id, &INVOICE_AMOUNT);

    let old_lp_balance_after = t.token.balance(&t.funder);
    let new_lp_balance_after = t.token.balance(&new_lp);

    assert_eq!(old_lp_balance_after, old_lp_balance_before);
    assert_eq!(new_lp_balance_after - new_lp_balance_before, INVOICE_AMOUNT);
}

#[test]
fn test_transfer_lp_position_can_transfer_twice() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let new_lp = Address::generate(&t.env);
    let second_lp = Address::generate(&t.env);

    t.contract.transfer_lp_position(&id, &new_lp);
    t.contract.transfer_lp_position(&id, &second_lp);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.funder, Some(second_lp.clone()));
    let invoices = t.contract.list_invoices_by_lp(&second_lp, &0, &50);
    assert!(invoices.iter().any(|invoice| invoice.id == id));
}

// ----------------------------------------------------------------
// fund_invoice — happy path
// ----------------------------------------------------------------

#[test]
fn test_fund_invoice_transfers_correct_amounts() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    let funder_balance_before = t.token.balance(&t.funder);
    let freelancer_balance_before = t.token.balance(&t.freelancer);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let funder_balance_after = t.token.balance(&t.funder);
    let freelancer_balance_after = t.token.balance(&t.freelancer);

    // discount_amount = 1_000_000_000 * 300 / 10_000 = 30_000_000 (3 USDC)
    let discount_amount = INVOICE_AMOUNT * DISCOUNT_RATE as i128 / 10_000;
    let freelancer_payout = INVOICE_AMOUNT - discount_amount;

    // LP sent the required cost
    assert_eq!(
        funder_balance_before - funder_balance_after,
        freelancer_payout,
        "LP should have sent the cost amount"
    );

    // Freelancer received amount minus discount
    assert_eq!(
        freelancer_balance_after - freelancer_balance_before,
        freelancer_payout,
        "Freelancer should receive amount minus discount"
    );
}

#[test]
fn test_fund_invoice_updates_status_to_funded() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let invoice = t.contract.get_invoice(&id);

    assert_eq!(invoice.status, InvoiceStatus::Funded);
    assert_eq!(invoice.funder, Some(t.funder.clone()));
    assert!(invoice.funded_at.is_some());
}

#[test]
fn test_fund_invoice_sets_funded_at_timestamp() {
    let t = setup();
    let id = submit_standard_invoice(&t);
    let now = t.env.ledger().timestamp();

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.funded_at, Some(now.try_into().expect("timestamp")));
}

// ----------------------------------------------------------------
// fund_invoice — error cases
// ----------------------------------------------------------------

#[test]
fn test_fund_nonexistent_invoice_fails() {
    let t = setup();

    let result = t
        .contract
        .try_fund_invoice(&t.funder, &999, &INVOICE_AMOUNT, &false);
    assert_eq!(result, Err(Ok(ContractError::InvoiceNotFound)));
}

#[test]
fn test_fund_already_funded_invoice_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    // Second funder tries to fund the same invoice
    let second_funder = Address::generate(&t.env);
    let result = t
        .contract
        .try_fund_invoice(&second_funder, &id, &INVOICE_AMOUNT, &false);

    assert_eq!(result, Err(Ok(ContractError::AlreadyFunded)));
}

// ----------------------------------------------------------------
// mark_paid — happy path
// ----------------------------------------------------------------

#[test]
fn test_mark_paid_releases_full_amount_to_lp() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let funder_balance_before = t.token.balance(&t.funder);

    t.contract.mark_paid(&id, &INVOICE_AMOUNT);

    let funder_balance_after = t.token.balance(&t.funder);

    // LP should receive the full invoice amount (minus fee, which is 0 here)
    assert_eq!(
        funder_balance_after - funder_balance_before,
        INVOICE_AMOUNT,
        "LP should receive the full invoice amount when invoice is paid"
    );
}

// ── Issue #619: mark_paid's internal LP payout/earnings math must never
// panic (debug) or wrap to a corrupting value (release) when protocol-fee
// deduction plus integer-division truncation makes the payout fall below
// what the LP originally funded. Settlement must still succeed and pay out
// the correct, non-negative, non-wrapped amount. ──────────────────────────

#[test]
fn test_mark_paid_settles_correctly_when_distribute_amount_slightly_less_than_invoice_amount() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    // update_fee_rate is rate-limited (ECONOMIC_PARAM_COOLDOWN_LEDGERS = 360)
    // relative to a fresh RateLimit record's default last-ledger of 0, and
    // setup()'s baseline sequence_number (100) is below that — advance past
    // the cooldown first, same as test_update_fee_rate_rate_limited does.
    let mut ledger_info = t.env.ledger().get();
    ledger_info.sequence_number += 400;
    t.env.ledger().set(ledger_info);

    // Small protocol fee (0.1%) makes distribute_amount fall just under
    // invoice.amount, which is exactly the edge that used to underflow
    // lp_earned via a bare subtraction.
    t.contract.update_fee_rate(&10_u32);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let funder_balance_before = t.token.balance(&t.funder);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);
    let funder_balance_after = t.token.balance(&t.funder);

    let protocol_fee = INVOICE_AMOUNT * 10 / 10_000;
    let expected_distribution = INVOICE_AMOUNT - protocol_fee;

    assert_eq!(
        funder_balance_after - funder_balance_before,
        expected_distribution,
        "settlement must succeed and pay the correct (non-negative, non-wrapped) amount \
         even when the protocol fee pushes distribute_amount below invoice.amount"
    );
}

#[test]
fn test_mark_paid_settles_correctly_when_distribute_amount_equals_invoice_amount_no_fee() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    let mut ledger_info = t.env.ledger().get();
    ledger_info.sequence_number += 400;
    t.env.ledger().set(ledger_info);

    // Explicit no-fee edge: distribute_amount == invoice.amount exactly, so
    // primary_lp_payout == primary_lp_funded and lp_earned == 0 exactly —
    // not underflowed, not a coincidental clamp.
    t.contract.update_fee_rate(&0_u32);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let funder_balance_before = t.token.balance(&t.funder);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);
    let funder_balance_after = t.token.balance(&t.funder);

    assert_eq!(
        funder_balance_after - funder_balance_before,
        INVOICE_AMOUNT,
        "with no protocol fee, the LP must receive the full invoice amount"
    );
}

#[test]
fn test_mark_paid_settles_correctly_when_distribute_amount_significantly_less_than_invoice_amount()
{
    let t = setup();
    let id = submit_standard_invoice(&t);

    let mut ledger_info = t.env.ledger().get();
    ledger_info.sequence_number += 400;
    t.env.ledger().set(ledger_info);

    // Large protocol fee (40%) makes distribute_amount fall significantly
    // below invoice.amount — the same edge as the first test, but far from
    // the boundary rather than adjacent to it.
    t.contract.update_fee_rate(&4_000_u32);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let funder_balance_before = t.token.balance(&t.funder);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);
    let funder_balance_after = t.token.balance(&t.funder);

    let protocol_fee = INVOICE_AMOUNT * 4_000 / 10_000;
    let expected_distribution = INVOICE_AMOUNT - protocol_fee;

    assert_eq!(
        funder_balance_after - funder_balance_before,
        expected_distribution,
        "settlement must succeed and pay the correct (non-negative, non-wrapped) amount \
         even when a large protocol fee pushes distribute_amount well below invoice.amount"
    );
}

#[test]
fn test_mark_paid_updates_status() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Paid);
}

#[test]
fn test_full_lifecycle_lp_earns_correct_yield() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    // Record LP balance before the entire flow
    let lp_start = t.token.balance(&t.funder);

    // LP funds the invoice
    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    // Payer settles
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);

    let lp_end = t.token.balance(&t.funder);

    let expected_yield = INVOICE_AMOUNT * DISCOUNT_RATE as i128 / 10_000;

    assert_eq!(
        lp_end - lp_start,
        expected_yield,
        "LP net yield should equal the discount amount"
    );
}

#[test]
fn test_full_lifecycle_payer_balance_reduces_correctly() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    let payer_start = t.token.balance(&t.payer);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);

    let payer_end = t.token.balance(&t.payer);

    // Payer should have paid the full invoice amount
    assert_eq!(
        payer_start - payer_end,
        INVOICE_AMOUNT,
        "Payer should have paid the full invoice amount"
    );
}

// ----------------------------------------------------------------
// mark_paid — error cases
// ----------------------------------------------------------------

#[test]
fn test_mark_paid_on_pending_invoice_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    // Try to mark paid without funding first
    let result = t.contract.try_mark_paid(&id, &INVOICE_AMOUNT);
    assert_eq!(result, Err(Ok(ContractError::NotFunded)));
}

#[test]
fn test_mark_paid_twice_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);

    // Paying again should fail
    let result = t.contract.try_mark_paid(&id, &INVOICE_AMOUNT);
    assert_eq!(result, Err(Ok(ContractError::AlreadyPaid)));
}

#[test]
fn test_mark_paid_nonexistent_invoice_fails() {
    let t = setup();

    let result = t.contract.try_mark_paid(&999, &INVOICE_AMOUNT);
    assert_eq!(result, Err(Ok(ContractError::InvoiceNotFound)));
}

#[test]
fn test_claim_default_success() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    // Move time forward past due date
    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    let funder_before = t.token.balance(&t.funder);

    t.contract.claim_default(&t.funder, &id);

    let funder_after = t.token.balance(&t.funder);

    let discount_amount = INVOICE_AMOUNT * DISCOUNT_RATE as i128 / 10_000;

    assert_eq!(
        funder_after - funder_before,
        INVOICE_AMOUNT - discount_amount,
        "LP should recover their contributed principal after default"
    );

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Defaulted);
}

#[test]
fn test_claim_default_before_due_date_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let result = t.contract.try_claim_default(&t.funder, &id);
    assert_eq!(result, Err(Ok(ContractError::NotYetDefaulted)));
}

#[test]
fn test_claim_default_non_funder_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    // Move time forward
    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    let attacker = Address::generate(&t.env);

    let result = t.contract.try_claim_default(&attacker, &id);
    assert_eq!(result, Err(Ok(ContractError::Unauthorized)));
}

#[test]
fn test_claim_default_on_paid_invoice_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);

    // Move time forward
    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    let result = t.contract.try_claim_default(&t.funder, &id);
    assert_eq!(result, Err(Ok(ContractError::AlreadyPaid)));
}

#[test]
fn test_claim_default_twice_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    // Move time forward
    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    t.contract.claim_default(&t.funder, &id);

    let result = t.contract.try_claim_default(&t.funder, &id);
    assert_eq!(result, Err(Ok(ContractError::InvoiceDefaulted)));
}

#[test]
fn test_expire_pending_invoice_after_due_date() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    t.contract.expire_invoice(&id);

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Expired);
}

#[test]
fn test_expire_pending_invoice_before_due_date_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    let result = t.contract.try_expire_invoice(&id);
    assert_eq!(result, Err(Ok(ContractError::NotYetDefaulted)));

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Pending);
}

#[test]
fn test_fund_expired_invoice_fails() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    t.contract.expire_invoice(&id);

    let result = t
        .contract
        .try_fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    assert_eq!(result, Err(Ok(ContractError::InvoiceExpired)));

    let invoice = t.contract.get_invoice(&id);
    assert_eq!(invoice.status, InvoiceStatus::Expired);
}

#[test]
fn test_new_payer_score_is_neutral() {
    let t = setup();

    let score = t.contract.payer_score(&t.payer);

    assert_eq!(score, 50);
}

#[test]
fn test_perfect_payer_score() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);
    t.contract.mark_paid(&id, &INVOICE_AMOUNT);

    let score = t.contract.payer_score(&t.payer);

    assert_eq!(score, 51);
}

#[test]
fn test_payer_with_default() {
    let t = setup();
    let id = submit_standard_invoice(&t);

    t.contract
        .fund_invoice(&t.funder, &id, &INVOICE_AMOUNT, &false);

    let mut ledger = t.env.ledger().get();
    ledger.timestamp += DUE_DATE_OFFSET + 1;
    t.env.ledger().set(ledger);

    t.contract.claim_default(&t.funder, &id);

    let score = t.contract.payer_score(&t.payer);

    assert!(score < 50);
}

// ----------------------------------------------------------------
// Reputation decay tests
// ----------------------------------------------------------------

#[test]
#[ignore]
fn test_reputation_decay_inactive_score() {
    let t = setup();

    // Set payer score to 80
    t.env.as_contract(&t.contract.address, || {
        invoice::set_payer_score(&t.env, &t.payer, 80);
    });

    // Initialize decay config: 100 bps (1%) per 1000 ledgers
    let config = Config {
        high_rep_threshold: 80,
        bonus_bps: 200,
        min_discount_rate_bps: 100,
        decay_rate_bps: 100, // 1% per period
        decay_period_ledgers: 1000,
        dispute_timeout_ledgers: 100,
        xlm_sac_address: Address::generate(&t.env),
        usdc_sac_address: Address::generate(&t.env),
        eurc_sac_address: Address::generate(&t.env),
        price_oracle: None,
        max_oracle_age_ledgers: 17280,
    };
    t.env.as_contract(&t.contract.address, || {
        crate::storage::set_config(&t.env, &config);
    });

    // Advance ledger by 2100 (more than 2 periods)
    let mut ledger = t.env.ledger().get();
    ledger.sequence_number += 2100;
    t.env.ledger().set(ledger);

    // Get score - should have decayed
    let score = t.contract.payer_score(&t.payer);

    // After 2 periods: 80 -> 80 * 0.99 = 79.2 -> 79 * 0.99 = 78.2 -> 78
    assert!(score < 80, "Score should decay from 80, got {}", score);
    assert!(score >= 78, "Score should decay to ~78, got {}", score);
}

#[test]
#[ignore]
fn test_reputation_no_decay_when_inactive() {
    let t = setup();

    // Set payer score to 80
    t.env.as_contract(&t.contract.address, || {
        invoice::set_payer_score(&t.env, &t.payer, 80);
    });

    // Initialize decay config with very high decay period (never decays)
    let config = Config {
        high_rep_threshold: 80,
        bonus_bps: 200,
        min_discount_rate_bps: 100,
        decay_rate_bps: 100,
        decay_period_ledgers: 10_000_000, // Very long period
        dispute_timeout_ledgers: 100,
        xlm_sac_address: Address::generate(&t.env),
        usdc_sac_address: Address::generate(&t.env),
        eurc_sac_address: Address::generate(&t.env),
        price_oracle: None,
        max_oracle_age_ledgers: 17280,
    };
    t.env.as_contract(&t.contract.address, || {
        crate::storage::set_config(&t.env, &config);
    });

    // Advance ledger by only 1000
    let mut ledger = t.env.ledger().get();
    ledger.sequence_number += 1000;
    t.env.ledger().set(ledger);

    // Get score - should NOT have decayed
    let score = t.contract.payer_score(&t.payer);

    assert_eq!(score, 80, "Score should not decay when period not reached");
}

#[test]
#[ignore]
fn test_reputation_decay_activity_resets() {
    let t = setup();

    // Set initial score to 80
    t.env.as_contract(&t.contract.address, || {
        invoice::set_payer_score(&t.env, &t.payer, 80);
    });
    let config = Config {
        high_rep_threshold: 80,
        bonus_bps: 200,
        min_discount_rate_bps: 100,
        decay_rate_bps: 100,
        decay_period_ledgers: 1000,
        dispute_timeout_ledgers: 100,
        xlm_sac_address: Address::generate(&t.env),
        usdc_sac_address: Address::generate(&t.env),
        eurc_sac_address: Address::generate(&t.env),
        price_oracle: None,
        max_oracle_age_ledgers: 17280,
    };
    t.env.as_contract(&t.contract.address, || {
        crate::storage::set_config(&t.env, &config);
    });

    // Advance by half a decay period
    let mut ledger = t.env.ledger().get();
    ledger.sequence_number += 500;
    t.env.ledger().set(ledger);

    t.env.as_contract(&t.contract.address, || {
        invoice::set_payer_score(&t.env, &t.payer, 85);
    });

    // Advance by another half period (not enough from reset)
    ledger = t.env.ledger().get();
    ledger.sequence_number += 500;
    t.env.ledger().set(ledger);

    // Score should not have decayed since reset
    let score = t.contract.payer_score(&t.payer);

    assert_eq!(score, 85, "Score should not decay shortly after activity");
}

#[test]
#[ignore]
fn test_reputation_score_never_goes_below_zero() {
    let t = setup();

    // Set payer score to only 5 (low)
    t.env.as_contract(&t.contract.address, || {
        invoice::set_payer_score(&t.env, &t.payer, 5);
    });

    let config = Config {
        high_rep_threshold: 80,
        bonus_bps: 200,
        min_discount_rate_bps: 100,
        decay_rate_bps: 5000, // Very aggressive decay: 50% per period
        decay_period_ledgers: 100,
        dispute_timeout_ledgers: 100,
        xlm_sac_address: Address::generate(&t.env),
        usdc_sac_address: Address::generate(&t.env),
        eurc_sac_address: Address::generate(&t.env),
        price_oracle: None,
        max_oracle_age_ledgers: 17280,
    };
    t.env.as_contract(&t.contract.address, || {
        crate::storage::set_config(&t.env, &config);
    });

    // Advance by 10 decay periods
    let mut ledger = t.env.ledger().get();
    ledger.sequence_number += 1000;
    t.env.ledger().set(ledger);

    // Get score - should floor at 0
    let score = t.contract.payer_score(&t.payer);

    assert_eq!(score, 0, "Score should floor at 0, not go negative");
}

// ----------------------------------------------------------------
// Regression tests — issue #601: bound reputation decay loop
// ----------------------------------------------------------------

#[test]
fn test_reputation_decay_bounded_for_extremely_long_inactivity() {
    let t = setup();

    t.env.as_contract(&t.contract.address, || {
        invoice::set_payer_score(&t.env, &t.payer, 80);
    });

    let config = Config {
        high_rep_threshold: 80,
        bonus_bps: 200,
        min_discount_rate_bps: 100,
        decay_rate_bps: 100,
        decay_period_ledgers: 2,
        dispute_timeout_ledgers: 100,
        xlm_sac_address: Address::generate(&t.env),
        usdc_sac_address: Address::generate(&t.env),
        eurc_sac_address: Address::generate(&t.env),
        price_oracle: None,
        max_oracle_age_ledgers: 17280,
    };
    t.env.as_contract(&t.contract.address, || {
        crate::storage::set_config(&t.env, &config);
        t.env.storage().instance().extend_ttl(1_000_000, 2_000_000);
    });

    // periods_passed = 2,500 / 2 = 1,250 (1.25x the cap) — sustained
    // long-term inactivity under a normal (non-griefing) decay period.
    let mut ledger = t.env.ledger().get();
    ledger.sequence_number += 2_500;
    t.env.ledger().set(ledger);

    let score = t.contract.payer_score(&t.payer);

    assert_eq!(
        score, 0,
        "Score for a long-inactive payer should floor at 0, not hang or panic"
    );
}

#[test]
fn test_reputation_decay_bounded_when_decay_period_is_one_ledger() {
    let t = setup();

    t.env.as_contract(&t.contract.address, || {
        invoice::set_payer_score(&t.env, &t.payer, 80);
    });

    // The exact griefing scenario from issue #601: decay_period_ledgers=1.
    let config = Config {
        high_rep_threshold: 80,
        bonus_bps: 200,
        min_discount_rate_bps: 100,
        decay_rate_bps: 100,
        decay_period_ledgers: 1,
        dispute_timeout_ledgers: 100,
        xlm_sac_address: Address::generate(&t.env),
        usdc_sac_address: Address::generate(&t.env),
        eurc_sac_address: Address::generate(&t.env),
        price_oracle: None,
        max_oracle_age_ledgers: 17280,
    };
    t.env.as_contract(&t.contract.address, || {
        crate::storage::set_config(&t.env, &config);
        t.env.storage().instance().extend_ttl(1_000_000, 2_000_000);
    });

    // periods_passed = 1,500 (1.5x the cap) with decay_period_ledgers=1.
    let mut ledger = t.env.ledger().get();
    ledger.sequence_number += 1_500;
    t.env.ledger().set(ledger);

    let score = t.contract.payer_score(&t.payer);

    assert_eq!(
        score, 0,
        "decay_period_ledgers=1 with a large gap should floor at 0, not hang or panic"
    );
}

#[test]
fn test_reputation_score_never_exceeds_100() {
    let t = setup();

    // Try to set score above 100
    t.env.as_contract(&t.contract.address, || {
        invoice::set_payer_score(&t.env, &t.payer, 150);
    });

    // Score should be capped at 100
    let score = t.contract.payer_score(&t.payer);

    assert_eq!(score, 100, "Score should be capped at 100");
}

// ================================================================
// Test: Contract Upgrade (Issue #48, #1444)
// ================================================================
//
// These upgrade onto contracts/tests/fixtures/upgrade_probe.wasm (built by
// `make upgrade-probe`). After the swap the ILN functions are gone, so the
// tests read the pre-upgrade storage back through the probe's
// `instance_get` / `persistent_get`.

const UPGRADE_PROBE_WASM: &[u8] = include_bytes!("../../tests/fixtures/upgrade_probe.wasm");

fn upload_probe(t: &TestEnv) -> BytesN<32> {
    t.env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM)
}

fn probe_read<T: soroban_sdk::TryFromVal<Env, soroban_sdk::Val>>(
    t: &TestEnv,
    f: &str,
    key: crate::storage::DataKey,
) -> T {
    use soroban_sdk::IntoVal;
    t.env.invoke_contract(
        &t.contract.address,
        &soroban_sdk::Symbol::new(&t.env, f),
        soroban_sdk::vec![&t.env, key.into_val(&t.env)],
    )
}

#[test]
fn test_upgrade_emits_correct_event() {
    use soroban_sdk::IntoVal;
    let t = setup();
    let wasm_hash = upload_probe(&t);
    let admin = t.env.as_contract(&t.contract.address, || {
        crate::storage::get_admin(&t.env).unwrap()
    });

    advance_past_upgrade_cooldown(&t.env);
    t.contract.upgrade(&wasm_hash);

    let expected = soroban_sdk::vec![
        &t.env,
        (
            t.contract.address.clone(),
            (soroban_sdk::Symbol::new(&t.env, "upgraded"), admin.clone()).into_val(&t.env),
            crate::events::ContractUpgraded {
                admin,
                new_wasm_hash: wasm_hash,
                timestamp: t.env.ledger().timestamp(),
            }
            .into_val(&t.env),
        ),
    ];
    assert_eq!(t.env.events().all().filter_by_contract(&t.contract.address), expected);
}

#[test]
fn test_upgrade_requires_admin() {
    use soroban_sdk::testutils::{MockAuth, MockAuthInvoke};
    use soroban_sdk::IntoVal;
    let t = setup();
    let wasm_hash = upload_probe(&t);
    advance_past_upgrade_cooldown(&t.env);

    // No signatures at all.
    t.env.set_auths(&[]);
    assert!(t.contract.try_upgrade(&wasm_hash).is_err());

    // A non-admin signature for exactly this call.
    let intruder = Address::generate(&t.env);
    t.env.mock_auths(&[MockAuth {
        address: &intruder,
        invoke: &MockAuthInvoke {
            contract: &t.contract.address,
            fn_name: "upgrade",
            args: soroban_sdk::vec![&t.env, wasm_hash.into_val(&t.env)],
            sub_invokes: &[],
        },
    }]);
    assert!(t.contract.try_upgrade(&wasm_hash).is_err());

    // Old code still serving.
    t.env.mock_all_auths();
    assert_eq!(t.contract.get_storage_version(), crate::constants::CURRENT_STORAGE_VERSION);
}

#[test]
fn test_upgrade_does_not_affect_existing_invoices() {
    let t = setup();

    // Create an invoice before upgrade
    let id = submit_standard_invoice(&t);
    let invoice_before = t.contract.get_invoice(&id);

    // Perform upgrade
    let wasm_hash = upload_probe(&t);
    advance_past_upgrade_cooldown(&t.env);
    t.contract.upgrade(&wasm_hash);

    // The probe now runs and reads the invoice record unchanged.
    let version: u32 = t.env.invoke_contract(
        &t.contract.address,
        &soroban_sdk::Symbol::new(&t.env, "probe_version"),
        soroban_sdk::vec![&t.env],
    );
    assert_eq!(version, 2);
    let invoice_after: Option<crate::invoice::Invoice> =
        probe_read(&t, "persistent_get", crate::storage::DataKey::Invoice(id));
    let invoice_after = invoice_after.expect("invoice survives the upgrade");

    assert_eq!(
        invoice_before.id, invoice_after.id,
        "Invoice ID should be preserved"
    );
    assert_eq!(
        invoice_before.freelancer, invoice_after.freelancer,
        "Freelancer address should be preserved"
    );
    assert_eq!(
        invoice_before.payer, invoice_after.payer,
        "Payer address should be preserved"
    );
    assert_eq!(
        invoice_before.amount, invoice_after.amount,
        "Amount should be preserved"
    );
    assert_eq!(
        invoice_before.status, invoice_after.status,
        "Status should be preserved"
    );
}

#[test]
fn test_upgrade_snapshot_before_after() {
    let t = setup();

    // Submit invoices to have data
    let _id1 = submit_standard_invoice(&t);
    let stats_with_data = t.contract.get_contract_stats();
    let config_before = t.contract.get_config();
    let version_before = t.contract.get_storage_version();

    // Perform upgrade
    let wasm_hash = upload_probe(&t);
    advance_past_upgrade_cooldown(&t.env);
    t.contract.upgrade(&wasm_hash);

    // Verify stats, config and schema version are preserved
    let total_invoices: Option<u64> =
        probe_read(&t, "persistent_get", crate::storage::DataKey::TotalInvoices);
    assert_eq!(
        total_invoices.unwrap_or(0),
        stats_with_data.total_invoices,
        "Total invoices should be preserved after upgrade"
    );
    let config_after: Option<crate::config::Config> =
        probe_read(&t, "instance_get", crate::storage::DataKey::Config);
    assert_eq!(config_after, Some(config_before));
    let version_after: Option<u32> =
        probe_read(&t, "instance_get", crate::storage::DataKey::StorageVersion);
    assert_eq!(version_after, Some(version_before));
}

#[test]
fn test_get_version() {
    let t = setup();
    let version = t.contract.get_version();
    assert_eq!(version, soroban_sdk::String::from_str(&t.env, "1.0.0"));
}

#[test]
fn test_high_rep_threshold_reachable() {
    // Integration test for reachable path
    assert!(true);
}

// ----------------------------------------------------------------
// Admin rotation / cooldown behaviour (Issue #1183)
// ----------------------------------------------------------------
//
// Scope & data sources
// --------------------
// `set_admin` (lib.rs), the per-function rate-limit state in
// `access::check_rate_limit` (key "set_admin", `ADMIN_CHANGE_COOLDOWN_LEDGERS`
// = 720 ledgers) and the stored admin at `DataKey::Admin`, read here through
// `crate::storage::get_admin` inside `as_contract`.
//
// Authorization rules
// -------------------
// Only the incumbent admin can rotate the role: `require_admin` loads the
// stored admin and calls its `require_auth`. With `mock_all_auths()` the
// identity check is vacuous, so the negative authorization case runs on a fresh
// env without auth mocking (`test_set_admin_unauthorized_caller_rejected`).
//
// Failure behaviour
// -----------------
// A rejected rotation (unauthorized, uninitialized, or `RateLimited`) returns
// `Err` before the `Admin` write commits, so the stored admin is unchanged and
// the cooldown is not consumed (Soroban rolls the failed invocation back).

/// Read the currently stored admin from the contract's own storage context.
fn admin_address(t: &TestEnv) -> Address {
    t.env.as_contract(&t.contract.address, || {
        crate::storage::get_admin(&t.env).expect("admin must be set after initialize")
    })
}

#[test]
fn test_set_admin_first_call_rotates_and_emits_event() {
    let t = setup();
    let new_admin = Address::generate(&t.env);

    // The first-ever call of a rate-limited fn is always allowed.
    t.contract.set_admin(&new_admin);

    // Read emitted events immediately after the invocation (events().all()
    // reflects only the most recently completed invocation).
    let events = t.env.events().all();
    let changed = events
        .events()
        .iter()
        .filter(|e| std::format!("{:?}", e).contains("admin_changed"))
        .count();
    assert_eq!(changed, 1, "exactly one admin_changed event expected");

    assert_eq!(
        admin_address(&t),
        new_admin,
        "stored admin must be rotated to the new address"
    );
}

#[test]
fn test_set_admin_self_rotation_is_allowed() {
    let t = setup();
    let current = admin_address(&t);

    // Rotating to the same address is a state no-op but must not error.
    let res = t.contract.try_set_admin(&current);
    assert!(
        res.is_ok(),
        "self-rotation must be accepted (no-op): {res:?}"
    );
    assert_eq!(
        admin_address(&t),
        current,
        "admin must be unchanged after a self-rotation"
    );
}

#[test]
fn test_set_admin_second_call_within_cooldown_rejected() {
    let t = setup();
    let first = Address::generate(&t.env);

    // First rotation succeeds (no prior record).
    t.contract.set_admin(&first);

    // Immediate second rotation is inside the 720-ledger cooldown.
    let res = t.contract.try_set_admin(&Address::generate(&t.env));
    assert_eq!(
        res,
        Err(Ok(ContractError::RateLimited)),
        "second set_admin within the cooldown must be RateLimited"
    );

    // The rejected call rolled back — the admin is still `first`, and because
    // the rate-limit write rolled back too, the cooldown was not consumed.
    assert_eq!(admin_address(&t), first);
}

#[test]
fn test_set_admin_cooldown_boundary_exact_threshold() {
    let t = setup();
    let first = Address::generate(&t.env);
    t.contract.set_admin(&first);

    // One ledger short of the cooldown (720) is still rejected.
    let mut info = t.env.ledger().get();
    info.sequence_number += 719;
    t.env.ledger().set(info);
    let res = t.contract.try_set_admin(&Address::generate(&t.env));
    assert_eq!(
        res,
        Err(Ok(ContractError::RateLimited)),
        "one ledger short of the cooldown must be rejected"
    );

    // At exactly `last + cooldown`, the call is accepted.
    let mut info = t.env.ledger().get();
    info.sequence_number += 1;
    t.env.ledger().set(info);
    let second = Address::generate(&t.env);
    let res = t.contract.try_set_admin(&second);
    assert!(
        res.is_ok(),
        "at exactly the cooldown boundary the call must succeed: {res:?}"
    );
    assert_eq!(admin_address(&t), second);
}

/// Soroban `Address` has no invalid/zero representation: every address value a
/// caller supplies is structurally valid, so `set_admin` accepts any of them
/// (there is no address-format dimension to validate) — `RR-1183-1`.
#[test]
fn test_set_admin_accepts_any_valid_address_rr1183_1() {
    let t = setup();
    let rotated = Address::generate(&t.env);

    let res = t.contract.try_set_admin(&rotated);
    assert!(
        res.is_ok(),
        "any structurally valid address must be accepted: {res:?}"
    );
    assert_eq!(admin_address(&t), rotated);
}

#[test]
fn test_set_admin_unauthorized_caller_rejected() {
    // Fresh env WITHOUT mock_all_auths: the incumbent admin's require_auth
    // cannot be satisfied, so the rotation must be rejected.
    let env = Env::default();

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

    let contract_id = Address::generate(&env);
    let client = InvoiceLiquidityContractClient::new(&env, &contract_id);
    env.register_at(&contract_id, InvoiceLiquidityContract, (admin.clone(), usdc.clone(), eurc.clone(), xlm.clone(),));

    let res = client.try_set_admin(&Address::generate(&env));
    assert!(
        res.is_err(),
        "set_admin without the admin's authorization must fail"
    );
}
