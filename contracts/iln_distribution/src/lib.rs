#![no_std]

#[cfg(test)]
extern crate std;

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, token::StellarAssetClient, Address,
    BytesN, ContractExecutable, Env, Symbol,
};

const HALF_TOKEN: i128 = 5_000_000;
const HUNDRED_USDC_STROOPS: i128 = 1_000_000_000;
/// Default LP reward rate: 10,000,000 stroops per 100 USDC.
const DEFAULT_LP_REWARD_RATE: i128 = 10_000_000;
/// Default freelancer reward rate: 5,000,000 stroops per settlement.
const DEFAULT_FREELANCER_REWARD_RATE: i128 = HALF_TOKEN;
/// Default payer reward rate: 5,000,000 stroops per on-time settlement.
const DEFAULT_PAYER_REWARD_RATE: i128 = HALF_TOKEN;
/// Defense-in-depth ceiling for a single `accrue_lp` call (~1,000,000 USDC
/// at 7-decimal stroops). Prevents a compromised/misconfigured ILN from
/// accruing absurd volumes in one invocation.
pub const MAX_LP_ACCRUAL_PER_CALL: i128 = 10_000_000_000_000; // 1e13
/// Issue #1385: interface version reported by `interface_version`. Must stay
/// in sync with `invoice_liquidity`'s `SUPPORTED_DISTRIBUTION_INTERFACE_VERSION`.
pub const DISTRIBUTION_INTERFACE_VERSION: u32 = 1;
/// Issue #1444: storage schema version written by this code. Bump it, and
/// add a step to `migrate`, whenever the storage layout changes.
pub const CURRENT_STORAGE_VERSION: u32 = 1;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum DistributionError {
    /// Contract has already been initialized.
    AlreadyInitialized = 1,
}

#[contracttype]
pub enum StorageKey {
    Initialized,
    IlnContract,
    GovToken,
    LpFundedVolume(Address),
    FreelancerSettled(Address),
    PayerOnTimeSettled(Address),
    Claimed(Address),
    /// Reward rate per 100 USDC of LP volume (in stroops).
    LpRewardRate,
    /// Reward rate per freelancer settlement (in stroops).
    FreelancerRewardRate,
    /// Reward rate per on-time payer settlement (in stroops).
    PayerRewardRate,
    /// Number of rate checkpoints recorded for a role (Issue #1316).
    RateCheckpointCount(RewardRole),
    /// One rate checkpoint, by role and index (Issue #1316).
    RateCheckpoint(RewardRole, u32),
    /// Reward units of a participant's role activity that already have a
    /// reward value fixed in `PricedReward` (Issue #1316).
    PricedUnits(RewardRole, Address),
    /// Reward already earned by a participant in a role, each unit valued at
    /// the rate in effect when that unit was recorded (Issue #1316).
    PricedReward(RewardRole, Address),
    /// Protocol-wide reward units recorded for a role since rate checkpoints
    /// were enabled (Issue #1316).
    RecordedUnits(RewardRole),
    /// Issue #1444: storage schema version (see `CURRENT_STORAGE_VERSION`).
    StorageVersion,
    /// Issue #1444: the only address allowed to replace this contract's
    /// WASM — the governance contract in production (ADR-015).
    UpgradeAuthority,
}

/// A source of governance-token rewards. One address can earn in several
/// roles at once; each role keeps its own activity counter and rate.
#[contracttype]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RewardRole {
    /// Liquidity provider: rewarded per whole 100 USDC of funded volume.
    Lp,
    /// Freelancer: rewarded per settled invoice.
    Freelancer,
    /// Payer: rewarded per invoice settled on time.
    Payer,
}

const ALL_ROLES: [RewardRole; 3] = [RewardRole::Lp, RewardRole::Freelancer, RewardRole::Payer];

/// A reward-rate checkpoint (Issue #1316).
///
/// Checkpoint 0 of a role is its genesis checkpoint: it holds the rate that
/// was in effect when checkpointing started, and that rate values any
/// activity recorded before then (the migration path for deployments that
/// predate checkpoints). Each later checkpoint is one rate update; its rate
/// applies only to reward units recorded from `ledger` on.
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateCheckpoint {
    pub role: RewardRole,
    pub index: u32,
    /// Reward per reward unit, in governance-token stroops.
    pub rate: i128,
    /// Ledger sequence at which this rate took effect.
    pub ledger: u32,
    /// Protocol-wide reward units recorded for the role, since checkpoints
    /// were enabled, up to this checkpoint.
    pub recorded_units: i128,
}

/// One role's share of a participant's rewards (Issue #1318).
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleAccrual {
    pub role: RewardRole,
    /// Raw activity: funded volume in USDC stroops for `Lp`, number of
    /// settlements for `Freelancer`, on-time settlements for `Payer`.
    pub activity: i128,
    /// Units that earn a reward: whole 100 USDC of volume for `Lp`
    /// (`activity / 1_000_000_000`, rounded down), `activity` otherwise.
    pub reward_units: i128,
    /// Rate, in governance-token stroops per unit, that applies to the next
    /// unit recorded. Earlier units keep the rate they were recorded under.
    pub current_rate: i128,
    /// Reward earned in this role, in governance-token stroops.
    pub reward: i128,
}

/// A participant's rewards split by role (Issue #1318). `total` is the
/// saturating sum of the three role rewards and equals `get_accrual`.
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccrualBreakdown {
    pub lp: RoleAccrual,
    pub freelancer: RoleAccrual,
    pub payer: RoleAccrual,
    pub total: i128,
}

/// A participant's reward balance, in governance-token stroops (Issue #1317).
///
/// `claimable = max(total_earned - total_claimed, 0)`: exactly what
/// `claim_tokens` would mint now.
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewardBalance {
    /// Lifetime reward earned across all roles (same as `get_accrual`).
    pub total_earned: i128,
    /// Lifetime reward already minted by `claim_tokens`.
    pub total_claimed: i128,
    /// Reward `claim_tokens` would mint if called now.
    pub claimable: i128,
}

/// Emitted once, when the contract is initialised (Issue #538).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct ContractInitialized {
    pub iln_contract: Address,
    pub gov_token: Address,
}

/// Issue #1448: on-chain event for [`ContractInitialized`]. Topics `("init")`, data
/// the `ContractInitialized` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["init"], data_format = "single-value")]
pub struct ContractInitializedEvent {
    pub data: ContractInitialized,
}

/// Emitted when an LP's funded volume accrual increases (Issue #538).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct LpVolumeAccrued {
    pub lp: Address,
    pub amount_usdc_equivalent: i128,
}

/// Issue #1448: on-chain event for [`LpVolumeAccrued`]. Topics `("lp_accr", lp)`, data
/// the `LpVolumeAccrued` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["lp_accr"], data_format = "single-value")]
pub struct LpVolumeAccruedEvent {
    #[topic]
    pub lp: Address,
    pub data: LpVolumeAccrued,
}

/// Emitted when a settlement is recorded for a freelancer/payer (Issue #538).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct SettlementAccrued {
    pub freelancer: Address,
    pub payer: Address,
    pub settled_on_time: bool,
}

/// Issue #1448: on-chain event for [`SettlementAccrued`]. Topics `("settled", freelancer, payer)`, data
/// the `SettlementAccrued` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["settled"], data_format = "single-value")]
pub struct SettlementAccruedEvent {
    #[topic]
    pub freelancer: Address,
    #[topic]
    pub payer: Address,
    pub data: SettlementAccrued,
}

/// Emitted when a participant claims accrued governance tokens (Issue #538).
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct TokensClaimed {
    pub claimer: Address,
    pub amount: i128,
}

/// Issue #1448: on-chain event for [`TokensClaimed`]. Topics `("claimed", claimer)`, data
/// the `TokensClaimed` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["claimed"], data_format = "single-value")]
pub struct TokensClaimedEvent {
    #[topic]
    pub claimer: Address,
    pub data: TokensClaimed,
}

/// Emitted when a reward rate is updated via governance.
#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct RewardRateUpdated {
    pub rate_type: Symbol,
    pub old_rate: i128,
    pub new_rate: i128,
}

/// Issue #1448: on-chain event for [`RewardRateUpdated`]. Topics `("rw_upd")`, data
/// the `RewardRateUpdated` value: byte-identical to the pre-`#[contractevent]`
/// encoding (see `event_snapshots/`).
#[contractevent(topics = ["rw_upd"], data_format = "single-value")]
pub struct RewardRateUpdatedEvent {
    pub data: RewardRateUpdated,
}

/// Issue #1444: the contract's WASM was replaced. The new code takes effect
/// when the invocation that called `upgrade` completes.
#[contractevent(topics = ["upgraded"], data_format = "map")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContractUpgraded {
    #[topic]
    pub authority: Address,
    pub new_wasm_hash: BytesN<32>,
    pub storage_version: u32,
}

/// Issue #1444: `migrate` moved storage to a newer schema version.
#[contractevent(topics = ["migrated"], data_format = "map")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageMigrated {
    pub from_version: u32,
    pub to_version: u32,
}

/// Issue #1444: the upgrade authority was handed to a new address.
#[contractevent(topics = ["upg_auth"], data_format = "map")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpgradeAuthorityChanged {
    #[topic]
    pub old_authority: Address,
    pub new_authority: Address,
}

#[contract]
pub struct IlnDistribution;

#[contractimpl]
impl IlnDistribution {
    /// Interface-version handshake (Issue #1385).
    ///
    /// Returns the distribution interface version this contract implements.
    /// The ILN core contract calls this via a raw cross-contract invoke while
    /// configuring the distribution dependency and rejects any address that
    /// does not report `DISTRIBUTION_INTERFACE_VERSION`, so the address is
    /// never stored unless the interface is known to be compatible.
    ///
    /// # Access
    /// * Anyone.
    ///
    /// # Returns
    /// * The current `DISTRIBUTION_INTERFACE_VERSION`.
    pub fn interface_version(_env: Env) -> u32 {
        DISTRIBUTION_INTERFACE_VERSION
    }

    /// Issue #1447: one-time initialization, run atomically with deployment.
    ///
    /// # Arguments
    /// * `iln_contract` - Address of the ILN core contract (sole authorized caller for accruals).
    /// * `gov_token` - Address of the governance token to mint rewards in.
    /// * `upgrade_authority` - The only address allowed to `upgrade` this
    ///   contract (Issue #1444); the governance contract in production.
    ///
    /// The constructor runs inside the same operation that creates the
    /// instance, so no front-runner can choose which contract may accrue
    /// rewards or which token is minted.
    pub fn __constructor(
        env: Env,
        iln_contract: Address,
        gov_token: Address,
        upgrade_authority: Address,
    ) {
        Self::init_state(&env, iln_contract, gov_token);
        env.storage()
            .instance()
            .set(&StorageKey::UpgradeAuthority, &upgrade_authority);
    }

    // ── Issue #1444: governed upgrade path (ADR-015) ──────────────

    /// Replace this contract's WASM. Only the upgrade authority (the
    /// governance contract, through a timelocked proposal) may call it.
    /// Storage — accruals, claims and mint authority — is untouched; call
    /// `migrate` afterwards to apply any schema change in the new code.
    pub fn upgrade(env: Env, new_wasm_hash: BytesN<32>) {
        let authority = Self::get_upgrade_authority(env.clone());
        authority.require_auth();
        ContractUpgraded {
            authority,
            new_wasm_hash: new_wasm_hash.clone(),
            storage_version: Self::get_storage_version(env.clone()),
        }
        .publish(&env);
        env.deployer()
            .update_current_contract(ContractExecutable::Wasm(new_wasm_hash));
    }

    /// Move storage forward to `CURRENT_STORAGE_VERSION` of the running
    /// code. Idempotent and argument-free, so it is safe for anyone to
    /// call: it can only apply the migration that governance approved by
    /// approving the WASM. Returns the resulting version.
    pub fn migrate(env: Env) -> u32 {
        let from_version = Self::get_storage_version(env.clone());
        if from_version >= CURRENT_STORAGE_VERSION {
            return from_version;
        }
        // Add per-version migration steps here as the schema evolves.
        env.storage()
            .instance()
            .set(&StorageKey::StorageVersion, &CURRENT_STORAGE_VERSION);
        StorageMigrated {
            from_version,
            to_version: CURRENT_STORAGE_VERSION,
        }
        .publish(&env);
        CURRENT_STORAGE_VERSION
    }

    /// Storage schema version of this instance. Instances created before
    /// Issue #1444 have no version key and report 1.
    pub fn get_storage_version(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&StorageKey::StorageVersion)
            .unwrap_or(1)
    }

    /// The address allowed to call `upgrade`.
    ///
    /// # Panics
    /// * `"no upgrade authority"` on a legacy-init instance, which has none.
    pub fn get_upgrade_authority(env: Env) -> Address {
        env.storage()
            .instance()
            .get(&StorageKey::UpgradeAuthority)
            .expect("no upgrade authority")
    }

    /// Hand the upgrade authority to `new_authority` (e.g. a redeployed
    /// governance contract). Only the current authority may call it.
    pub fn set_upgrade_authority(env: Env, new_authority: Address) {
        let old_authority = Self::get_upgrade_authority(env.clone());
        old_authority.require_auth();
        env.storage()
            .instance()
            .set(&StorageKey::UpgradeAuthority, &new_authority);
        UpgradeAuthorityChanged {
            old_authority,
            new_authority,
        }
        .publish(&env);
    }

    /// Re-check the governance-token mint authority invariant (Issue #861).
    ///
    /// `claim_tokens` mints through `StellarAssetClient::mint`, which only
    /// the SAC admin may call, so a governance token administered by an
    /// EOA/multisig would make every non-empty claim revert at runtime.
    /// `initialize` enforces the invariant at construction; this view
    /// re-checks it against live chain state for deployment tooling
    /// (`scripts/smoke-test.ts`).
    ///
    /// # Returns
    /// * `true` when the governance token's SAC admin is this contract.
    ///
    /// # Panics
    /// * Panics with `"not initialized"` if `initialize` has not run.
    pub fn verify_mint_authority(env: Env) -> bool {
        let gov_token: Address = match env.storage().instance().get(&StorageKey::GovToken) {
            Some(token) => token,
            None => panic!("not initialized"),
        };
        StellarAssetClient::new(&env, &gov_token).admin() == env.current_contract_address()
    }

    /// Record LP-funded volume for reward accrual.
    ///
    /// Called by the ILN core contract when an LP funds an invoice.
    /// Accumulates volume that determines the LP's governance token reward.
    ///
    /// # Arguments
    /// * `env` - The Soroban environment.
    /// * `lp` - Address of the liquidity provider.
    /// * `amount_usdc_equivalent` - Volume in USDC stroops (7 decimals).
    ///
    /// # Access
    /// * Restricted to the ILN core contract via `require_auth`.
    ///
    /// # Behavior
    /// * Non-positive and amounts exceeding `MAX_LP_ACCRUAL_PER_CALL` are silently ignored.
    /// * Each whole 100 USDC of cumulative volume completed by this call is
    ///   valued at the LP reward rate in effect now (Issue #1316).
    pub fn accrue_lp(env: Env, lp: Address, amount_usdc_equivalent: i128) {
        Self::require_iln_invoker(&env);

        // Defense-in-depth: ignore non-positive and absurdly large settlements
        // rather than trusting upstream blindly (even though ILN is the sole
        // intended caller).
        if amount_usdc_equivalent <= 0 || amount_usdc_equivalent > MAX_LP_ACCRUAL_PER_CALL {
            return;
        }

        let units_before = Self::reward_units(&env, RewardRole::Lp, &lp);
        let key = StorageKey::LpFundedVolume(lp.clone());
        let current: i128 = env.storage().persistent().get(&key).unwrap_or(0);
        env.storage()
            .persistent()
            .set(&key, &current.saturating_add(amount_usdc_equivalent));
        let units_after = Self::reward_units(&env, RewardRole::Lp, &lp);
        Self::price_units(&env, RewardRole::Lp, &lp, units_before, units_after);

        LpVolumeAccruedEvent {
            lp: lp.clone(),
            data: LpVolumeAccrued {
                lp,
                amount_usdc_equivalent,
            },
        }
        .publish(&env);
    }

    /// Record a settlement for freelancer and payer reward accrual.
    ///
    /// Called by the ILN core contract when an invoice is settled.
    /// Increments the freelancer's settlement count and (if on-time) the payer's
    /// on-time settlement count.
    ///
    /// # Arguments
    /// * `env` - The Soroban environment.
    /// * `freelancer` - Address of the freelancer receiving payment.
    /// * `payer` - Address of the payer making payment.
    /// * `settled_on_time` - Whether the settlement met the deadline.
    ///
    /// # Access
    /// * Restricted to the ILN core contract via `require_auth`.
    pub fn accrue_settlement(env: Env, freelancer: Address, payer: Address, settled_on_time: bool) {
        Self::require_iln_invoker(&env);

        let freelancer_key = StorageKey::FreelancerSettled(freelancer.clone());
        let freelancer_count: u64 = env
            .storage()
            .persistent()
            .get(&freelancer_key)
            .unwrap_or(0_u64);
        let freelancer_next = freelancer_count.saturating_add(1);
        env.storage()
            .persistent()
            .set(&freelancer_key, &freelancer_next);
        Self::price_units(
            &env,
            RewardRole::Freelancer,
            &freelancer,
            freelancer_count as i128,
            freelancer_next as i128,
        );

        if settled_on_time {
            let payer_key = StorageKey::PayerOnTimeSettled(payer.clone());
            let payer_count: u64 = env.storage().persistent().get(&payer_key).unwrap_or(0_u64);
            let payer_next = payer_count.saturating_add(1);
            env.storage().persistent().set(&payer_key, &payer_next);
            Self::price_units(
                &env,
                RewardRole::Payer,
                &payer,
                payer_count as i128,
                payer_next as i128,
            );
        }

        SettlementAccruedEvent {
            freelancer: freelancer.clone(),
            payer: payer.clone(),
            data: SettlementAccrued {
                freelancer,
                payer,
                settled_on_time,
            },
        }
        .publish(&env);
    }

    /// Claim accrued governance tokens for the caller.
    ///
    /// Mints the difference between total earned and already claimed.
    /// Uses saturating subtraction so repeated calls return 0 without error.
    ///
    /// # Arguments
    /// * `env` - The Soroban environment.
    /// * `claimer` - Address claiming tokens (must authorize).
    ///
    /// # Access
    /// * Restricted to the claimer via `require_auth`.
    ///
    /// # Returns
    /// * The amount of tokens minted (0 if nothing claimable).
    pub fn claim_tokens(env: Env, claimer: Address) -> i128 {
        claimer.require_auth();

        let balance = Self::reward_balance(&env, &claimer);
        let claimable = balance.claimable;
        if claimable <= 0 {
            return 0;
        }

        let gov_token: Address = env.storage().instance().get(&StorageKey::GovToken).unwrap();
        StellarAssetClient::new(&env, &gov_token).mint(&claimer, &claimable);

        env.storage().persistent().set(
            &StorageKey::Claimed(claimer.clone()),
            &balance.total_claimed.saturating_add(claimable),
        );

        TokensClaimedEvent {
            claimer: claimer.clone(),
            data: TokensClaimed {
                claimer,
                amount: claimable,
            },
        }
        .publish(&env);

        claimable
    }

    /// Get the total governance tokens earned by a participant.
    ///
    /// Sums rewards from LP volume, freelancer settlements, and on-time payer
    /// settlements. Each reward unit is valued at the rate in effect when it
    /// was recorded, so a rate update never reprices earlier activity
    /// (Issue #1316). Never decreases while rates are non-negative.
    ///
    /// # Arguments
    /// * `env` - The Soroban environment.
    /// * `participant` - Address to query.
    ///
    /// # Returns
    /// * Total earned in governance token stroops, claimed or not.
    pub fn get_accrual(env: Env, participant: Address) -> i128 {
        Self::total_earned(&env, &participant)
    }

    /// Get a participant's earned, claimed, and claimable reward (Issue #1317).
    ///
    /// Read-only: performs no writes and mints nothing. `claimable` is
    /// exactly what `claim_tokens` would mint if called in the same ledger
    /// state; after that claim, `total_claimed` grows by it and `claimable`
    /// drops to 0 until more activity is recorded.
    ///
    /// # Returns
    /// * A [`RewardBalance`] in governance-token stroops.
    pub fn get_reward_balance(env: Env, participant: Address) -> RewardBalance {
        Self::reward_balance(&env, &participant)
    }

    /// Get a participant's reward split by role (Issue #1318).
    ///
    /// Read-only. Uses the same arithmetic as `get_accrual`, and its `total`
    /// equals `get_accrual` for the same participant and ledger state.
    /// Activity stays in the role it was recorded under, whatever roles the
    /// address takes on later.
    pub fn get_accrual_breakdown(env: Env, participant: Address) -> AccrualBreakdown {
        Self::accrual_breakdown(&env, &participant)
    }

    /// Get the number of rate checkpoints recorded for a role (Issue #1316).
    ///
    /// 0 means the deployment predates checkpoints and no rate for this role
    /// has changed since; see `init_rate_checkpoints`.
    pub fn get_rate_checkpoint_count(env: Env, role: RewardRole) -> u32 {
        Self::checkpoint_count(&env, role)
    }

    /// Get one rate checkpoint of a role by index, or `None` if out of range
    /// (Issue #1316).
    pub fn get_rate_checkpoint(env: Env, role: RewardRole, index: u32) -> Option<RateCheckpoint> {
        env.storage()
            .persistent()
            .get(&StorageKey::RateCheckpoint(role, index))
    }

    /// Start rate checkpoints on a deployment that predates them (Issue #1316).
    ///
    /// For each role without checkpoints, records a genesis checkpoint holding
    /// the current rate. That rate then values all activity recorded before
    /// this call, so no already-earned reward is repriced by later rate
    /// updates. Idempotent; bounded to three writes. Rate setters do the same
    /// on first use, so skipping this call cannot reprice earned rewards.
    ///
    /// # Access
    /// * Restricted to the ILN core contract via `require_auth`.
    ///
    /// # Returns
    /// * Number of roles that received a genesis checkpoint in this call.
    pub fn init_rate_checkpoints(env: Env) -> u32 {
        Self::require_governance_invoker(&env);
        let mut started = 0;
        for role in ALL_ROLES {
            if Self::ensure_genesis_checkpoint(&env, role) {
                started += 1;
            }
        }
        started
    }

    fn total_earned(env: &Env, participant: &Address) -> i128 {
        Self::accrual_breakdown(env, participant).total
    }

    fn reward_balance(env: &Env, participant: &Address) -> RewardBalance {
        let total_earned = Self::total_earned(env, participant);
        let total_claimed: i128 = env
            .storage()
            .persistent()
            .get(&StorageKey::Claimed(participant.clone()))
            .unwrap_or(0);
        let claimable = total_earned.saturating_sub(total_claimed).max(0);
        RewardBalance {
            total_earned,
            total_claimed,
            claimable,
        }
    }

    fn accrual_breakdown(env: &Env, participant: &Address) -> AccrualBreakdown {
        let lp = Self::role_accrual(env, RewardRole::Lp, participant);
        let freelancer = Self::role_accrual(env, RewardRole::Freelancer, participant);
        let payer = Self::role_accrual(env, RewardRole::Payer, participant);
        let total = lp
            .reward
            .saturating_add(freelancer.reward)
            .saturating_add(payer.reward);
        AccrualBreakdown {
            lp,
            freelancer,
            payer,
            total,
        }
    }

    fn role_accrual(env: &Env, role: RewardRole, participant: &Address) -> RoleAccrual {
        let activity = Self::activity(env, role, participant);
        let reward_units = Self::units_for_activity(role, activity);
        let (priced_units, priced_reward) = Self::priced(env, role, participant);
        // Units recorded before checkpoints existed and not yet priced are
        // valued at the genesis rate (Issue #1316 migration path).
        let unpriced = reward_units.saturating_sub(priced_units).max(0);
        let reward =
            priced_reward.saturating_add(unpriced.saturating_mul(Self::genesis_rate(env, role)));
        RoleAccrual {
            role,
            activity,
            reward_units,
            current_rate: Self::current_rate(env, role),
            reward,
        }
    }

    fn activity(env: &Env, role: RewardRole, participant: &Address) -> i128 {
        let store = env.storage().persistent();
        match role {
            RewardRole::Lp => store
                .get(&StorageKey::LpFundedVolume(participant.clone()))
                .unwrap_or(0),
            RewardRole::Freelancer => store
                .get::<_, u64>(&StorageKey::FreelancerSettled(participant.clone()))
                .unwrap_or(0) as i128,
            RewardRole::Payer => store
                .get::<_, u64>(&StorageKey::PayerOnTimeSettled(participant.clone()))
                .unwrap_or(0) as i128,
        }
    }

    fn units_for_activity(role: RewardRole, activity: i128) -> i128 {
        match role {
            RewardRole::Lp => activity.saturating_div(HUNDRED_USDC_STROOPS),
            RewardRole::Freelancer | RewardRole::Payer => activity,
        }
    }

    fn reward_units(env: &Env, role: RewardRole, participant: &Address) -> i128 {
        Self::units_for_activity(role, Self::activity(env, role, participant))
    }

    fn priced(env: &Env, role: RewardRole, participant: &Address) -> (i128, i128) {
        let store = env.storage().persistent();
        (
            store
                .get(&StorageKey::PricedUnits(role, participant.clone()))
                .unwrap_or(0),
            store
                .get(&StorageKey::PricedReward(role, participant.clone()))
                .unwrap_or(0),
        )
    }

    /// Fix the reward value of a participant's newly recorded units.
    ///
    /// `units_before` is the role's reward-unit count before this accrual and
    /// `units_after` the count after. Units up to `units_before` that are not
    /// yet priced (activity from before checkpoints) are priced at the genesis
    /// rate; units from `units_before` to `units_after` at the current rate.
    fn price_units(
        env: &Env,
        role: RewardRole,
        participant: &Address,
        units_before: i128,
        units_after: i128,
    ) {
        let (mut priced_units, mut priced_reward) = Self::priced(env, role, participant);
        if priced_units < units_before {
            let legacy = units_before - priced_units;
            priced_reward =
                priced_reward.saturating_add(legacy.saturating_mul(Self::genesis_rate(env, role)));
            priced_units = units_before;
        }
        let new_units = units_after.saturating_sub(units_before);
        if new_units > 0 {
            priced_reward = priced_reward
                .saturating_add(new_units.saturating_mul(Self::current_rate(env, role)));
            priced_units = units_after;
            let recorded_key = StorageKey::RecordedUnits(role);
            let recorded: i128 = env.storage().instance().get(&recorded_key).unwrap_or(0);
            env.storage()
                .instance()
                .set(&recorded_key, &recorded.saturating_add(new_units));
        }
        let store = env.storage().persistent();
        store.set(
            &StorageKey::PricedUnits(role, participant.clone()),
            &priced_units,
        );
        store.set(
            &StorageKey::PricedReward(role, participant.clone()),
            &priced_reward,
        );
    }

    fn rate_key(role: RewardRole) -> StorageKey {
        match role {
            RewardRole::Lp => StorageKey::LpRewardRate,
            RewardRole::Freelancer => StorageKey::FreelancerRewardRate,
            RewardRole::Payer => StorageKey::PayerRewardRate,
        }
    }

    fn current_rate(env: &Env, role: RewardRole) -> i128 {
        let default = match role {
            RewardRole::Lp => DEFAULT_LP_REWARD_RATE,
            RewardRole::Freelancer => DEFAULT_FREELANCER_REWARD_RATE,
            RewardRole::Payer => DEFAULT_PAYER_REWARD_RATE,
        };
        env.storage()
            .instance()
            .get(&Self::rate_key(role))
            .unwrap_or(default)
    }

    fn checkpoint_count(env: &Env, role: RewardRole) -> u32 {
        env.storage()
            .instance()
            .get(&StorageKey::RateCheckpointCount(role))
            .unwrap_or(0)
    }

    /// Rate that values activity recorded before checkpoints existed. With no
    /// checkpoint yet, no rate has changed since then, so it is the current rate.
    fn genesis_rate(env: &Env, role: RewardRole) -> i128 {
        env.storage()
            .persistent()
            .get::<_, RateCheckpoint>(&StorageKey::RateCheckpoint(role, 0))
            .map(|c| c.rate)
            .unwrap_or_else(|| Self::current_rate(env, role))
    }

    fn push_checkpoint(env: &Env, role: RewardRole, rate: i128) {
        let index = Self::checkpoint_count(env, role);
        let checkpoint = RateCheckpoint {
            role,
            index,
            rate,
            ledger: env.ledger().sequence(),
            recorded_units: env
                .storage()
                .instance()
                .get(&StorageKey::RecordedUnits(role))
                .unwrap_or(0),
        };
        env.storage()
            .persistent()
            .set(&StorageKey::RateCheckpoint(role, index), &checkpoint);
        env.storage()
            .instance()
            .set(&StorageKey::RateCheckpointCount(role), &(index + 1));
    }

    /// Record the genesis checkpoint for a role if it has none. Returns
    /// whether one was written.
    fn ensure_genesis_checkpoint(env: &Env, role: RewardRole) -> bool {
        if Self::checkpoint_count(env, role) > 0 {
            return false;
        }
        Self::push_checkpoint(env, role, Self::current_rate(env, role));
        true
    }

    fn set_rate(env: &Env, role: RewardRole, new_rate: i128, rate_type: &str) {
        Self::require_governance_invoker(env);
        // Freeze the rate that values pre-checkpoint activity before changing it.
        Self::ensure_genesis_checkpoint(env, role);
        let old_rate = Self::current_rate(env, role);
        env.storage()
            .instance()
            .set(&Self::rate_key(role), &new_rate);
        Self::push_checkpoint(env, role, new_rate);
        RewardRateUpdatedEvent {
            data: RewardRateUpdated {
                rate_type: Symbol::new(env, rate_type),
                old_rate,
                new_rate,
            },
        }
        .publish(env);
    }

    /// Set LP reward rate.
    ///
    /// Applies only to LP volume units recorded after this call; units
    /// already recorded keep their earlier rate (Issue #1316).
    ///
    /// # Access
    /// * Restricted to the ILN core contract via `require_auth` — the same
    ///   address that gates `accrue_lp`; there is no separate governance
    ///   contract. See docs/distribution-funding-settlement.md.
    pub fn set_lp_reward_rate(env: Env, new_rate: i128) {
        Self::set_rate(&env, RewardRole::Lp, new_rate, "lp_reward");
    }

    /// Set freelancer reward rate.
    ///
    /// Applies only to settlements recorded after this call (Issue #1316).
    ///
    /// # Access
    /// * Restricted to the ILN core contract via `require_auth` — the same
    ///   address that gates `accrue_lp`; there is no separate governance
    ///   contract. See docs/distribution-funding-settlement.md.
    pub fn set_freelancer_reward_rate(env: Env, new_rate: i128) {
        Self::set_rate(&env, RewardRole::Freelancer, new_rate, "freelancer_reward");
    }

    /// Set payer reward rate.
    ///
    /// Applies only to on-time settlements recorded after this call (Issue #1316).
    ///
    /// # Access
    /// * Restricted to the ILN core contract via `require_auth` — the same
    ///   address that gates `accrue_lp`; there is no separate governance
    ///   contract. See docs/distribution-funding-settlement.md.
    pub fn set_payer_reward_rate(env: Env, new_rate: i128) {
        Self::set_rate(&env, RewardRole::Payer, new_rate, "payer_reward");
    }

    /// Get current LP reward rate.
    ///
    /// Access: Anyone
    pub fn get_lp_reward_rate(env: Env) -> i128 {
        Self::current_rate(&env, RewardRole::Lp)
    }

    /// Get current freelancer reward rate.
    ///
    /// Access: Anyone
    pub fn get_freelancer_reward_rate(env: Env) -> i128 {
        Self::current_rate(&env, RewardRole::Freelancer)
    }

    /// Get current payer reward rate.
    ///
    /// Access: Anyone
    pub fn get_payer_reward_rate(env: Env) -> i128 {
        Self::current_rate(&env, RewardRole::Payer)
    }

    fn require_iln_invoker(env: &Env) {
        let iln_contract: Address = env
            .storage()
            .instance()
            .get(&StorageKey::IlnContract)
            .unwrap();
        iln_contract.require_auth();
    }

    fn require_governance_invoker(env: &Env) {
        let iln_contract: Address = env
            .storage()
            .instance()
            .get(&StorageKey::IlnContract)
            .unwrap();
        iln_contract.require_auth();
    }

    /// Issue #861 — the governance token must be a SAC administered by this
    /// contract, otherwise `claim_tokens` cannot mint and every claim
    /// reverts at runtime. Panics with a stable message so deployment tooling
    /// and tests can assert on it; also exposed as `verify_mint_authority`.
    fn require_gov_token_mint_authority(env: &Env, gov_token: &Address) {
        let admin = StellarAssetClient::new(env, gov_token).admin();
        if admin != env.current_contract_address() {
            panic!("governance token SAC admin must be the distribution contract");
        }
    }
}

impl IlnDistribution {
    fn init_state(env: &Env, iln_contract: Address, gov_token: Address) {
        // Issue #861: checked before any state is written.
        Self::require_gov_token_mint_authority(env, &gov_token);

        env.storage()
            .instance()
            .set(&StorageKey::Initialized, &true);
        env.storage()
            .instance()
            .set(&StorageKey::StorageVersion, &CURRENT_STORAGE_VERSION);
        env.storage()
            .instance()
            .set(&StorageKey::IlnContract, &iln_contract);
        env.storage()
            .instance()
            .set(&StorageKey::GovToken, &gov_token);
        env.storage()
            .instance()
            .set(&StorageKey::LpRewardRate, &DEFAULT_LP_REWARD_RATE);
        env.storage().instance().set(
            &StorageKey::FreelancerRewardRate,
            &DEFAULT_FREELANCER_REWARD_RATE,
        );
        env.storage()
            .instance()
            .set(&StorageKey::PayerRewardRate, &DEFAULT_PAYER_REWARD_RATE);
        for role in ALL_ROLES {
            Self::ensure_genesis_checkpoint(env, role);
        }

        ContractInitializedEvent {
            data: ContractInitialized {
                iln_contract,
                gov_token,
            },
        }
        .publish(env);
    }
}

/// Testnet-only (Issue #1447): the pre-constructor `initialize` entry point,
/// kept so instances deployed before constructors existed can still be
/// brought up. Compiled only with `--features legacy-init`; never ship it to
/// mainnet. Rejected once the constructor (or an earlier call) has run.
#[cfg(feature = "legacy-init")]
#[contractimpl]
impl IlnDistribution {
    pub fn initialize(env: Env, iln_contract: Address, gov_token: Address) {
        if env.storage().instance().has(&StorageKey::Initialized) {
            soroban_sdk::panic_with_error!(&env, DistributionError::AlreadyInitialized);
        }
        Self::init_state(&env, iln_contract, gov_token);
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use soroban_sdk::{testutils::Address as _, token::Client as TokenClient, Address, Vec};

    #[cfg(test)]
    use super::{HALF_TOKEN, HUNDRED_USDC_STROOPS};

    #[contract]
    pub struct MockIln;

    #[contractimpl]
    impl MockIln {
        /// `accrue_lp` contract entry point.
        ///
        /// Access: Anyone
        pub fn accrue_lp(env: Env, dist: Address, lp: Address, amount: i128) {
            IlnDistributionClient::new(&env, &dist).accrue_lp(&lp, &amount);
        }

        /// `accrue_settlement` contract entry point.
        ///
        /// Access: Anyone
        pub fn accrue_settlement(
            env: Env,
            dist: Address,
            freelancer: Address,
            payer: Address,
            on_time: bool,
        ) {
            IlnDistributionClient::new(&env, &dist).accrue_settlement(
                &freelancer,
                &payer,
                &on_time,
            );
        }
    }

    #[test]
    fn lp_earns_on_funding_and_cannot_double_claim() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);
        let iln = MockIlnClient::new(&env, &iln_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        let gov_token = gov_token_id.address();
        let token_client = TokenClient::new(&env, &gov_token);

        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token.clone(), Address::generate(&env)),
        );

        let lp = Address::generate(&env);
        iln.accrue_lp(&dist_id, &lp, &HUNDRED_USDC_STROOPS);

        let claimed = dist.claim_tokens(&lp);
        assert_eq!(claimed, 10_000_000);
        assert_eq!(token_client.balance(&lp), 10_000_000);

        let second_claim = dist.claim_tokens(&lp);
        assert_eq!(second_claim, 0);
        assert_eq!(token_client.balance(&lp), 10_000_000);
    }

    #[test]
    fn freelancer_and_payer_earn_on_settlement() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);
        let iln = MockIlnClient::new(&env, &iln_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        let gov_token = gov_token_id.address();
        let token_client = TokenClient::new(&env, &gov_token);

        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token.clone(), Address::generate(&env)),
        );

        let freelancer = Address::generate(&env);
        let payer = Address::generate(&env);

        iln.accrue_settlement(&dist_id, &freelancer, &payer, &true);

        assert_eq!(dist.claim_tokens(&freelancer), HALF_TOKEN);
        assert_eq!(dist.claim_tokens(&payer), HALF_TOKEN);
        assert_eq!(token_client.balance(&freelancer), HALF_TOKEN);
        assert_eq!(token_client.balance(&payer), HALF_TOKEN);
    }

    #[test]
    fn late_settlement_does_not_reward_payer() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);
        let iln = MockIlnClient::new(&env, &iln_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        let gov_token = gov_token_id.address();

        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token.clone(), Address::generate(&env)),
        );

        let freelancer = Address::generate(&env);
        let payer = Address::generate(&env);

        iln.accrue_settlement(&dist_id, &freelancer, &payer, &false);

        assert_eq!(dist.claim_tokens(&freelancer), HALF_TOKEN);
        assert_eq!(dist.claim_tokens(&payer), 0);
    }

    #[test]
    fn governance_can_update_lp_reward_rate() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        let gov_token = gov_token_id.address();

        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token.clone(), Address::generate(&env)),
        );

        // Check default rate
        assert_eq!(dist.get_lp_reward_rate(), DEFAULT_LP_REWARD_RATE);

        // Update rate via governance (with ILN auth)
        dist.set_lp_reward_rate(&20_000_000);
        assert_eq!(dist.get_lp_reward_rate(), 20_000_000);
    }

    #[test]
    fn governance_can_update_freelancer_reward_rate() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        let gov_token = gov_token_id.address();

        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token.clone(), Address::generate(&env)),
        );

        // Check default rate
        assert_eq!(
            dist.get_freelancer_reward_rate(),
            DEFAULT_FREELANCER_REWARD_RATE
        );

        // Update rate
        dist.set_freelancer_reward_rate(&8_000_000);
        assert_eq!(dist.get_freelancer_reward_rate(), 8_000_000);
    }

    #[test]
    fn governance_can_update_payer_reward_rate() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        let gov_token = gov_token_id.address();

        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token.clone(), Address::generate(&env)),
        );

        // Check default rate
        assert_eq!(dist.get_payer_reward_rate(), DEFAULT_PAYER_REWARD_RATE);

        // Update rate
        dist.set_payer_reward_rate(&7_000_000);
        assert_eq!(dist.get_payer_reward_rate(), 7_000_000);
    }

    #[test]
    fn updated_rates_affect_reward_calculation() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);
        let iln = MockIlnClient::new(&env, &iln_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        let gov_token = gov_token_id.address();
        let token_client = TokenClient::new(&env, &gov_token);

        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token.clone(), Address::generate(&env)),
        );

        let lp = Address::generate(&env);

        // Update LP reward rate to 20_000_000
        dist.set_lp_reward_rate(&20_000_000);

        // Accrue 100 USDC
        iln.accrue_lp(&dist_id, &lp, &HUNDRED_USDC_STROOPS);

        // Claim should give 20_000_000 instead of default 10_000_000
        let claimed = dist.claim_tokens(&lp);
        assert_eq!(claimed, 20_000_000);
        assert_eq!(token_client.balance(&lp), 20_000_000);
    }

    #[test]
    fn accrue_lp_rejects_negative_and_zero_amounts() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);
        let iln = MockIlnClient::new(&env, &iln_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token_id.address(), Address::generate(&env)),
        );

        let lp = Address::generate(&env);
        iln.accrue_lp(&dist_id, &lp, &0);
        iln.accrue_lp(&dist_id, &lp, &-1);
        iln.accrue_lp(&dist_id, &lp, &i128::MIN);

        assert_eq!(dist.get_accrual(&lp), 0);
        assert_eq!(dist.claim_tokens(&lp), 0);
    }

    #[test]
    fn accrue_lp_rejects_amounts_above_sanity_ceiling() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);
        let iln = MockIlnClient::new(&env, &iln_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token_id.address(), Address::generate(&env)),
        );

        let lp = Address::generate(&env);
        // Just over the ceiling and i128::MAX must not inflate accrual.
        iln.accrue_lp(&dist_id, &lp, &(MAX_LP_ACCRUAL_PER_CALL + 1));
        iln.accrue_lp(&dist_id, &lp, &i128::MAX);
        assert_eq!(dist.get_accrual(&lp), 0);

        // Boundary: exact ceiling is accepted.
        iln.accrue_lp(&dist_id, &lp, &MAX_LP_ACCRUAL_PER_CALL);
        let expected_units = MAX_LP_ACCRUAL_PER_CALL / HUNDRED_USDC_STROOPS;
        assert_eq!(
            dist.get_accrual(&lp),
            expected_units.saturating_mul(DEFAULT_LP_REWARD_RATE)
        );
    }

    /// #838 / #1264 / #1447 — once the constructor has run, the old
    /// `initialize` entry point is either absent (default build) or rejected
    /// with `AlreadyInitialized` (`legacy-init` build), so nobody can re-point
    /// accruals or the token.
    #[test]
    fn initialize_cannot_run_after_constructor() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register(MockIln, ());
        let iln = MockIlnClient::new(&env, &iln_id);
        let dist_id = Address::generate(&env);
        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        let gov_token = gov_token_id.address();
        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token.clone(), Address::generate(&env)),
        );
        let dist = IlnDistributionClient::new(&env, &dist_id);

        use soroban_sdk::IntoVal;
        let attacker_iln = Address::generate(&env);
        let attacker_token = Address::generate(&env);
        let res = env.try_invoke_contract::<(), soroban_sdk::Error>(
            &dist_id,
            &Symbol::new(&env, "initialize"),
            soroban_sdk::vec![&env, attacker_iln.into_val(&env), attacker_token.into_val(&env)],
        );
        assert!(res.is_err(), "initialize must not run after __constructor");

        // The constructor-chosen ILN contract and token are still in force.
        let lp = Address::generate(&env);
        iln.accrue_lp(&dist_id, &lp, &HUNDRED_USDC_STROOPS);
        assert_eq!(dist.claim_tokens(&lp), 10_000_000);
        assert_eq!(TokenClient::new(&env, &gov_token).balance(&lp), 10_000_000);
    }

    // ── Issue #1444: governed upgrade path ──────────────────────────

    /// Throwaway WASM (contracts/tests/upgrade_probe) that tests upgrade onto.
    const UPGRADE_PROBE_WASM: &[u8] =
        include_bytes!("../../tests/fixtures/upgrade_probe.wasm");

    struct UpgradeSetup {
        env: Env,
        dist: IlnDistributionClient<'static>,
        iln: MockIlnClient<'static>,
        gov_token: Address,
        authority: Address,
    }

    fn upgrade_setup() -> UpgradeSetup {
        let env = Env::default();
        env.mock_all_auths();
        let iln_id = env.register(MockIln, ());
        let dist_id = Address::generate(&env);
        let gov_token = env.register_stellar_asset_contract_v2(dist_id.clone()).address();
        let authority = Address::generate(&env);
        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token.clone(), authority.clone()),
        );
        UpgradeSetup {
            dist: IlnDistributionClient::new(&env, &dist_id),
            iln: MockIlnClient::new(&env, &iln_id),
            env,
            gov_token,
            authority,
        }
    }

    fn auth_only(s: &UpgradeSetup, who: &Address, fn_name: &str, args: Vec<soroban_sdk::Val>) {
        use soroban_sdk::testutils::{MockAuth, MockAuthInvoke};
        s.env.mock_auths(&[MockAuth {
            address: who,
            invoke: &MockAuthInvoke {
                contract: &s.dist.address,
                fn_name,
                args,
                sub_invokes: &[],
            },
        }]);
    }

    #[test]
    fn upgrade_storage_version_and_authority_set_by_constructor() {
        let s = upgrade_setup();
        assert_eq!(s.dist.get_storage_version(), CURRENT_STORAGE_VERSION);
        assert_eq!(s.dist.get_upgrade_authority(), s.authority);
        assert_eq!(s.dist.migrate(), CURRENT_STORAGE_VERSION);
    }

    #[test]
    fn upgrade_rejects_callers_other_than_upgrade_authority() {
        use soroban_sdk::IntoVal;
        let s = upgrade_setup();
        let hash = s.env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM);
        let args = soroban_sdk::vec![&s.env, hash.into_val(&s.env)];

        // Neither a random caller nor the ILN core (which drives accruals)
        // may replace the code that holds mint authority.
        auth_only(&s, &Address::generate(&s.env), "upgrade", args.clone());
        assert!(s.dist.try_upgrade(&hash).is_err());
        auth_only(&s, &s.iln.address, "upgrade", args);
        assert!(s.dist.try_upgrade(&hash).is_err());
        assert_eq!(s.dist.get_lp_reward_rate(), DEFAULT_LP_REWARD_RATE);
    }

    #[test]
    fn upgrade_by_authority_preserves_accruals_and_claims() {
        use soroban_sdk::{IntoVal, TryFromVal, Val};
        let s = upgrade_setup();
        let lp = Address::generate(&s.env);
        s.iln.accrue_lp(&s.dist.address, &lp, &(HUNDRED_USDC_STROOPS * 3));
        let claimed = s.dist.claim_tokens(&lp);
        assert!(claimed > 0);

        let hash = s.env.deployer().upload_contract_wasm(UPGRADE_PROBE_WASM);
        auth_only(&s, &s.authority, "upgrade", soroban_sdk::vec![&s.env, hash.into_val(&s.env)]);
        s.dist.upgrade(&hash);

        let call = |f: &str, key: StorageKey| -> Val {
            s.env.invoke_contract(
                &s.dist.address,
                &Symbol::new(&s.env, f),
                soroban_sdk::vec![&s.env, key.into_val(&s.env)],
            )
        };
        let version: u32 = s.env.invoke_contract(
            &s.dist.address,
            &Symbol::new(&s.env, "probe_version"),
            soroban_sdk::vec![&s.env],
        );
        assert_eq!(version, 2);
        let volume = Option::<i128>::try_from_val(
            &s.env,
            &call("persistent_get", StorageKey::LpFundedVolume(lp.clone())),
        )
        .unwrap();
        assert_eq!(volume, Some(HUNDRED_USDC_STROOPS * 3));
        let claimed_after =
            Option::<i128>::try_from_val(&s.env, &call("persistent_get", StorageKey::Claimed(lp)))
                .unwrap();
        assert_eq!(claimed_after, Some(claimed));
        let token =
            Option::<Address>::try_from_val(&s.env, &call("instance_get", StorageKey::GovToken))
                .unwrap();
        assert_eq!(token, Some(s.gov_token.clone()));
    }

    #[test]
    fn upgrade_authority_rotation_requires_current_authority() {
        use soroban_sdk::IntoVal;
        let s = upgrade_setup();
        let new_authority = Address::generate(&s.env);
        let args = soroban_sdk::vec![&s.env, new_authority.into_val(&s.env)];
        auth_only(&s, &new_authority, "set_upgrade_authority", args.clone());
        assert!(s.dist.try_set_upgrade_authority(&new_authority).is_err());
        auth_only(&s, &s.authority, "set_upgrade_authority", args);
        s.dist.set_upgrade_authority(&new_authority);
        assert_eq!(s.dist.get_upgrade_authority(), new_authority);
    }

    /// #839 — Regression: accrue_lp rejects non-ILN caller.
    #[test]
    #[should_panic]
    fn accrue_lp_rejects_non_iln_caller() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token_id.address(), Address::generate(&env)),
        );

        let lp = Address::generate(&env);
        let random_caller = Address::generate(&env);

        // Call directly from a non-ILN address — must fail auth
        env.as_contract(&random_caller, || {
            IlnDistributionClient::new(&env, &dist_id).accrue_lp(&lp, &1000);
        });
    }

    /// #839 — Regression: accrue_settlement rejects non-ILN caller.
    #[test]
    #[should_panic]
    fn accrue_settlement_rejects_non_iln_caller() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id.clone(), gov_token_id.address(), Address::generate(&env)),
        );

        let freelancer = Address::generate(&env);
        let payer = Address::generate(&env);
        let random_caller = Address::generate(&env);

        // Call directly from a non-ILN address — must fail auth
        env.as_contract(&random_caller, || {
            IlnDistributionClient::new(&env, &dist_id).accrue_settlement(
                &freelancer,
                &payer,
                &true,
            );
        });
    }

    /// Issue #861 — a governance token administered by any address other
    /// than this contract cannot be minted by `claim_tokens`, so `initialize`
    /// must reject it instead of shipping a distribution contract whose every
    /// non-empty claim reverts at runtime.
    #[test]
    #[should_panic(expected = "governance token SAC admin must be the distribution contract")]
    fn initialize_rejects_governance_token_with_foreign_sac_admin() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);

        // SAC administered by an unrelated address (EOA/multisig stand-in).
        let gov_token_id = env.register_stellar_asset_contract_v2(Address::generate(&env));
        env.register_at(&dist_id, IlnDistribution, (iln_id.clone(), gov_token_id.address(), Address::generate(&env),));
    }

    /// Issue #861 — the happy path: a SAC administered by the distribution
    /// contract passes the invariant check and `verify_mint_authority`
    /// re-confirms it against live chain state.
    #[test]
    fn verify_mint_authority_accepts_distribution_owned_sac() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);

        let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
        env.register_at(&dist_id, IlnDistribution, (iln_id.clone(), gov_token_id.address(), Address::generate(&env),));

        assert!(dist.verify_mint_authority());
    }

    /// Issue #1385 — the distribution contract advertises its interface
    /// version so the ILN core contract can perform the version handshake
    /// before wiring the dependency in.
    #[test]
    fn interface_version_reports_constant() {
        let env = Env::default();
        let dist_id = Address::generate(&env);
        let token = env.register_stellar_asset_contract_v2(dist_id.clone());
        env.register_at(
            &dist_id,
            IlnDistribution,
            (Address::generate(&env), token.address(), Address::generate(&env)),
        );
        let dist = IlnDistributionClient::new(&env, &dist_id);

        assert_eq!(dist.interface_version(), DISTRIBUTION_INTERFACE_VERSION);
    }

    /// Issue #861 / #1264 — deploying with a governance token whose SAC admin
    /// is not this contract aborts the whole deployment; a retry with a
    /// correctly administered token succeeds.
    #[test]
    fn constructor_rejects_token_without_mint_authority() {
        let env = Env::default();
        let iln_id = env.register(MockIln, ());
        let foreign_token = env
            .register_stellar_asset_contract_v2(Address::generate(&env))
            .address();
        let args = (iln_id.clone(), foreign_token, Address::generate(&env));
        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            env.register(IlnDistribution, args);
        }));
        assert!(rejected.is_err());

        let env = Env::default();
        let iln_id = env.register(MockIln, ());
        let dist_id = Address::generate(&env);
        let owned_token = env.register_stellar_asset_contract_v2(dist_id.clone());
        env.register_at(
            &dist_id,
            IlnDistribution,
            (iln_id, owned_token.address(), Address::generate(&env)),
        );
        assert!(IlnDistributionClient::new(&env, &dist_id).verify_mint_authority());
    }

    /// Issue #1264 — the mint path (`claim_tokens`) only runs with the
    /// claimer's own authorization; nobody can mint on a participant's
    /// behalf, and a failed claim mints nothing.
    #[test]
    fn claim_requires_claimer_auth_and_mints_nothing_without_it() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);
        let gov_token = env
            .register_stellar_asset_contract_v2(dist_id.clone())
            .address();
        env.register_at(&dist_id, IlnDistribution, (iln_id.clone(), gov_token.clone(), Address::generate(&env),));

        let lp = Address::generate(&env);
        MockIlnClient::new(&env, &iln_id).accrue_lp(&dist_id, &lp, &HUNDRED_USDC_STROOPS);

        env.set_auths(&[]);
        assert!(dist.try_claim_tokens(&lp).is_err());
        assert_eq!(TokenClient::new(&env, &gov_token).balance(&lp), 0);
    }

    /// Issue #1264 — reward-rate setters are gated on the bound `IlnContract`
    /// address; an unauthorized call fails and leaves the rate unchanged.
    #[test]
    fn reward_rate_setters_reject_unauthorized_caller() {
        let env = Env::default();
        env.mock_all_auths();

        let iln_id = env.register_contract(None, MockIln);
        let dist_id = Address::generate(&env);
        let dist = IlnDistributionClient::new(&env, &dist_id);
        let gov_token = env
            .register_stellar_asset_contract_v2(dist_id.clone())
            .address();
        env.register_at(&dist_id, IlnDistribution, (iln_id.clone(), gov_token.clone(), Address::generate(&env),));

        env.set_auths(&[]);
        assert!(dist.try_set_lp_reward_rate(&1).is_err());
        assert!(dist.try_set_freelancer_reward_rate(&1).is_err());
        assert!(dist.try_set_payer_reward_rate(&1).is_err());
        assert_eq!(dist.get_lp_reward_rate(), DEFAULT_LP_REWARD_RATE);
        assert_eq!(
            dist.get_freelancer_reward_rate(),
            DEFAULT_FREELANCER_REWARD_RATE
        );
        assert_eq!(dist.get_payer_reward_rate(), DEFAULT_PAYER_REWARD_RATE);
    }

    /// Issue #660 / #661 — property-based tests for the reward-conservation
    /// invariant documented in `docs/formal-verification-distribution.md`.
    /// Randomized sequences of accrual, reward-rate updates, and claims
    /// replace the fixed-scenario tests above to check the invariant holds
    /// under arbitrary interleavings, not just scripted rate-change cases.
    mod proptest_invariants {
        use super::*;
        use proptest::prelude::*;

        #[derive(Clone, Debug)]
        enum Op {
            AccrueLp(i128),
            AccrueSettlement(bool),
            SetLpRate(i128),
            SetFreelancerRate(i128),
            SetPayerRate(i128),
            Claim,
        }

        fn op_strategy() -> impl Strategy<Value = Op> {
            prop_oneof![
                (1i128..=1_000_000_000).prop_map(Op::AccrueLp),
                any::<bool>().prop_map(Op::AccrueSettlement),
                (0i128..=50_000_000).prop_map(Op::SetLpRate),
                (0i128..=50_000_000).prop_map(Op::SetFreelancerRate),
                (0i128..=50_000_000).prop_map(Op::SetPayerRate),
                Just(Op::Claim),
            ]
        }

        struct DistEnv {
            dist: IlnDistributionClient<'static>,
            iln: MockIlnClient<'static>,
            dist_id: Address,
            token: TokenClient<'static>,
            participant: Address,
        }

        fn setup_dist() -> DistEnv {
            let env = Env::default();
            env.mock_all_auths();

            let iln_id = env.register_contract(None, MockIln);
            let dist_id = Address::generate(&env);
            let dist = IlnDistributionClient::new(&env, &dist_id);
            let iln = MockIlnClient::new(&env, &iln_id);

            let gov_token_id = env.register_stellar_asset_contract_v2(dist_id.clone());
            let token = TokenClient::new(&env, &gov_token_id.address());

            env.register_at(
                &dist_id,
                IlnDistribution,
                (iln_id.clone(), gov_token_id.address(), Address::generate(&env)),
            );

            let participant = Address::generate(&env);

            DistEnv {
                dist,
                iln,
                dist_id,
                token,
                participant,
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(200))]

            /// Invariant D1 (docs/formal-verification-distribution.md § 2):
            /// cumulative tokens minted to a participant never exceeds the
            /// *highest* total_earned() value ever observed up to that
            /// point, for any interleaving of accrual, rate updates, and
            /// claims.
            ///
            /// Since rate checkpoints (#1316) value each unit at the rate in
            /// effect when it was recorded, total_earned no longer drops on a
            /// rate cut, so the running maximum equals the live value; the
            /// high-water form is kept as the weaker, original statement.
            #[test]
            fn prop_cumulative_claims_never_exceed_earned(
                ops in proptest::collection::vec(op_strategy(), 1..40),
            ) {
                let t = setup_dist();
                let mut high_water_earned: i128 = 0;
                for op in ops {
                    match op {
                        Op::AccrueLp(amount) => {
                            t.iln.accrue_lp(&t.dist_id, &t.participant, &amount);
                        }
                        Op::AccrueSettlement(on_time) => {
                            t.iln.accrue_settlement(
                                &t.dist_id,
                                &t.participant,
                                &t.participant,
                                &on_time,
                            );
                        }
                        Op::SetLpRate(rate) => {
                            t.dist.set_lp_reward_rate(&rate);
                        }
                        Op::SetFreelancerRate(rate) => {
                            t.dist.set_freelancer_reward_rate(&rate);
                        }
                        Op::SetPayerRate(rate) => {
                            t.dist.set_payer_reward_rate(&rate);
                        }
                        Op::Claim => {
                            t.dist.claim_tokens(&t.participant);
                        }
                    }
                    let cumulative_claimed = t.token.balance(&t.participant);
                    let total_earned = t.dist.get_accrual(&t.participant);
                    high_water_earned = high_water_earned.max(total_earned);
                    prop_assert!(cumulative_claimed <= high_water_earned);
                }
            }

            /// The cumulative amount minted to a participant (their gov-token
            /// balance) never decreases across a randomized operation
            /// sequence, including across rate cuts — claim_tokens only ever
            /// mints, it never burns or claws back a prior payout.
            #[test]
            fn prop_claimed_high_water_mark_is_monotonic(
                ops in proptest::collection::vec(op_strategy(), 1..40),
            ) {
                let t = setup_dist();
                let mut prev_balance: i128 = 0;
                for op in ops {
                    match op {
                        Op::AccrueLp(amount) => {
                            t.iln.accrue_lp(&t.dist_id, &t.participant, &amount);
                        }
                        Op::AccrueSettlement(on_time) => {
                            t.iln.accrue_settlement(
                                &t.dist_id,
                                &t.participant,
                                &t.participant,
                                &on_time,
                            );
                        }
                        Op::SetLpRate(rate) => {
                            t.dist.set_lp_reward_rate(&rate);
                        }
                        Op::SetFreelancerRate(rate) => {
                            t.dist.set_freelancer_reward_rate(&rate);
                        }
                        Op::SetPayerRate(rate) => {
                            t.dist.set_payer_reward_rate(&rate);
                        }
                        Op::Claim => {
                            t.dist.claim_tokens(&t.participant);
                        }
                    }
                    let balance = t.token.balance(&t.participant);
                    prop_assert!(balance >= prev_balance);
                    prev_balance = balance;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests_custody;
#[cfg(test)]
mod tests_distribution_proptest;
#[cfg(test)]
mod tests_emission_budget;
#[cfg(test)]
mod tests_lp_withdrawal_auth;
#[cfg(test)]
mod tests_reward_accounting;
#[cfg(test)]
mod tests_event_snapshots;
