# Cancellation & Expiry Accounting (Issue #1173)

Scope: the two terminal paths in `contracts/invoice_liquidity` that finish an
invoice *without* a settlement or a default — `cancel_invoice` (freelancer) and
`expire_invoice` (permissionless). The audit verifies they cannot retain funded
obligations or leave queue / reputation state inconsistent.

The original audit was observational. Issue #1431 since changed the expiry
path (past-due `PartiallyFunded` invoices are expirable and refunded) and
Issue #1430 removed the side-effect expiry writes; both are reflected below.

Suggested companion tests: `contracts/invoice_liquidity/src/tests_cancel_expire_accounting.rs`.

## Non-goals

- `mark_paid` / `claim_default` / dispute refund accounting (separate audits).
- Storage-layout or migration changes. Both paths already ship with their own keys.
- Any change to the fund-queue lifecycle; `recover_fund_queue` (Issues
  #1020/#1021) is treated as-is.

## Entry points & authorization

| Entry point | Authorized caller | State precondition | Time precondition |
| --- | --- | --- | --- |
| `cancel_invoice(invoice_id)` | **freelancer / submitter** (`require_submitter_by_id`) | `status ∈ {Pending, PartiallyFunded}` | none |
| `expire_invoice(invoice_id)` | **anyone** (no auth) | `status ∈ {Pending, PartiallyFunded}` | `now > due_date` (strict) |

Both take the reentrancy lock (`expire_invoice` since #1431, because it can now move funds).

## Accounting model

### Cancellation

| From state | Behavior | Refund |
| --- | --- | --- |
| `Pending` | → `Cancelled`; emit `InvoiceCancelled` | none (no funders) |
| `PartiallyFunded` | → `Cancelled` (CEI: state saved before transfers); emit `InvoiceCancelled` | each LP refunded `fund_amt − fund_amt·rate/10_000` = exactly the principal it paid |
| `Funded` | rejected (`AlreadyFunded`) | — |
| `Paid` / `Defaulted` / `Appealed` / `Disputed` / `Expired` / `Cancelled` | rejected with the matching typed error | — |

The refund equals the LP's original outlay because the contract funded with
`cost = fund_amount − fund_amount·rate/10_000`, using the same native-precision
`fund_amount` it records (Issue #1443). Since #1431/#1432 both the charge and
the refund go through one helper (`tranche_cost`), and the refund block is
shared with partial expiry (`close_partially_funded`), so the two paths cannot
drift. Caveat: the funder list aggregates per address, so an LP that funded the
same invoice in *k* separate tranches is refunded `floor`-rounded once on the
sum, which can be up to `k − 1` base units less than it paid (never more). LPs
that each funded once are refunded exactly. Cancellation is therefore
**value-neutral**: the LP's balance and the contract's token balance both return
to their pre-funding values.

### Expiry

| From state | Behavior | Refund |
| --- | --- | --- |
| `Pending`, `now > due_date` | → `Expired`; emit `InvoiceExpired` | none (no funders) |
| `PartiallyFunded`, `now > due_date` | compute refunds → `Expired` (CEI) → release outstanding principal → refund each funder (`pay_or_escrow`, reason `CancellationRefund`) → burn NFT → clear fund queue (+ `FundQueueRecovered`) → emit `PartialFundingExpired`, then `InvoiceExpired` | each LP refunded exactly what it paid, as for cancellation |

Past the due date `fund_invoice` rejects both `Pending` and `PartiallyFunded`
invoices with `InvoiceExpired` and writes nothing (Issues #1430/#1431). It
used to write `Expired` before returning the error, but an `Err` rolls every
write back, so that never reached the ledger.

## Failure & rollback behavior

| Condition | Entry point | Error |
| --- | --- | --- |
| `status == Funded` | both | `AlreadyFunded` |
| `status == Paid` | both | `AlreadyPaid` |
| `status == Defaulted` | both | `InvoiceDefaulted` |
| `status == Appealed` | both | `InvoiceAppealed` |
| `status == Disputed` | both | `InvoiceDisputed` |
| `status == Expired` | both | `InvoiceExpired` |
| `status == Cancelled` | both | `AlreadyCancelled` |
| `now <= due_date` (checked after status) | expire | `NotYetDefaulted` |
| refund arithmetic overflow | both | `ArithmeticOverflow` (before any write) |
| not the freelancer | cancel | auth failure |
| paused | cancel | `ContractPaused` |
| invoice missing | both | `InvoiceNotFound` |

All rejections return `Err`, so Soroban rolls back any partial state (and the
reentrancy lock) atomically.

## Invariants

- **INV-CX1** — `cancel_invoice` requires the freelancer/submitter's authorization.
- **INV-CX2** — `cancel_invoice` accepts only `Pending` and `PartiallyFunded`;
  a `Funded` invoice (a live obligation) is never cancellable away.
- **INV-CX3** — cancelling a `PartiallyFunded` invoice refunds every funder
  exactly the principal it paid (net of the discount); the operation is
  value-neutral for both the LPs and the contract.
- **INV-CX4** — `expire_invoice` is permissionless, accepts only `Pending` and
  `PartiallyFunded`, and requires `now > due_date` (strict `>`); `now ==
  due_date` is rejected with `NotYetDefaulted`. It succeeds once; a second call
  returns `InvoiceExpired`.
- **INV-CX7** — expiring a `PartiallyFunded` invoice refunds every funder
  exactly what it paid (same helper as INV-CX3), lowers
  `get_outstanding_principal(token)` by `amount_funded`, and burns the
  position NFT (Issue #1431).
- **INV-CX5** — neither cancel nor expire mutates reputation counters; an
  unfunded expiry is no-fault (never counted as a default) and a voluntary
  cancellation is neutral.
- **INV-CX6** — cancel and a `Pending` expiry do not clear fund-queue state
  (queue, resolution, resolved-at, opened-at); reclamation is the explicit,
  permissionless job of `recover_fund_queue`. A `PartiallyFunded` expiry
  clears it inline (#1431).

## Verified findings

- **VF-CX1 — cancellation leaves stale funded metadata.** Cancelling a
  `PartiallyFunded` invoice refunds the principal but does **not** reset
  `amount_funded`, clear the `InvoiceFunders` list, or remove the invoice from
  each LP's `LpInvoices` index. The invoice is terminal, so this is
  stale-but-inert state (no double-refund path exists), but any consumer that
  reads `amount_funded` / LP portfolios without checking `status` will see a
  cancelled invoice as still "funded".
- **VF-CX2 — queue state is not cleared by cancel/expire.** A `Pending` or
  `PartiallyFunded` invoice can carry a non-empty fund queue and a resolved
  `QueueResolution`; cancelling or expiring it leaves that storage in place
  until `recover_fund_queue` is called. `recover_fund_queue` detects the
  non-fundable status and purges all queue state (returns `Ok(None)`).
- **VF-CX3 — no expiry for partially funded invoices. Resolved by Issue
  #1431.** The due date is now the funding cutoff for `PartiallyFunded`
  invoices too, and anyone can expire one past due, which refunds the partial
  funders.

## Residual risks

- **RR-CX1** — *Resolved by Issue #1431.* Partial funding previously had no
  deadline and LP capital could stay locked if the freelancer never cancelled.
  The cutoff is now `due_date` (no separate, earlier configurable cutoff).
- **RR-CX2** — `LpInvoices` is an append/remove index that is only pruned on
  `transfer_lp_position`; terminal states other than a transfer (cancel, expiry,
  settlement) leave the entry, so consumers must filter by invoice status.
- **RR-CX3** — Stale `amount_funded` / funder list on a cancelled invoice
  (VF-CX1) is a UI/operator-integration hazard; no on-chain normalization
  exists.
- **RR-CX4** — Queue reclamation depends on someone calling
  `recover_fund_queue`; until then the queue storage lingers (TTL-bounded) for
  cancelled/expired invoices.

## Test mapping

| Test | Covers |
| --- | --- |
| `test_cancel_requires_freelancer_authorization` | INV-CX1 |
| `test_cancel_pending_invoice_succeeds` | INV-CX2 |
| `test_cancel_funded_invoice_rejected` | INV-CX2 |
| `test_cancel_paid_invoice_rejected` | failure table |
| `test_cancel_defaulted_invoice_rejected` | failure table |
| `test_cancel_appealed_invoice_rejected` | failure table |
| `test_cancel_disputed_invoice_rejected` | failure table |
| `test_cancel_expired_invoice_rejected` | failure table |
| `test_cancel_twice_rejected` | failure table |
| `test_cancel_missing_invoice_rejected` | failure table |
| `test_cancel_blocked_when_paused` | failure table |
| `test_cancel_partially_funded_refunds_principal_value_neutral` | INV-CX3 |
| `test_cancel_partially_funded_refunds_every_funder` | INV-CX3 |
| `test_cancel_partially_funded_leaves_stale_funded_metadata` | VF-CX1 |
| `test_expire_is_permissionless` | INV-CX4 |
| `test_expire_requires_past_due_date` | INV-CX4 |
| `test_expire_partially_funded_before_due_rejected` | INV-CX4 |
| `test_expire_funded_rejected` | INV-CX4 |
| `test_expire_paid_rejected` | failure table |
| `test_expire_twice_rejected` | failure table |
| `test_expire_missing_invoice_rejected` | failure table |
| `test_expire_does_not_penalize_reputation` | INV-CX5 |
| `test_cancel_does_not_penalize_reputation` | INV-CX5 |
| `test_cancel_does_not_clear_fund_queue_resolution` | INV-CX6 / VF-CX2 |
| `test_expire_leaves_fund_queue_until_recovered` | INV-CX6 / VF-CX2 |
| `test_partial_expiry_refunds_every_funder_and_blocks_funding` | INV-CX4 / INV-CX7 / VF-CX3 |
| `test_partial_expiry_multi_funder_rounding_is_exact` | INV-CX7 |
| `test_partial_expiry_releases_outstanding_principal` | INV-CX7 |
| `test_partial_expiry_clears_fund_queue_state` | INV-CX6 |
| `test_partial_expiry_burns_position_nft` | INV-CX7 |
| `test_partial_expiry_emits_partial_expired_then_expired` | events |
| `test_partial_cancel_and_expiry_refund_identically` | INV-CX3 / INV-CX7 |

## Compatibility

- No `DataKey`, `InvoiceStatus`, error code or entry-point signature changes.
- Issue #1431 adds one event (`PartialFundingExpired`) and changes
  `expire_invoice`/`fund_invoice` behavior as described above.
- `tests_cancel_expire_accounting` was not declared as a module until #1431,
  so the tests listed above had not been running; they do now.
