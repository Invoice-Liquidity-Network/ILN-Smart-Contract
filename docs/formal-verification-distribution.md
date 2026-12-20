# Formal Verification Specification — iln_distribution Reward Accounting

## 1. Overview

This document defines the reward-conservation invariant for `iln_distribution`
and describes how it's verified. It complements
[`docs/formal-verification.md`](formal-verification.md) (invoice lifecycle)
and [`docs/formal-verification-insurance.md`](formal-verification-insurance.md)
(insurance pool solvency).

**Target Contract:** `contracts/iln_distribution/src/lib.rs`

`iln_distribution` accrues governance-token rewards for LPs (proportional to
funded volume), freelancers, and payers (flat, per settlement) as the ILN
contract reports activity, then mints those rewards on demand via
`claim_tokens`. Reward *rates* (`set_lp_reward_rate`,
`set_freelancer_reward_rate`, `set_payer_reward_rate`) are governance-configurable
and can change at any point in a participant's lifecycle, including between
when volume/settlements accrue and when they're claimed.

---

## 2. Invariant D1 — Cumulative claims never exceed the high-water mark of earned rewards

**Property:** For any participant and any interleaving of `accrue_lp` /
`accrue_settlement` (accrual), `set_*_reward_rate` (rate updates), and
`claim_tokens` (claims), the total amount ever minted to that participant via
`claim_tokens` never exceeds the *highest* value `total_earned()` has ever
taken on up to that point — i.e. `claim_tokens` never mints value that wasn't
earned under *some* reward rate that was live at the time, no matter how many
times rates change mid-lifecycle. This is the "rewards are conserved — no
value created" property the source issue asks for, made precise.

Since rate checkpoints (Issue #1316), each reward unit is valued once, at the
rate in effect when it is recorded, so `total_earned()` never decreases while
rates are non-negative and the high-water mark equals the live value. D1 is
kept in its original high-water form, which still holds and is weaker.

**Enforcement (`lib.rs::claim_tokens`):**
```rust
let balance = Self::reward_balance(&env, &claimer); // same as get_reward_balance
// balance.claimable = max(total_earned - total_claimed, 0)
if balance.claimable <= 0 { return 0; }
// ... mint `claimable` ...
already_claimed = already_claimed.saturating_add(claimable); // == total_earned
```
Each call sets `already_claimed` to exactly `total_earned` at that moment
(via `already_claimed + claimable = already_claimed + (total_earned -
already_claimed) = total_earned`), so cumulative minted amount tracks
`total_earned` as a monotonically non-decreasing high-water mark and can
never exceed it.

**Property test:** `prop_cumulative_claims_never_exceed_earned` (in
`contracts/iln_distribution/src/lib.rs`, `mod test`) — a randomized sequence
of `accrue_lp`, `accrue_settlement`, rate updates, and `claim_tokens` calls
for a single participant asserts, after every operation, that the
participant's on-chain token balance (= cumulative minted) never exceeds
`get_accrual()` (`total_earned`) evaluated immediately afterward.

**Property test:** `prop_claimed_high_water_mark_is_monotonic` — the same
kind of randomized sequence asserts the *cumulative claimed* amount itself
never decreases across successive `claim_tokens` calls, including across
rate cuts — `claim_tokens` only ever mints; it never mints a negative amount
or rolls the mark backwards.

**Regression coverage (existing, fixed-scenario):**
`updated_rates_affect_reward_calculation` and
`update_reward_params_affects_lp_rewards` cover single, specific rate-change
sequences; the property tests above generalize this to arbitrary sequences
and interleavings.

---

## 3. Rate checkpoints and emission bound (Issues #1316, #1319)

**Accrual-time pricing.** When `accrue_lp` / `accrue_settlement` records new
reward units (whole 100 USDC of cumulative LP volume, or one settlement), it
adds `new_units × current_rate` to the participant's `PricedReward` for that
role. A later rate change only affects units recorded after it. The LP
rounding remainder (volume below the next whole 100 USDC) is carried in the
cumulative volume and priced when it completes a unit, so no stroop of
volume is counted twice or dropped.

**Checkpoints.** Each rate change appends a `RateCheckpoint` (rate, ledger,
protocol-wide units recorded so far). Checkpoint 0 is the genesis rate.

**Migration.** Deployments that predate checkpoints have cumulative counters
but no priced state. Their unpriced units are valued at the genesis rate,
which is captured by `init_rate_checkpoints` or, if that is never called,
by the first rate change (before it writes the new rate). Either way the
rate that valued the activity before the upgrade keeps valuing it, so no
earned reward is repriced. A participant's legacy units are written into
`PricedReward` the next time that role accrues.

**Emission bound.** The governance token is a Stellar Asset Contract with no
supply cap of its own. For any run, protocol-wide issuance (minted plus
still-claimable) equals `Σ units × rate-at-recording` exactly and is at most
`Σ_role max_rate(role) × units(role)`. `tests_emission_budget.rs` checks both
after every step, against an exact integer model, and reports the first
step that would break them.

### Residual risks

- **No protocol-level ceiling on reward rates.** `set_lp_reward_rate` /
  `set_freelancer_reward_rate` / `set_payer_reward_rate` accept any `i128`.
  Governance (the `iln_contract` address) is the only guard; the emission
  bound above is relative to the rates governance chooses.
- **Negative rates.** A negative rate lowers `PricedReward` for units
  recorded while it is set. Claims never go negative (`claimable` is clamped
  to 0) and nothing already minted is clawed back.
- **Saturation.** Reward arithmetic saturates at `i128::MAX` rather than
  overflowing; a saturated participant cannot be minted more than
  `i128::MAX` in total.

---

## 4. Coverage

| Property | Verified by |
|---|---|
| D1 — cumulative claims never exceed cumulative earned | `prop_cumulative_claims_never_exceed_earned` |
| Claimed high-water mark is monotonic | `prop_claimed_high_water_mark_is_monotonic` |
| Fixed-scenario rate-change regression | `updated_rates_affect_reward_calculation`, `update_reward_params_affects_lp_rewards` |
| Rate change does not reprice earlier activity (#1316) | `tests_reward_accounting::activity_on_both_sides_of_rate_change_sums_old_and_new_accrual`, `matches_reference_model_across_rate_changes_and_claims` |
| Legacy deployment migration (#1316) | `legacy_deployment_lazy_migration_does_not_reprice_earned`, `legacy_deployment_explicit_init_rate_checkpoints` |
| Earned / claimed / claimable reconcile (#1317) | `reward_balance_*` |
| Role breakdown sums to `get_accrual` (#1318) | `breakdown_*` |
| Issuance equals model and stays within budget (#1319) | `tests_emission_budget::*` |
| No double-claim without new accrual | `lp_earns_on_funding_and_cannot_double_claim` |
| Double-init always rejected | `initialize_rejects_double_init` |
| Non-ILN caller rejected for accrue_lp | `accrue_lp_rejects_non_iln_caller` |
| Non-ILN caller rejected for accrue_settlement | `accrue_settlement_rejects_non_iln_caller` |

---

## 5. Error Path Coverage (Batch 3)

### 5.1 Initialization Guard

| Error Condition | Behavior | Test |
|---|---|---|
| `initialize` called twice | Panics with `"already initialized"` | `initialize_rejects_double_init` |

**Invariant:** The `Initialized` storage key is set exactly once. Any subsequent call to `initialize` must fail before writing any state.

### 5.2 Cross-Contract Authorization Boundary

| Function | Authorized Caller | Unauthorized Caller Behavior | Test |
|---|---|---|---|
| `accrue_lp` | ILN core contract only | Panic (auth failure) | `accrue_lp_rejects_non_iln_caller` |
| `accrue_settlement` | ILN core contract only | Panic (auth failure) | `accrue_settlement_rejects_non_iln_caller` |
| `set_lp_reward_rate` | ILN core contract only | Panic (auth failure) | Existing governance tests |
| `set_freelancer_reward_rate` | ILN core contract only | Panic (auth failure) | Existing governance tests |
| `set_payer_reward_rate` | ILN core contract only | Panic (auth failure) | Existing governance tests |
| `claim_tokens` | Claimer only | Panic (auth failure) | Existing claim tests |

**Invariant:** Every state-mutating function either requires ILN core contract authorization (for accrual/config functions) or the participant's own authorization (for claims). No third-party caller can trigger state changes.

### 5.3 Defensive Input Validation

| Condition | Function | Behavior |
|---|---|---|
| `amount_usdc_equivalent <= 0` | `accrue_lp` | Silently ignored (no accrual) |
| `amount_usdc_equivalent > MAX_LP_ACCRUAL_PER_CALL` | `accrue_lp` | Silently ignored (no accrual) |

Tests: `accrue_lp_rejects_negative_and_zero_amounts`, `accrue_lp_rejects_amounts_above_sanity_ceiling`
