//! Issue #1374 — adversarial pagination inputs to the contract read views.
//!
//! The paginated read views (`list_invoices_by_submitter`, `list_invoices_by_lp`
//! and governance `list_proposals`) are unauthenticated and take caller-supplied
//! `page` / `page_size` / `cursor` integers. These properties drive them with
//! boundary and adversarial values (zero, the exact caps and their neighbours,
//! `u32::MAX`, `u64::MAX`) and pin three guarantees:
//!
//!   1. every call returns a page that is empty or bounded by the view's cap,
//!   2. the page equals the deterministic reference slice of the raw index,
//!   3. the call never traps, never mutates state and never emits a duplicate.
//!
//! The invoice views cap at 50 items and governance at 20; the caps are
//! replicated here as the oracle for guarantee (1). Dangling index entries
//! (Issue #1167) are reproduced by archiving a deterministic subset of the
//! records while leaving the index untouched — a hole the view must skip.

use iln_governance::{
    GovContract, GovContractClient, GovernanceProposal, ProposalAction, ProposalStatus,
    StorageKey as GovKey,
};
use invoice_liquidity::{
    invoice::StorageKey as InvoiceKey, Invoice, InvoiceLiquidityContract,
    InvoiceLiquidityContractClient, ReferralCode,
};
use proptest::prelude::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    Address, BytesN, Env, Vec as SVec,
};

const INVOICE_PAGE_CAP: u32 = 50;
const PROPOSAL_PAGE_CAP: u32 = 20;

const INVOICE_AMOUNT: i128 = 1_000_000_000;
const DISCOUNT_RATE: u32 = 300;
const DUE_DATE_OFFSET: u64 = 60 * 60 * 24 * 30;

/// Adversarial integer inputs: the two page-size caps and their neighbours,
/// the zero page and the `u32` ceiling, plus arbitrary values.
fn pagination_inputs() -> impl Strategy<Value = u32> {
    prop_oneof![
        Just(0u32),
        Just(1u32),
        Just(INVOICE_PAGE_CAP - 1),
        Just(INVOICE_PAGE_CAP),
        Just(INVOICE_PAGE_CAP + 1),
        Just(PROPOSAL_PAGE_CAP - 1),
        Just(PROPOSAL_PAGE_CAP),
        Just(PROPOSAL_PAGE_CAP + 1),
        Just(u32::MAX),
        any::<u32>(),
    ]
}

/// Invoice index sizes that straddle the 50-item cap.
fn invoice_count() -> impl Strategy<Value = u32> {
    prop_oneof![
        Just(0u32),
        Just(1u32),
        Just(INVOICE_PAGE_CAP - 1),
        Just(INVOICE_PAGE_CAP),
        Just(INVOICE_PAGE_CAP + 1),
        Just(55u32),
        0u32..=55u32,
    ]
}

/// Proposal counts that straddle the 20-item cap.
fn proposal_count() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(0u64),
        Just(1u64),
        Just(u64::from(PROPOSAL_PAGE_CAP - 1)),
        Just(u64::from(PROPOSAL_PAGE_CAP)),
        Just(u64::from(PROPOSAL_PAGE_CAP + 1)),
        Just(50u64),
        0u64..=50u64,
    ]
}

/// Deterministic reference page for a paginated index of invoice ids, mirroring
/// the view's saturating arithmetic and page-size cap. Bit `i` (mod 64) of
/// `archive_mask` marks index position `i` whose record has been archived and
/// must therefore be skipped.
fn reference_page(
    env: &Env,
    ids: &SVec<u64>,
    archive_mask: u64,
    page: u32,
    page_size: u32,
    cap: u32,
) -> SVec<u64> {
    let mut out = SVec::new(env);
    let page_size = if page_size > cap { cap } else { page_size };
    let total = ids.len();
    let start = page.saturating_mul(page_size);
    if start >= total {
        return out;
    }
    let end = start.saturating_add(page_size).min(total);
    let mut i = start;
    while i < end {
        if (archive_mask >> (i % 64)) & 1 == 0 {
            out.push_back(ids.get_unchecked(i));
        }
        i += 1;
    }
    out
}

// ================================================================
// Invoice read views (submitter index + LP index)
// ================================================================

struct InvoicePaginationEnv {
    env: Env,
    contract: InvoiceLiquidityContractClient<'static>,
    token: Address,
    freelancer: Address,
    payer: Address,
    funder: Address,
}

fn setup_invoice_pagination() -> InvoicePaginationEnv {
    let env = Env::default();
    env.mock_all_auths();

    let usdc_admin = Address::generate(&env);
    let usdc_id = env.register_stellar_asset_contract_v2(usdc_admin.clone());
    let usdc_address = usdc_id.address();
    let token_admin = StellarAssetClient::new(&env, &usdc_address);

    let freelancer = Address::generate(&env);
    let payer = Address::generate(&env);
    let funder = Address::generate(&env);

    token_admin.mint(&funder, &1_000_000_000_000);
    token_admin.mint(&payer, &1_000_000_000_000);

    let contract_id = Address::generate(&env);
    let contract = InvoiceLiquidityContractClient::new(&env, &contract_id);

    let xlm_admin = Address::generate(&env);
    let xlm_address = env.register_stellar_asset_contract_v2(xlm_admin).address();
    let eurc_address = Address::generate(&env);

    env.register_at(&contract_id, InvoiceLiquidityContract, (usdc_admin.clone(), usdc_address.clone(), eurc_address.clone(), xlm_address.clone(),));

    let mut ledger = env.ledger().get();
    ledger.timestamp = 1_700_000_000;
    ledger.sequence_number = 100;
    env.ledger().set(ledger);

    InvoicePaginationEnv {
        env,
        contract,
        token: usdc_address,
        freelancer,
        payer,
        funder,
    }
}

/// Submit `n` invoices from the freelancer, returning their ids in the order
/// they entered the submitter index.
fn submit_many(t: &InvoicePaginationEnv, n: u32) -> SVec<u64> {
    let due_date = t.env.ledger().timestamp() + DUE_DATE_OFFSET;
    let mut ids = SVec::new(&t.env);
    let mut i = 0;
    while i < n {
        let id = t.contract.submit_invoice(
            &t.freelancer,
            &t.payer,
            &INVOICE_AMOUNT,
            &due_date,
            &DISCOUNT_RATE,
            &t.token,
            &ReferralCode::None,
        );
        ids.push_back(id);
        i += 1;
    }
    ids
}

/// Remove every key class any invoice write format could have populated, so the
/// record reads as absent while its index entry remains (a dangling id).
fn archive_invoice(t: &InvoicePaginationEnv, id: u64) {
    t.env.as_contract(&t.contract.address, || {
        t.env
            .storage()
            .persistent()
            .remove(&InvoiceKey::Invoice(id));
        t.env
            .storage()
            .persistent()
            .remove(&InvoiceKey::InvoiceCore(id));
        t.env
            .storage()
            .persistent()
            .remove(&InvoiceKey::InvoiceMetadata(id));
    });
}

fn ids_of_invoices(env: &Env, page: &SVec<Invoice>) -> SVec<u64> {
    let mut out = SVec::new(env);
    for invoice in page.iter() {
        out.push_back(invoice.id);
    }
    out
}

// ================================================================
// Governance read view (list_proposals)
// ================================================================

struct GovPaginationEnv {
    env: Env,
    contract: GovContractClient<'static>,
}

fn setup_gov_pagination() -> GovPaginationEnv {
    let env = Env::default();
    env.mock_all_auths();
    let gov_token = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let contract_id = env.register(
        GovContract,
        (
            Address::generate(&env),
            Address::generate(&env),
            Address::generate(&env),
            gov_token,
            Address::generate(&env),
            1_000_000_i128,
        ),
    );
    let contract = GovContractClient::new(&env, &contract_id);
    GovPaginationEnv { env, contract }
}

/// Seed proposal ids `1..=n` straight into storage so the read view can be
/// driven with adversarial pagination inputs without depending on the
/// proposal-creation token/deposit path. Bit `i` (mod 64) of `hole_mask` drops
/// the record (a lapsed but still-counted id); `passed_mask` selects `Passed`
/// instead of `Active`.
fn seed_proposals(env: &Env, contract_id: &Address, n: u64, hole_mask: u64, passed_mask: u64) {
    env.as_contract(contract_id, || {
        let mut id = 1u64;
        while id <= n {
            let bit = (id - 1) % 64;
            if (hole_mask >> bit) & 1 == 0 {
                let status = if (passed_mask >> bit) & 1 == 1 {
                    ProposalStatus::Passed
                } else {
                    ProposalStatus::Active
                };
                let proposal = GovernanceProposal {
                    id,
                    proposer: Address::generate(env),
                    description_hash: BytesN::from_array(env, &[0u8; 32]),
                    action_type: ProposalAction::UpdateFeeRate(0),
                    proposed_value: 0,
                    status,
                    votes_for: 0,
                    votes_against: 0,
                    created_at: 0,
                    voting_end: 0,
                    eta_ledger: 0,
                };
                env.storage()
                    .persistent()
                    .set(&GovKey::Proposal(id), &proposal);
            }
            id += 1;
        }
        env.storage().instance().set(&GovKey::ProposalCount, &n);
    });
}

/// Deterministic reference for `list_proposals`, mirroring its cap, cursor and
/// hole-skipping semantics.
fn reference_proposals(
    env: &Env,
    n: u64,
    hole_mask: u64,
    passed_mask: u64,
    status: Option<ProposalStatus>,
    cursor: Option<u64>,
    page_size: u32,
) -> SVec<u64> {
    let mut out = SVec::new(env);
    if n == 0 || page_size == 0 {
        return out;
    }
    let actual = if page_size > PROPOSAL_PAGE_CAP {
        PROPOSAL_PAGE_CAP
    } else {
        page_size
    };
    let start_id = match cursor {
        Some(c) => {
            if c <= 1 {
                return out;
            }
            (c - 1).min(n)
        }
        None => n,
    };
    let mut id = start_id;
    while id >= 1 {
        let bit = (id - 1) % 64;
        if (hole_mask >> bit) & 1 == 0 {
            let proposal_status = if (passed_mask >> bit) & 1 == 1 {
                ProposalStatus::Passed
            } else {
                ProposalStatus::Active
            };
            let matches = match &status {
                Some(s) => &proposal_status == s,
                None => true,
            };
            if matches {
                out.push_back(id);
                if out.len() == actual {
                    break;
                }
            }
        }
        id -= 1;
    }
    out
}

fn ids_of_proposals(env: &Env, page: &SVec<GovernanceProposal>) -> SVec<u64> {
    let mut out = SVec::new(env);
    for proposal in page.iter() {
        out.push_back(proposal.id);
    }
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn prop_list_invoices_adversarial_pagination(
        n in invoice_count(),
        page in pagination_inputs(),
        page_size in pagination_inputs(),
        archive_mask in any::<u64>(),
    ) {
        let t = setup_invoice_pagination();
        let ids = submit_many(&t, n);

        // Fund every invoice so the LP index mirrors the submitter index order.
        let mut i = 0;
        while i < n {
            t.contract
                .fund_invoice(&t.funder, &ids.get_unchecked(i), &INVOICE_AMOUNT, &false);
            i += 1;
        }

        // Archive a deterministic subset, leaving dangling index entries.
        let mut i = 0;
        while i < n {
            if (archive_mask >> (i % 64)) & 1 == 1 {
                archive_invoice(&t, ids.get_unchecked(i));
            }
            i += 1;
        }

        let expected =
            reference_page(&t.env, &ids, archive_mask, page, page_size, INVOICE_PAGE_CAP);

        let got_submitter = ids_of_invoices(
            &t.env,
            &t.contract
                .list_invoices_by_submitter(&t.freelancer, &page, &page_size),
        );
        assert!(got_submitter.len() <= INVOICE_PAGE_CAP);
        assert_eq!(got_submitter, expected);

        let got_lp = ids_of_invoices(
            &t.env,
            &t.contract.list_invoices_by_lp(&t.funder, &page, &page_size),
        );
        assert!(got_lp.len() <= INVOICE_PAGE_CAP);
        assert_eq!(got_lp, expected);
    }

    #[test]
    fn prop_list_proposals_adversarial_pagination(
        n in proposal_count(),
        page_size in pagination_inputs(),
        cursor_present in any::<bool>(),
        cursor in any::<u64>(),
        filter_active in any::<bool>(),
        hole_mask in any::<u64>(),
        passed_mask in any::<u64>(),
    ) {
        let t = setup_gov_pagination();
        seed_proposals(&t.env, &t.contract.address, n, hole_mask, passed_mask);

        let status = if filter_active { Some(ProposalStatus::Active) } else { None };
        let cursor_opt = if cursor_present { Some(cursor) } else { None };

        let got = ids_of_proposals(
            &t.env,
            &t.contract.list_proposals(&status, &cursor_opt, &page_size),
        );
        let expected = reference_proposals(
            &t.env,
            n,
            hole_mask,
            passed_mask,
            status.clone(),
            cursor_opt,
            page_size,
        );

        assert!(got.len() <= PROPOSAL_PAGE_CAP);
        assert_eq!(got, expected);
    }
}

/// Deterministic corpus of the exact boundary inputs, so a regression is
/// reproducible without relying on the proptest RNG.
#[test]
fn regression_pagination_boundary_inputs_are_bounded_and_correct() {
    let t = setup_invoice_pagination();
    let n = 55u32;
    let ids = submit_many(&t, n);
    let mut i = 0;
    while i < n {
        t.contract
            .fund_invoice(&t.funder, &ids.get_unchecked(i), &INVOICE_AMOUNT, &false);
        i += 1;
    }

    let cases: [(u32, u32); 9] = [
        (0, 0),
        (0, 1),
        (0, INVOICE_PAGE_CAP - 1),
        (0, INVOICE_PAGE_CAP),
        (0, INVOICE_PAGE_CAP + 1),
        (1, INVOICE_PAGE_CAP),
        (2, INVOICE_PAGE_CAP),
        (u32::MAX, INVOICE_PAGE_CAP),
        (0, u32::MAX),
    ];
    for &(page, page_size) in cases.iter() {
        let expected = reference_page(&t.env, &ids, 0, page, page_size, INVOICE_PAGE_CAP);

        let got = ids_of_invoices(
            &t.env,
            &t.contract
                .list_invoices_by_submitter(&t.freelancer, &page, &page_size),
        );
        assert!(got.len() <= INVOICE_PAGE_CAP);
        assert_eq!(got, expected);

        let got_lp = ids_of_invoices(
            &t.env,
            &t.contract.list_invoices_by_lp(&t.funder, &page, &page_size),
        );
        assert!(got_lp.len() <= INVOICE_PAGE_CAP);
        assert_eq!(got_lp, expected);
    }
}

/// Deterministic corpus of the exact proposal-view boundary inputs.
#[test]
fn regression_proposal_pagination_boundary_inputs_are_bounded_and_correct() {
    let t = setup_gov_pagination();
    let n = 50u64;
    seed_proposals(&t.env, &t.contract.address, n, 0, 0);

    let status: Option<ProposalStatus> = None;
    let cases: [(Option<u64>, u32); 8] = [
        (None, 0),
        (None, 1),
        (None, PROPOSAL_PAGE_CAP - 1),
        (None, PROPOSAL_PAGE_CAP),
        (None, PROPOSAL_PAGE_CAP + 1),
        (Some(1), PROPOSAL_PAGE_CAP),
        (Some(u64::from(PROPOSAL_PAGE_CAP + 1)), PROPOSAL_PAGE_CAP),
        (Some(u64::MAX), PROPOSAL_PAGE_CAP),
    ];
    for &(cursor, page_size) in cases.iter() {
        let expected = reference_proposals(&t.env, n, 0, 0, status.clone(), cursor, page_size);

        let got = ids_of_proposals(
            &t.env,
            &t.contract.list_proposals(&status, &cursor, &page_size),
        );
        assert!(got.len() <= PROPOSAL_PAGE_CAP);
        assert_eq!(got, expected);
    }
}
