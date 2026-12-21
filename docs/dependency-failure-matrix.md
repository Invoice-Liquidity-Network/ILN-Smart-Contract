# Dependency Failure Matrix

**Issue:** #1389 · **Scope:** `invoice_liquidity` · **Companion:** [custody-and-payout-matrix.md](custody-and-payout-matrix.md) (token movement and payout-escrow semantics), [oracle-attack-economics.md](oracle-attack-economics.md) (oracle manipulation, out of scope here)

For each invoice lifecycle operation that calls an external contract (an oracle, the insurance pool, or the distribution contract), this document states: which call is made, what the caller observes when the dependency fails, and whether invoice/token/escrow state survives that failure. Every row below is derived from the current call site and, where one exists, the test that exercises it — not from a compatibility promise this repository does not make. Soroban's atomicity backs every "no partial state" claim: an invocation that returns `Err` or traps rolls back **all** of its storage writes and token transfers, not just the one touching the failed call (`docs/custody-and-payout-matrix.md#1-how-custody-works`).

## 1. Summary

| Operation | External call | On dependency failure | Invoice/token state | Retryable? |
|-----------|---------------|------------------------|----------------------|------------|
| Funding — identity check (multi-oracle quorum) | `try_invoke_contract(oracle, "get_payer_data")` per registered feeder | Disagreement/stale/unverified feeders contribute "no opinion"; the call itself never fails | Rejected with a typed error **before** any state write | Yes — immediately, same invocation retried after the condition clears |
| Funding — identity check (legacy single oracle) | `invoke_contract(oracle, "get_payer_data")` (non-`try`) | A reverting/trapping oracle propagates and traps the whole `fund_invoice` call | None — the invocation never committed | Yes, but the *transaction* traps rather than returning a typed `Err`; only after the oracle or config is fixed |
| Funding — distribution notify | `invoke_contract(dist_contract, "accrue_lp")` (non-`try`) | A reverting distribution contract traps `fund_invoice` | None — the LP's deposit, the freelancer's payout and every storage write in that call roll back | Yes, but only once an admin repoints or fixes the distribution contract (no self-service recovery) |
| Settlement — fee payout | `pay_or_escrow` → token `transfer` | Frozen/unreceiving recipient: no transfer attempted | Escrowed as `PendingPayout`; settlement still completes | N/A for settlement; the recipient claims later via `claim_pending_payout` |
| Settlement — distribution notify | `invoke_contract(dist_contract, "accrue_settlement")` (non-`try`) | Same as the funding-side notify: a reverting distribution contract traps `mark_paid` | None — fee payout, every funder's share and the `Paid` status transition all roll back | Yes, only after an admin fixes the distribution contract |
| Default — principal refund | `pay_or_escrow` → token `transfer`, per funder | A frozen/unreceiving funder: no transfer attempted | That funder's share is escrowed; other funders and the `Defaulted` transition are unaffected | N/A for the default itself; escrow claimed later |
| Default / insurance claim | `try_is_enrolled` then `try_claim` on the configured insurance pool | Unreachable, paused, empty, or reverting pool: both calls degrade to "not enrolled" / "not compensated" | `claim_default` still completes (refund + `Defaulted` status) — the insurance top-up is simply skipped | No automatic retry of the claim; `claim_default` itself is one-shot per invoice (status-gated) |
| Appeal (`resolve_appeal`) | **None.** Pure local state (reputation score, invoice status). | — | — | — |

## 2. Detail, by operation

### 2.1 Funding — `fund_invoice`

Identity verification only runs when the caller passes `require_oracle_verification = true`; with `false` it is skipped entirely and this section does not apply.

The check runs through `oracle_registry::evaluate_identity_verification` (`contracts/invoice_liquidity/src/oracle_registry.rs:1446`), called from `fund_invoice` (`contracts/invoice_liquidity/src/lib.rs:3014`) **before** any of `fund_invoice`'s state writes (`amount_funded`, `InvoiceFunders`, the freelancer payout). Every failure below is therefore a plain `Err` return with nothing to roll back:

| Outcome | Returned error | Cause |
|---|---|---|
| `QuorumDisagreement` | `PayerUnverified` | Registered Identity feeders disagree, or too few respond fresh + verified, to reach the configured quorum |
| `CircuitOpen` | `OracleCircuitOpen` | Every oracle registered for this feed/token is circuit-tripped from repeated staleness |
| `TimestampRegression` | `OracleTimestampRegression` | A feeder's reported timestamp moved backwards (replayed/rolled-back data) |
| `DuplicateUpdate` | `OracleDuplicateUpdate` | Too many consecutive identical timestamps from a feeder |
| `Stale` | `OracleDataStale` | Data older than `max_oracle_age_ledgers` |
| `Unverified` | `PayerUnverified` | The oracle reports the payer is not verified |

If one or more Identity feeders are registered (`add_identity_oracle`), **every** registered feeder is queried via `classify_identity_feeder`'s non-panicking `try_invoke_contract` (`oracle_registry.rs:1728`); a feeder that reverts, traps, or returns an undecodable payload contributes `FeederHealth` "no opinion" rather than aborting the quorum computation — quorum is reached, or not, using whichever feeders actually answered. **The call itself cannot fail `fund_invoice`'s transaction; only the typed outcomes above can.**

If no Identity feeders are registered, resolution falls back to the legacy single-oracle path (per-token override, then feed-type default, then `Config.price_oracle`). That path's final call is a bare, non-`try` `invoke_contract` (`oracle_registry.rs` — "the single-oracle path's `invoke_contract` is left to propagate exactly as `fund_invoice` already allowed"). A reverting or unresponsive single oracle therefore **traps the whole `fund_invoice` invocation** instead of returning a typed error — Soroban rolls back the attempt, so no state is corrupted, but the caller sees a trap, not an `Err`. This is a pre-existing, documented gap (no circuit-breaker on this one legacy branch) rather than new behavior introduced here.

Once identity verification (if run) passes, `fund_invoice` ends by calling `notify_distribution_funding` (`lib.rs:3197`, implementation at `lib.rs:4912`), a non-`try` `invoke_contract("accrue_lp")` against the configured `DistributionContract`. This runs **after** the LP's token transfer and every storage write for this call. A reverting distribution contract traps here too, and because Soroban invocations are all-or-nothing, the trap unwinds the LP's deposit, the freelancer's payout and the status transition along with it — `fund_invoice` behaves as if it had never been called. This matches `custody-and-payout-matrix.md` finding **F-11**: a misconfigured distribution contract blocks funding (and settlement — see below) for every invoice until an admin repoints `DistributionContract`. If `DistributionContract` is unset, `notify_distribution_funding` returns immediately and funding is unaffected.

### 2.2 Settlement — `mark_paid`

The fee and each funder's share are paid via `token_safety::pay_or_escrow` (`lib.rs:3610`, `lib.rs:3659`), which checks `is_authorized` before transferring and falls back to crediting `PendingPayout`/`PendingPayoutTotal` instead of transferring when the recipient cannot receive the token (frozen trustline, missing authorization, etc. — Issue #1072). This never fails `mark_paid`: the escrowed amount is claimable later via `claim_pending_payout`, covered in [custody-and-payout-matrix.md §2.1 C7](custody-and-payout-matrix.md#21-invoice_liquidity). See `tests_token_safety.rs::frozen_fee_recipient_does_not_block_settlement` and `::escrow_accumulates_per_recipient_and_token`.

`mark_paid` ends, after every payout above, with `notify_distribution_settlement` (`lib.rs:3672`, implementation `lib.rs:4929`), the settlement counterpart of the funding-side notify — same non-`try` `invoke_contract`, same all-or-nothing consequence: a reverting `DistributionContract` traps the entire settlement, unwinding the fee payout, every funder's share, and the `Paid` transition. Recovery requires an admin to repoint `DistributionContract`; there is no partial settlement to clean up afterward because nothing committed.

### 2.3 Default — `claim_default`

Called by a funder (`funder.require_auth()`, `funder ∈ InvoiceFunders`). Two independent external touchpoints, in this order (`lib.rs:3762` onward):

1. **Principal refund**, per funder, via `pay_or_escrow` (`lib.rs:3824`) — same graceful escrow-on-freeze behavior as settlement. A frozen funder's share is escrowed; it does not block the other funders' refunds or the `Defaulted` transition.
2. **Insurance claim** (`lib.rs:3839`–`3858`), only when an insurance pool is configured and the claiming funder is enrolled: `try_is_enrolled` then `try_claim` against `InsurancePoolInterfaceClient`, both via Soroban's graceful `try_invoke_contract` path. The code comment at the call site states the intent directly: *"Handled via try_* so a paused/empty/unreachable pool degrades gracefully: claim_default still completes ... rather than reverting the whole default over an optional insurance top-up."* Any outcome other than `Ok(Ok(payout))` is treated as "not compensated" (`compensated = false, payout = 0`), recorded in the `insurance_claim_attempted` event, and `claim_default` still returns `Ok`.

`claim_default` itself is one-shot per `(invoice, funder)` — the status gate (`InvoiceStatus::Defaulted` check) means a second call for the same funder is rejected outright, so there is no "retry the insurance claim alone" path; it is bundled into the single default call and only ever attempted once. See `tests_insurance_integration.rs` and `test_claim_default_twice_fails`.

### 2.4 Appeal — `resolve_appeal`

`resolve_appeal` (`lib.rs:4002`) only restores the payer's pre-default reputation score and flips `InvoiceStatus` back to `Defaulted`. It reads and writes local contract storage exclusively — no oracle, insurance pool, or distribution contract call of any kind. There is no dependency-failure row for this operation because there is no dependency.

## 3. What this document does not claim

- It does not cover the oracle **Price** feed used by `get_contract_stats` (`invoice.rs:1219`) — that path degrades a reporting read, not a lifecycle state transition, and is out of scope for this matrix.
- It does not generalize the distribution-notify failure mode to any other cross-contract call; `AddToken`, `UpdateFeeRate`, and the other governance-executed actions each have their own (already covered by `iln_governance`'s own retry/rollback tests — see `test_execute_proposal_call_failure_reverts_to_passed`).
- Oracle manipulation and quorum-selection economics are covered by [oracle-attack-economics.md](oracle-attack-economics.md), not here.
