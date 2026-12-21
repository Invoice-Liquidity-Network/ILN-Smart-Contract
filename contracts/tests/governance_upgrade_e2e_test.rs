//! Issue #1444: end-to-end governed upgrade of every ILN contract.
//!
//! All five real contracts are deployed and wired the way
//! `scripts/lib/deploy-protocol.sh` deploys them, with the governance
//! contract as every upgrade authority (ADR-015). Each contract is then
//! upgraded onto the `upgrade_probe` WASM through a passed, timelocked
//! `UpgradeContract` proposal, executed with no mocked auths, and its
//! pre-upgrade state is read back through the probe. Governance upgrades
//! itself last.

use iln_distribution::{IlnDistribution, IlnDistributionClient, StorageKey as DistKey};
use iln_governance::{
    GovContract, GovContractClient, GovernanceError, ProposalAction, ProposalStatus,
    StorageKey as GovKey, MIN_UPGRADE_EXECUTION_DELAY_LEDGERS,
};
use insurance_pool::{DataKey as PoolKey, InsurancePool, InsurancePoolClient};
use invoice_liquidity::storage::DataKey as IlnKey;
use invoice_liquidity::{InvoiceLiquidityContract, InvoiceLiquidityContractClient, ReferralCode};
use reputation_bonus::config::{Config as RepConfig, ConfigKey as RepKey};
use reputation_bonus::{ReputationBonusContract, ReputationBonusContractClient};
use soroban_sdk::testutils::{Address as _, Ledger};
use soroban_sdk::token::StellarAssetClient;
use soroban_sdk::{vec, Address, BytesN, Env, IntoVal, Symbol, TryFromVal, Val};

const UPGRADE_PROBE_WASM: &[u8] = include_bytes!("fixtures/upgrade_probe.wasm");
const VOTING_PERIOD_SECS: u64 = 259_200;
const GOV_TOTAL_SUPPLY: i128 = 10_000;
const COVERAGE: i128 = 1_000_000_000;

struct Protocol {
    env: Env,
    iln: InvoiceLiquidityContractClient<'static>,
    pool: InsurancePoolClient<'static>,
    dist: IlnDistributionClient<'static>,
    rep: ReputationBonusContractClient<'static>,
    gov: GovContractClient<'static>,
    proposer: Address,
    voter: Address,
    lp: Address,
}

fn deploy() -> Protocol {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);
    env.ledger().set_sequence_number(100);

    let human_admin = Address::generate(&env);
    let pay_token = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let eurc = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let xlm = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    // Issue #861: the distribution contract must administer its reward token.
    let dist_id = Address::generate(&env);
    let gov_token = env
        .register_stellar_asset_contract_v2(dist_id.clone())
        .address();

    // Governance's address is reserved first (a salted deploy on chain) so
    // the other contracts can name it as their upgrade authority.
    let gov_id = Address::generate(&env);

    let iln_id = env.register(
        InvoiceLiquidityContract,
        (gov_id.clone(), pay_token.clone(), eurc, xlm),
    );
    let pool_id = env.register(
        InsurancePool,
        (iln_id.clone(), COVERAGE, pay_token.clone(), gov_id.clone()),
    );
    env.register_at(
        &dist_id,
        IlnDistribution,
        (iln_id.clone(), gov_token.clone(), gov_id.clone()),
    );
    let gov_token_admin = StellarAssetClient::new(&env, &gov_token);
    let rep_id = env.register(ReputationBonusContract, (gov_id.clone(),));
    env.register_at(
        &gov_id,
        GovContract,
        (
            iln_id.clone(),
            dist_id.clone(),
            rep_id.clone(),
            gov_token.clone(),
            human_admin,
            GOV_TOTAL_SUPPLY,
        ),
    );

    let proposer = Address::generate(&env);
    let voter = Address::generate(&env);
    let lp = Address::generate(&env);
    gov_token_admin.mint(&proposer, &1_000);
    gov_token_admin.mint(&voter, &5_000);
    // Voting weight needs a checkpoint older than the minimum holding period.
    let gov = GovContractClient::new(&env, &gov_id);
    gov.checkpoint_balance(&proposer);
    gov.checkpoint_balance(&voter);
    env.ledger()
        .set_sequence_number(env.ledger().sequence() + 11);
    StellarAssetClient::new(&env, &pay_token).mint(&lp, &10_000_000_000);

    Protocol {
        iln: InvoiceLiquidityContractClient::new(&env, &iln_id),
        pool: InsurancePoolClient::new(&env, &pool_id),
        dist: IlnDistributionClient::new(&env, &dist_id),
        rep: ReputationBonusContractClient::new(&env, &rep_id),
        gov: GovContractClient::new(&env, &gov_id),
        env,
        proposer,
        voter,
        lp,
    }
}

/// Pass an `UpgradeContract(target, hash)` proposal, prove the timelock
/// holds, then execute it with no mocked auths. Returns the proposal id.
fn upgrade_via_governance(p: &Protocol, target: &Address, hash: &BytesN<32>) -> u64 {
    let env = &p.env;
    env.mock_all_auths();
    let id = p.gov.create_proposal(
        &p.proposer,
        &ProposalAction::UpgradeContract(target.clone(), hash.clone()),
        &BytesN::from_array(env, &[7u8; 32]),
        &0_i128,
    );
    p.gov.cast_vote(&p.voter, &id, &true);
    env.ledger()
        .set_timestamp(env.ledger().timestamp() + VOTING_PERIOD_SECS + 1);
    p.gov.execute_proposal(&id);
    assert_eq!(p.gov.get_proposal(&id).status, ProposalStatus::Passed);

    // Nobody signs anything from here on: execution is permissionless and
    // governance authorizes the target's `upgrade` as its direct invoker.
    env.set_auths(&[]);
    assert_eq!(
        p.gov.try_execute_proposal(&id),
        Err(Ok(GovernanceError::TimelockNotExpired))
    );
    env.ledger().set_sequence_number(
        env.ledger().sequence() + MIN_UPGRADE_EXECUTION_DELAY_LEDGERS + 1,
    );
    p.gov.execute_proposal(&id);
    id
}

fn probe<T: TryFromVal<Env, Val>>(env: &Env, id: &Address, f: &str, key: Val) -> T {
    env.invoke_contract(id, &Symbol::new(env, f), vec![env, key])
}

fn probe_version(env: &Env, id: &Address) -> u32 {
    env.invoke_contract(id, &Symbol::new(env, "probe_version"), vec![env])
}

#[test]
fn test_upgrade_every_contract_through_timelocked_governance() {
    let p = deploy();
    let env = &p.env;

    // ── Seed state in every contract ──────────────────────────────────
    let due = env.ledger().timestamp() + 30 * 24 * 60 * 60;
    let freelancer = Address::generate(env);
    let payer = Address::generate(env);
    let invoice_id = p.iln.submit_invoice(
        &freelancer,
        &payer,
        &1_000_000_000,
        &due,
        &300,
        &p.pool.get_token_address(),
        &ReferralCode::None,
    );
    p.pool.deposit_premium(&p.lp, &600);
    p.dist.accrue_lp(&p.lp, &1_000_000_000);
    p.rep.set_config(&RepConfig {
        high_rep_threshold: 75,
        bonus_bps: 150,
        min_discount_rate_bps: 100,
    });

    // Every non-governance contract reports governance as its authority.
    for authority in [
        p.iln.get_upgrade_authority(),
        p.pool.get_upgrade_authority(),
        p.dist.get_upgrade_authority(),
        p.rep.get_upgrade_authority(),
        p.gov.get_upgrade_authority(),
    ] {
        assert_eq!(authority, p.gov.address);
    }

    // ── Unauthorized direct upgrades fail ─────────────────────────────
    let hash = env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM);
    env.set_auths(&[]);
    assert!(p.iln.try_upgrade(&hash).is_err());
    assert!(p.pool.try_upgrade(&hash).is_err());
    assert!(p.dist.try_upgrade(&hash).is_err());
    assert!(p.rep.try_upgrade(&hash).is_err());

    // ── invoice_liquidity ─────────────────────────────────────────────
    let id = upgrade_via_governance(&p, &p.iln.address, &hash);
    assert_eq!(probe_version(env, &p.iln.address), 2);
    let admin: Option<Address> =
        probe(env, &p.iln.address, "instance_get", IlnKey::Admin.into_val(env));
    assert_eq!(admin, Some(p.gov.address.clone()));
    let core: Option<Val> = probe(
        env,
        &p.iln.address,
        "persistent_get",
        IlnKey::Invoice(invoice_id).into_val(env),
    );
    assert!(core.is_some(), "invoice survives the upgrade");
    assert_eq!(
        p.gov.try_execute_proposal(&id),
        Err(Ok(GovernanceError::ProposalAlreadyExecuted)),
        "an executed upgrade cannot be replayed"
    );

    // ── insurance_pool ────────────────────────────────────────────────
    upgrade_via_governance(&p, &p.pool.address, &hash);
    assert_eq!(probe_version(env, &p.pool.address), 2);
    let premiums: Option<i128> = probe(
        env,
        &p.pool.address,
        "persistent_get",
        PoolKey::Premiums(p.lp.clone()).into_val(env),
    );
    assert_eq!(premiums, Some(600));
    let coverage: Option<i128> =
        probe(env, &p.pool.address, "instance_get", PoolKey::Coverage.into_val(env));
    assert_eq!(coverage, Some(COVERAGE));

    // ── iln_distribution ──────────────────────────────────────────────
    upgrade_via_governance(&p, &p.dist.address, &hash);
    assert_eq!(probe_version(env, &p.dist.address), 2);
    let volume: Option<i128> = probe(
        env,
        &p.dist.address,
        "persistent_get",
        DistKey::LpFundedVolume(p.lp.clone()).into_val(env),
    );
    assert_eq!(volume, Some(1_000_000_000));

    // ── reputation_bonus ──────────────────────────────────────────────
    upgrade_via_governance(&p, &p.rep.address, &hash);
    assert_eq!(probe_version(env, &p.rep.address), 2);
    let config: Option<RepConfig> =
        probe(env, &p.rep.address, "instance_get", RepKey::Config.into_val(env));
    assert_eq!(config.map(|c| c.bonus_bps), Some(150));

    // ── iln_governance (self-upgrade, last) ───────────────────────────
    let gov_token_supply_key = GovKey::GovTokenTotalSupply.into_val(env);
    let id = upgrade_via_governance(&p, &p.gov.address, &hash);
    assert_eq!(probe_version(env, &p.gov.address), 2);
    let supply: Option<i128> = probe(env, &p.gov.address, "instance_get", gov_token_supply_key);
    assert_eq!(supply, Some(GOV_TOTAL_SUPPLY));
    let proposal: Option<iln_governance::GovernanceProposal> = probe(
        env,
        &p.gov.address,
        "persistent_get",
        GovKey::Proposal(id).into_val(env),
    );
    assert_eq!(proposal.map(|x| x.status), Some(ProposalStatus::Executed));
}
