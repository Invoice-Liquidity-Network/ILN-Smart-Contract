# Token Deauthorization & Payout Recovery Playbook (Issue #1331)

**Audience:** operators / on-call responding to "my payout never arrived"
reports, and the support person answering a recipient whose funds are
safely escrowed.

**What this is:** a runbook for one specific incident class — the payment
token's issuer deauthorized (frozen) an account, so a payout was escrowed
instead of transferred. It separates **read-only diagnosis** (safe to run
at any time, no signatures, no fees) from **state-changing recovery**
(one issuer action outside ILN, one recipient-signed claim). Every step
names the exact entry point or test that backs it, so each claim can be
re-verified against source.

**What this is not:** it does not change issuer authorization, payout
eligibility, or token transfer behavior. ILN has **no entry point that
can override an issuer's authorization decision, force-release an
escrowed payout, or delete an escrow record** — see
[Implemented behavior](#implemented-behavior-source-verified) below.

Related reading: [token-safety.md](token-safety.md) (mechanism and
operator runbook), [custody-and-payout-matrix.md](custody-and-payout-matrix.md)
(C7), [failed-transfer-rollback.md](failed-transfer-rollback.md)
(VF-7: escrow survives a failed claim),
[error decision table](invoice-error-decision-table.md) (codes 71/72/73).

---

## 0. Ground rules (read first)

1. **Diagnose before you transact.** Everything in
   [Phase 1](#phase-1--read-only-diagnosis) is a view call: no signer, no
   fee, no state change. Do not submit a claim to "find out" whether an
   account is frozen — that is a transaction, and while the account is
   still deauthorized it fails with `AccountFrozen` (code 71) and changes
   nothing.
2. **Do not retry a claim until the token/recipient condition is
   corrected.** A retry while the recipient is still deauthorized, or while
   an issuer clawback shortfall is uncovered, fails without moving funds
   and costs a fee. The escrow entry is untouched on every error path
   (`claim_pending_payout` doc comment, `lib.rs:1319`), so nothing is lost
   by waiting — and nothing is gained by retrying early.
3. **Never print signer secrets.** This playbook requires no admin or
   multisig signer material. Contract IDs and token addresses are public
   deployment data; key material is not. See
   [deployment-secrets.md](deployment-secrets.md) for what must stay out of
   tickets, screenshots and log excerpts.
4. **All amounts are contract-native units** — `i128` base units exactly
   as the token contract counts them (stroops for a classic asset wrapped
   as a SAC, the token's own precision otherwise). Nothing in this playbook
   rescales an amount
   ([token-decimal-normalization.md](token-decimal-normalization.md),
   INV-DN3/DN5).

---

## 1. What deauthorization does and does not block

### Implemented behavior (source-verified)

Reference: `contracts/invoice_liquidity/src/token_safety.rs`.

| Party that is deauthorized | Behavior | Source |
| --- | --- | --- |
| A **third-party recipient** of a payout (funder share, fee recipient, refund) | The transfer is **not** attempted; the amount is escrowed as `PendingPayout(recipient, token)` and a `payout_escrowed` event is emitted. Settlement for everyone else completes normally. | `pay_or_escrow` (`token_safety.rs:395`); tests `tests_token_safety.rs:569` `frozen_funder_share_is_escrowed_without_blocking_settlement`, `:652` `frozen_fee_recipient_does_not_block_settlement`, `:665` `cancel_with_frozen_partial_funder_escrows_refund` |
| An **initiating** party (funding LP, paying payer, or a funder's balance check) | The call fails **typed, before any transfer**, with `AccountFrozen` (71); invoice state is untouched. | `require_authorized` (`token_safety.rs:220`); tests `:520` `frozen_lp_cannot_fund_and_state_is_untouched`, `:553` `frozen_payer_cannot_mark_paid_and_state_is_untouched` |
| The **freelancer** at funding time | Completing funding is rejected before the LP pays anything (partial funding still allowed). | `transfer_out_strict` call site `lib.rs:3440`; test `:533` `completing_fund_to_frozen_freelancer_is_rejected_before_lp_pays` |
| **The contract itself** | Every flow in that token fails atomically; no state is corrupted. | test `:804` `deauthorized_contract_balance_blocks_inbound_funding_atomically` |
| **The admin** during `add_token` | Token admission fails (`AccountFrozen` / `TokenAuthorizationUnavailable`). | `validate_sac_authorization` (`token_safety.rs:237`); tests `:461`, `:478` |

**Which escrowed records remain recoverable.** Any nonzero
`get_pending_payout(recipient, token)` is recoverable by its recipient
after re-authorization, regardless of why it was escrowed. The reason
buckets exposed by `get_pending_refund_breakdown` are exactly the five
`PayoutReason` variants (`token_safety.rs:39`–`54`):

| Reason | Produced by |
| --- | --- |
| `CancellationRefund` | `cancel_invoice` — refunded funder share |
| `SettlementFeePayout` | `mark_paid` — protocol fee to the fee recipient |
| `SettlementPayout` | `mark_paid` — funder's proportional share |
| `DefaultRefund` | `claim_default` — funder refund on a confirmed default |
| `DisputeRefund` | `resolve_dispute` (upheld) — funder/payer refund |

The breakdown sums to `get_pending_payout` exactly
(`token_safety.rs:377`; test `tests_pending_refund_breakdown.rs`), so an
empty `Vec` means nothing is pending for that pair.

Escrowed amounts are **reserved**: they sit in the contract's balance but
may not be spent by any other payout (`ensure_spendable`,
`token_safety.rs:300`–`311`; test `tests_token_safety.rs:770`
`escrowed_funds_are_not_spendable_by_other_payouts`). A recipient
therefore does not need to race anyone — the funds are theirs, held.

### Not implemented (do not promise these)

- No entry point force-pays, redirects, cancels or zeroes an escrow. The
  only writer of `PendingPayout` besides `pay_or_escrow` is
  `claim_pending` (`token_safety.rs:448`–`484`), reached only through
  `claim_pending_payout`.
- No admin or multisig path can override the token issuer's
  `authorized()` result. Re-authorization is **issuer-side only**.
- No partial claim exists: a successful claim releases the whole
  aggregate for `(recipient, token)` at once and clears every reason
  bucket together (`token_safety.rs:448`).

---

## 2. Phase 1 — read-only diagnosis

No step below signs anything, pays a fee, or mutates state. Run them in
order; stop as soon as you have the answer.

| # | Question | Read (public view / external read) | What the answer tells you | Source |
| --- | --- | --- | --- | --- |
| 1 | Which contract am I looking at? | The published contract ID for the network you are on (README published IDs / deployment records from [mainnet-deployment-runbook.md](mainnet-deployment-runbook.md)). | Confirms you are reading the deployed `invoice_liquidity` instance, not a stale address. | `scripts/publish-mainnet-contracts.sh` |
| 2 | Which token? | `get_config()` → `xlm_sac_address` / `usdc_sac_address` / `eurc_sac_address` for the bootstrap tokens; `get_token_decimals(token)` and `audit_token_decimals(token)` to confirm the token is approved and its precision is registered. | `get_token_decimals` returning `None` means the token is not (or no longer) approved — a different problem from a freeze; `audit_token_decimals` reports `registered` vs the token's own `decimals()` right now. | `config.rs:6`, `lib.rs:1196`, `lib.rs:1216`, `token_safety.rs:183` |
| 3 | How much is pending, and why? | `get_pending_payout(recipient, token)` then `get_pending_refund_breakdown(recipient, token)`. | `> 0` means an escrow exists and is recoverable; the breakdown says which settlement produced it. An empty breakdown with a nonzero total would contradict the invariant (report it). | `lib.rs:1279`, `lib.rs:1290`, `token_safety.rs:377` |
| 4 | Is the recipient actually deauthorized? | Query the **token contract's** SAC `authorized(recipient)` (read-only, on the token, not on ILN). ILN deliberately exposes no authorization view — `token_safety::is_authorized` is an internal helper, not an entry point. | `false` → the freeze is the blocker (Phase 2). `true` → the blocker is something else; go to the failure-state table. | `token_safety.rs:204`–`214` |
| 5 | When was it escrowed? | `payout_escrowed` event log for `(recipient, token)` (`PayoutEscrowed { invoice_id, recipient, token, amount, total_pending }`). | Correlates the escrow with an invoice and a settlement time; also the reconciliation source if a rollback ever removed the view. | `docs/event-topic-audit.md:70`, `token_safety.rs:431` |
| 6 | Is the contract's own balance healthy? | `token.balance(contract_address)` on the token (read-only), compared against escrow you can see. | A shortfall indicates an issuer **clawback**, which is a *different* blocker than a freeze (code 73, see failure states). | `token_safety.rs:300`–`311`; reconciliation note in [token-safety.md](token-safety.md) |

**Diagnosis output to record** (no secrets): network, contract ID, token
address, recipient address, `get_pending_payout` value in base units,
`get_pending_refund_breakdown` rows, SAC `authorized(recipient)` result,
and the `payout_escrowed` event ledger/tx. That set is sufficient for a
recipient-facing answer and for any follow-up ticket.

---

## 3. Phase 2 — restore token authorization (issuer, outside ILN)

This is the only step that fixes the root cause, and it is **not an ILN
transaction**.

| Field | Detail |
| --- | --- |
| **Required authority** | The token's **issuer** (or its authorization service). ILN has no say: `authorized()` is read, never written, by this protocol. |
| **Precondition** | Phase 1 step 4 returned `false` for the recipient (and step 6 shows no clawback shortfall). If the issuer's flags do not permit revocation/unfreeze, no sequence of ILN calls changes the outcome. |
| **Expected state change** | On the **token contract**: `authorized(recipient)` becomes `true`. Nothing in ILN changes — escrow records are already written and stay as they are. |
| **Verification** | Re-run Phase 1 step 4 (read-only): `authorized(recipient) == true`. Optionally re-read `get_pending_payout(recipient, token)` — it must be unchanged by this step, proving the issuer action did not touch ILN state. |

Notes for the operator:

- Coordinate with the issuer **before** telling the recipient to retry.
  Re-authorization of the contract's own balance (if it was frozen too) is
  a separate issuer action and gates *all* flows in that token, not just
  this claim.
- If the issuer instead **clawed back** from the contract, the escrow
  value is unchanged but the contract's balance may no longer cover it.
  Recovery there is to restore the shortfall to the contract and only then
  retry — see failure state `InsufficientContractBalance` below
  (test `tests_token_safety.rs:748`
  `clawback_of_escrowed_payout_blocks_claim_until_restored`).

---

## 4. Phase 3 — safely retry the claim (recipient)

| Field | Detail |
| --- | --- |
| **Required authority** | The **recipient** themselves: `claim_pending_payout(recipient, token)` calls `recipient.require_auth()`. No operator, admin or multisig can sign it for them (`lib.rs:1319`; test `tests_token_safety.rs:615` `claim_pending_payout_requires_recipient_auth`). |
| **Preconditions** | (a) Phase 2 verified — SAC `authorized(recipient) == true`; (b) contract is not paused; (c) the contract's balance minus *other* escrow covers the amount. All three are checked inside the call; a violated one returns the typed error below with **no state change**. |
| **Expected state change** | On success: `PendingPayout(recipient, token)` removed, all five reason buckets cleared, `PendingPayoutTotal(token)` decreased by the amount, `amount` transferred from the contract to the recipient, and a `pending_payout_claimed` (`PendingPayoutClaimed { recipient, token, amount }`) event emitted (`token_safety.rs:448`–`484`). |
| **Verification** | 1) return value equals the pre-call `get_pending_payout(recipient, token)`; 2) `get_pending_payout(recipient, token)` now reads `0` and the breakdown is empty; 3) recipient's token balance increased by exactly that amount; 4) `pending_payout_claimed` event present. A second claim then correctly fails with `NothingToClaim` (test `tests_token_safety.rs:569`). |

Escalate instead of retrying if any precondition check fails — see the
failure states below.

---

## 5. Failure states where the claim stays blocked

Every row is a typed error from `claim_pending_payout`
(`contracts/invoice_liquidity/src/errors.rs`), and in every case **the
escrow entry is left intact** — the protocol has lost nothing, and a
later retry after the condition is fixed is expected to succeed.

| Code | Error | Meaning | What must change first | Escrow intact? | Source |
| --- | --- | --- | --- | --- | --- |
| 71 | `AccountFrozen` | Recipient (or the token's own contract balance) is still deauthorized. | Issuer re-authorizes — Phase 2. **Do not retry before then.** | Yes — `get_pending_payout` unchanged | `tests_token_safety.rs:569` (claim fails, entry survives) |
| 73 | `InsufficientContractBalance` | An issuer clawback left the contract's unreserved balance below the amount. | Shortfall restored to the contract (transfer/mint by whoever holds it), then retry. | Yes | `tests_token_safety.rs:748`, `:770` |
| 26 | `ContractPaused` | Protocol is paused (incident response). | Operator unpauses (`unpause`, admin only), then retry. | Yes | `tests_token_safety.rs:638` `claim_pending_payout_blocked_while_paused` |
| 37 | `Reentrancy` | Another ILN call was in flight on the same invocation. | Nothing to fix — wait for the in-flight call to finish, then retry once. | Yes | `access.rs` `lock_reentrancy`; `tests_reentrancy_guard.rs` |
| 10 | `NothingToClaim` | Nothing escrowed for this pair — already claimed, or never escrowed. | Nothing; this is terminal for the pair. Re-read `get_pending_payout` rather than retrying. | n/a | `tests_token_safety.rs:569` (post-claim assertion) |
| 72 | `TokenAuthorizationUnavailable` | The token does not expose the SAC `authorized()` interface at all, so freezes cannot be detected. | Not fixable by retry: the token itself is unsuitable for this flow. Operator decision (e.g. `remove_token`), coordinated with the issuer. | Yes | `token_safety.rs:220`–`232` |
| — | SAC trap / host error | The token rejected the transfer for a reason outside ILN's enum (non-SAC address, issuer clawback mid-call). | Re-run Phase 1 steps 2, 4 and 6 to identify which. | Yes — `claim_pending` clears the escrow *before* transferring, and a trapped transfer rolls that pre-transfer write back with it | [failed-transfer-rollback.md](failed-transfer-rollback.md) VF-7; test `tests_failed_payout_rollback.rs:452` |

If code 71 clears but 73 appears, the freeze was fixed *and* a clawback
shortfall exists — handle 73, do not re-diagnose from scratch.

---

## 6. Recommended practice (not enforced by the contract)

Labelled as recommendations: none of the following is implemented
behavior, and none of it can be assumed from a contract call.

- Acknowledge the recipient with the Phase 1 output (amount in base
  units + reason bucket + event reference) so they can see the funds are
  reserved rather than lost. That is the whole purpose of this playbook:
  a frozen recipient's money is held, not gone.
- Track `payout_escrowed` events without a matching
  `pending_payout_claimed` as an open-escrow inventory; that is the
  operator-side queue of claims waiting on issuer action.
- Re-run Phase 1 step 4 before prompting the recipient to retry; a
  recipient-facing "try again" that is issued one step too early wastes
  their fee and reads as a protocol failure.
- If the same token repeatedly produces escrows, review the issuer flags
  (`auth_revocable`, `auth_clawback_enabled`) as an admission question —
  they are an operator check, not readable on-chain (see
  [token-safety.md](token-safety.md), "Known limitations") — and consider
  `set_token_volume_cap` for rollout exposure.
- Before any WASM rollback, drain open escrows: an older WASM has no
  `claim_pending_payout`, so escrowed funds would be stranded until
  re-upgrade ([token-safety.md](token-safety.md), "Rollback").

---

## 7. Traceability

Every command, path and contract claim above maps to:

- **Entry points:** `get_config` (`lib.rs:4947`), `get_token_decimals`
  (`lib.rs:1196`), `audit_token_decimals` (`lib.rs:1216`),
  `get_pending_payout` (`lib.rs:1279`), `get_pending_refund_breakdown`
  (`lib.rs:1290`), `claim_pending_payout` (`lib.rs:1319`, Access:
  `recipient` (require_auth)), `add_token` (`lib.rs:1075`, Admin only).
- **Mechanism:** `token_safety.rs` — `require_authorized:220`,
  `validate_sac_authorization:237`, `pending_payout_total:257`,
  `pending_payout:264`, `ensure_spendable:300`, `transfer_out_strict:316`,
  `pending_payout_breakdown:377`, `pay_or_escrow:395`, `claim_pending:448`.
- **Tests:** `contracts/invoice_liquidity/src/tests_token_safety.rs`
  (`:520`, `:533`, `:553`, `:569`, `:615`, `:638`, `:652`, `:665`, `:685`,
  `:702`, `:748`, `:770`, `:804`),
  `tests_failed_payout_rollback.rs:452`
  (`claim_pending_payout_failure_keeps_escrow_intact`),
  `tests_pending_refund_breakdown.rs`, `tests_reentrancy_guard.rs`.
- **Documentation checker:** `python3
  scripts/check-contract-public-docs.py` (this document adds no contract
  code; the checker gates `#[contractimpl]` entry-point docs).

Scope reminder: this playbook documents diagnosis and recovery only. It
does not change issuer authorization, payout eligibility, or token
transfer behavior, and it introduces no new storage, entry point, or
error code.
