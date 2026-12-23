# Backstop Balances and Claim Reserves

**Issue:** #1353 · **Scope:** `contracts/insurance_pool` · **Audience:** claimants (LPs) and pool operators · **Companion:** [insurance-pool-claim-accounting.md](insurance-pool-claim-accounting.md) (the verified accounting invariants and tests this guide's claims are checked against), [insurance-pool-design.md](insurance-pool-design.md)

This guide explains, in the pool's own token units, when a capital backstop top-up becomes claimable, how a claim draws on liquid balance versus backstop, and how the reserve recovers afterward. All three worked examples below trace through `contracts/insurance_pool/src/lib.rs`'s actual arithmetic (`claim`, `deposit_premium`, `top_up_backstop`); none of it is a payout guarantee — see [§4](#4-what-this-guide-does-not-promise).

## 1. The three numbers that matter

| Term | Storage key | Meaning |
|---|---|---|
| **Liquid balance** | `Balance` (instance) | Funds from enrollment/premium deposits, immediately available to a claim. |
| **Capital backstop** | `BackstopBalance` (instance) | A separate accounting balance, funded by `top_up_backstop` and by a governance-configured share of every premium deposit. Drawn **only after** liquid balance is exhausted. |
| **Total reserve** | `get_total_reserve()` | `Balance + BackstopBalance`. This is the number that bounds what `claim` can ever pay out — see `INV-CLAIM2` in the companion doc. |

**There is no fourth, "reserved for pending claims" bucket.** A claim that has entered its review window (`enforce_claim_review_gate`, Issue #828) has not had any funds set aside for it — `Balance`/`BackstopBalance` stay exactly as they were, fully available to any other eligible claim, until the moment `claim()` actually executes and atomically debits them. The review window is a *timing* gate, not a *funds-reservation* mechanism.

**Backstop funds are claimable from the instant they're credited** — `top_up_backstop` and `deposit_premium`'s automatic diversion both write straight to `BackstopBalance`, and `get_total_reserve`/`claim` read it unconditionally. There is no separate activation step and no delay.

## 2. How a claim draws on the two balances

From `claim(env, invoice_id, lp)`:

```text
available     = Balance + BackstopBalance
coverage      = get_tiered_coverage(lp)            // allocated cap, from cumulative premiums
payout        = min(coverage, available)
from_balance  = min(payout, Balance)                // liquid drained first
from_backstop = payout - from_balance               // backstop absorbs only the shortfall
```

`Balance` and `BackstopBalance` are debited by `from_balance`/`from_backstop` respectively, in the same invocation that transfers `payout` to the LP — this is checks-effects-interactions (Issue #827/#1195): the accounting write happens before the token transfer, and a Soroban trap during the transfer rolls back the whole invocation, counters included. See `INV-CLAIM3`/`INV-CLAIM4` for the proved conservation and draw-order properties.

### 2.1 Example — no backstop in play

A pool with `Balance = 20,000`, `BackstopBalance = 0` (never topped up), coverage cap `10,000`. An LP who has paid ≥ 50% of the cap in premiums sits in tier 4 (150% of cap):

```text
coverage      = 15,000
available     = 20,000 + 0 = 20,000
payout        = min(15,000, 20,000) = 15,000
from_balance  = min(15,000, 20,000) = 15,000
from_backstop = 15,000 - 15,000 = 0
```

Result: `Balance = 5,000`, `BackstopBalance = 0` — the backstop is never touched when liquid balance alone covers the payout.

### 2.2 Example — partial backstop use

Same pool and LP, but liquid balance has been drawn down by earlier claims and a backstop top-up of `10,000` has since been made: `Balance = 6,000`, `BackstopBalance = 10,000`.

```text
coverage      = 15,000
available     = 6,000 + 10,000 = 16,000
payout        = min(15,000, 16,000) = 15,000
from_balance  = min(15,000, 6,000) = 6,000
from_backstop = 15,000 - 6,000 = 9,000
```

Result: `Balance = 0`, `BackstopBalance = 1,000` — liquid balance is fully drained before the backstop absorbs the remaining `9,000`. The LP still receives the full `15,000` payout in one transfer; nothing distinguishes to them which balance it came from.

### 2.3 Example — reserve recovery

Continuing from §2.2 (`Balance = 0`, `BackstopBalance = 1,000`), the reserve recovers through the same two paths that funded it originally:

- **Explicit top-up.** The configured admin calls `top_up_backstop(from, amount)`; `from` must authorize the token transfer. A `5,000` top-up moves `BackstopBalance` straight to `6,000` — this is the *only* function that lets anyone add capital directly to the backstop rather than the liquid balance.
- **Automatic diversion from new premiums.** Each `deposit_premium(lp, amount)` call splits `amount` by the governance-configured `BackstopFundingBps` (`set_backstop_funding_bps`/`get_backstop_funding_bps`; `0` disables diversion entirely) *before* crediting either balance:

  ```text
  backstop_share = amount * BackstopFundingBps / 10_000
  liquid_share    = amount - backstop_share
  ```

  At a configured `2,000` bps (20%), `10,000` of new premium deposits (in any combination of LPs/amounts) adds `2,000` to `BackstopBalance` and `8,000` to `Balance` over those deposits — both balances recover together, in a fixed ratio, with no catch-up priority given to either one.

Neither recovery path requires — or even checks — that the backstop was ever drawn down by a prior claim; a top-up or a premium deposit behaves identically whether `BackstopBalance` is currently `0` or already full.

## 3. What each claim outcome does to the reserve

| Transition | Effect on `Balance` / `BackstopBalance` |
|---|---|
| Claim **filed** (evidence attached, Issue #828) | None — no funds move or get set aside. |
| Review window **elapses**, claim **pays** (`claim()` succeeds) | Debited by `from_balance` / `from_backstop` exactly once, atomically with the token transfer (§2). |
| Claim **rejected** by a gate (`AlreadyClaimed`, `PoolEmpty`, `SolvencyCircuitOpen`, review-gate errors) | None — every rejection path in `claim()` runs its checks *before* any storage write (`INV-CLAIM5`; see `already_claimed_rejection_leaves_counters_unchanged` and siblings in the companion doc's test map). |
| Review window **expires without a successful claim** | None — there is nothing to release, since nothing was ever set aside (§1). A later successful `claim()` for the same `invoice_id` is simply the first debit against the still-fully-available reserve. |

The second row is the only one that changes either balance. This is the basis for the stronger claim at the top of this guide: a pending or expired review never counts against `get_total_reserve()`, and a second claim attempt never double-spends a reservation that was never made.

## 4. What this guide does not promise

- **Not a payout guarantee.** `get_tiered_coverage` bounds the *allocated* coverage; `available` bounds what the pool can actually pay. When `available < coverage`, the LP receives `available`, not the full tier (`payout = min(coverage, available)` — see §2). A pool with `BackstopBalance = 0` and a drained `Balance` pays `PoolEmpty` regardless of coverage tier.
- **Not a reconciliation mechanism.** `Balance` and `BackstopBalance` are accounting counters, not a sweep of the contract's actual token balance (companion doc, RR-3). A token sent directly to the pool's address outside `deposit_premium`/`top_up_backstop` is not reflected in either number.
- **Does not change claim eligibility, reserve calculation, or payout behavior.** This is a documentation-only change; every number above is read directly from the existing `claim`/`deposit_premium`/`top_up_backstop` implementations, not a new or proposed policy.
