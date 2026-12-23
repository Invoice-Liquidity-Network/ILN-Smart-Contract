# Distribution LP Withdrawal Authorization Audit

Scope: `contracts/iln_distribution/src/lib.rs`; tests in
`tests_lp_withdrawal_auth.rs` (plus existing `tests_custody.rs` and `test::*`).

## Terminology

* **Withdrawal** = `claim_tokens(claimer)`.
* **Pending payout** = `total_earned(claimer) - Claimed(claimer)`.
* **Treasury** = the governance-token SAC whose admin is the distribution
  contract. It mints on claim and holds no pre-funded balance.

## Authorization rules (verified)

| Operation | Who | Mechanism |
| --- | --- | --- |
| `claim_tokens(claimer)` | `claimer` | `claimer.require_auth()`; mints to `claimer` only |
| `accrue_lp`, `accrue_settlement` | bound ILN contract | `IlnContract.require_auth()` |
| `set_*_reward_rate` | bound ILN contract | same address |
| `initialize` | once | `AlreadyInitialized`; SAC admin must be this contract |

## Verified behavior

* W1: no other address can claim for, or read-modify-write, a claimer's keys.
* W2: `Claimed` is a high-water mark. Rate changes apply only to units
  recorded after them (rate checkpoints, #1316), so they never reprice what
  was already earned. A claim pays only `earned - claimed` and never claws
  back or reverts.
* W3: activity recorded under a negative rate gives a non-positive accrual
  and a 0 claim.
* W4: pending payouts and balances are per address.
* W5: `floor(volume / 100 USDC) * rate`; splitting volume cannot round up.
* W6: a failed re-initialize does not rebind the ILN address or token.
* Rejected accruals (<= 0, > `MAX_LP_ACCRUAL_PER_CALL`) are ignored and leave
  pending payouts unchanged.

## Failure behavior

| Case | Result |
| --- | --- |
| Repeated claim | returns 0, mints nothing |
| Unauthorized claim / accrual / rate change | auth failure; no state change |
| Rate change | applies only to units recorded afterwards; earlier units keep the rate they were recorded under (#1316) |
| Interrupted (mint fails) | invocation reverts; `Claimed` is written after the mint, so no unpaid claim is recorded |

## Residual risk (not changed)

* Reward rates are unbounded `i128`. Since #1316 a change applies only to
  activity recorded after it, so it cannot reprice past activity; lowering a
  rate still cannot recover tokens already minted. The only guard is that the ILN
  contract is the sole caller, so rate governance is as strong as ILN's own
  admin controls.
* `Claimed` and accrual entries live in persistent storage. If one were
  archived, access requires restoration rather than reading as zero, so a
  claim cannot be replayed through expiry. Operators should keep TTLs extended.
