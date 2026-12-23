# Insurance Claim Evidence — Privacy & Retention Note (Issue #1328)

**Audience:** insurance-claim submitters (pool admin / operators acting
for a claim) and claim reviewers (governance, risk, or LP-side reviewers)
in `contracts/insurance_pool`.

**What this is:** a note on what an on-chain evidence commitment actually
reveals, what must stay off-chain, who is responsible for which half, and
what "retention" can and cannot mean for a record the contract stores.
Every contract-specific statement below names the entry point, struct or
test it comes from.

**Out of scope:** claim eligibility and the review gate's rules (unchanged
here), and any new evidence-storage or privacy mechanism — none is
proposed, and none exists.

Related: [insurance-pool-enrollment-claims.md](insurance-pool-enrollment-claims.md)
(authorization and gate behavior, RR-5),
[insurance-pool-design.md](insurance-pool-design.md) (`submit_claim_evidence`),
[error-codes.md](error-codes.md) (codes 12/13),
[access-control-matrix.generated.md](access-control-matrix.generated.md).

---

## 1. What is committed on-chain vs what stays off-chain

### On-chain (committed — public and durable)

Reference: `contracts/insurance_pool/src/lib.rs`.

| Item | Shape | Where | Source |
| --- | --- | --- | --- |
| Evidence commitment | `ClaimEvidence { evidence_hash: BytesN<32>, submitted_at: u64 }` — a fixed 32-byte digest plus a ledger timestamp | persistent storage under `DataKey::ClaimEvidence(invoice_id)` | struct `lib.rs:277`, key `lib.rs:195`, write `lib.rs:1743` |
| Evidence event | `ClaimEvidenceSubmitted` — topics `["evidence", invoice_id]`, data = the `ClaimEvidence` record | event log | `lib.rs:413`–`420` |
| Claim idempotency / status | `Claimed(invoice_id)` flag behind `is_claimed(invoice_id)` | persistent storage | `lib.rs:1073` |
| Review-window configuration | `ReviewWindowSeconds` (seconds; `0` = gate disabled) | instance storage | `lib.rs:1773`, `lib.rs:1785` |

The only content the contract ever receives is the **32-byte digest**.
`submit_claim_evidence(invoice_id, evidence_hash)` takes bytes, not a
document: there is no field, parameter or code path anywhere in the crate
that accepts document content (`lib.rs:1731`–`1750`).

### Off-chain (never committed)

- The evidence **document itself** (invoice, payment-attempt record, or
  whatever the claim is argued with). The contract has no storage for it
  and no upload path; it must remain off-chain, under whoever the
  operator designates.
- Where the document is held, who may read it, and how long it is kept.
  Those are organizational decisions the contract neither records nor
  enforces (see §4).

**A digest is a commitment, not encryption and not private storage.**
Anyone holding both the document and the on-chain record can recompute the
digest and confirm the match — that is the point of a commitment — but
anyone holding only the record cannot invert `BytesN<32>` to recover the
document. Conversely, a *low-entropy* or widely known document can be
confirmed by anyone who already suspects it, because the digest of a
guessed document is computable by anyone. Treat the on-chain record as
**public and permanent**; do not treat it as a disclosure of the document,
and do not treat it as hiding the fact that a claim exists for that
invoice id.

---

## 2. Roles and responsibilities

### Submitter (Admin — `submit_claim_evidence`)

`submit_claim_evidence` is **Admin only** (`require_admin`, `lib.rs:1731`;
[access-control-matrix.generated.md](access-control-matrix.generated.md)
lists it as Admin). In the integrated deployment the pool admin is the
liquidity contract, so in practice an operator submits on the claim's
behalf.

| Responsibility | Detail | Source |
| --- | --- | --- |
| Compute the digest over the actual document | The contract compares nothing; it only stores what it is given. A digest over the wrong bytes is a valid-looking commitment to nothing. | `lib.rs:1731` (32-byte parameter) |
| Submit for the correct invoice id | Evidence is keyed per invoice; a commitment for invoice A never satisfies invoice B. | test `tests_coverage_gate.rs:337` `review_window_evidence_is_scoped_per_invoice` |
| Expect replacement, not append | A second call for the same invoice **overwrites** the record, including `submitted_at` — and the gate computes its payout ETA from the stored `submitted_at`, so a replacement re-times the review window. | unconditional `set` `lib.rs:1743`; gate arithmetic `lib.rs:1809`; window re-timing tests `tests_coverage_gate.rs:288`, `:322` |
| Keep the document itself, and say where (internally) | The chain will not retain it for you. Nothing on-chain records a location, and none should be added to this note's scope. | §1 |
| Never place document content in contract-visible data | There is no field for it; putting plaintext in a memo/event/argument elsewhere would be a disclosure decision, not a contract requirement. | §1 |

### Reviewer (read-only — `get_claim_evidence`)

`get_claim_evidence(invoice_id) -> Option<ClaimEvidence>` is **Anyone**
(`lib.rs:1754`). A reviewer's job is comparison, not retrieval:

1. Read `get_claim_evidence(invoice_id)` → `{ evidence_hash, submitted_at }`
   (`None` means no commitment exists for that invoice).
2. Obtain the document **out-of-band from the submitter** — the contract
   cannot give it to you, and asking the chain for it will never work.
3. Recompute the same 32-byte digest over that document and compare
   byte-for-byte with `evidence_hash`. A mismatch means either the wrong
   document was supplied or the commitment was made over different bytes;
   either way the review fails until the submitter re-submits.
4. Check `submitted_at` against `get_review_window_seconds()`: the payout
   becomes eligible at `submitted_at + window` (seconds), evaluated from
   the ledger timestamp at claim time (`lib.rs:1809`–`1814`). With a `0`
   window the gate is disabled entirely (test
   `test.rs:1549`, default window 0 → claim without evidence succeeds).
5. Confirm the claim has not already been paid via `is_claimed(invoice_id)`
   (`lib.rs:1073`).

A reviewer **cannot** verify anything the digest does not cover, and must
not republish the document on the strength of having reviewed it — the
contract's record does not change whether the document is shared further.

### Gate enforcement (implemented, not a reviewer action)

When `ReviewWindowSeconds > 0`, `claim` (Admin-signed; in production the
liquidity contract) is rejected with `EvidenceRequired` (12) if no record
exists, or `ReviewWindowNotElapsed` (13) if `now < submitted_at + window`
(`enforce_claim_review_gate`, `lib.rs:1795`, called from `claim`
`lib.rs:2139`; codes `lib.rs:102`, `lib.rs:105`). Gate precedence is
`AlreadyClaimed` → solvency circuit → review window (test
`tests_coverage_gate.rs:235`
`claim_gate_precedence_is_claimed_then_solvency_then_review`).

---

## 3. Review-window timing, summarized

| State | Effect on a claim | Source |
| --- | --- | --- |
| `get_review_window_seconds() == 0` (default) | Gate is a no-op: evidence is advisory and a claim does not need it | `lib.rs:1785`, `lib.rs:1796`–`1798`; test `test.rs:1549` |
| Window `> 0`, no evidence for this invoice | `claim` → `EvidenceRequired` (12) | `lib.rs:1806`; test `test.rs:1505` |
| Window `> 0`, evidence present, `now < submitted_at + window` | `claim` → `ReviewWindowNotElapsed` (13) | `lib.rs:1814` |
| Window `> 0`, evidence present, window elapsed | Claim proceeds to solvency/balance checks | `lib.rs:1795` |
| Window changed after evidence was submitted | The same commitment matures earlier or later — raising the window delays payout, lowering it expedites it | tests `tests_coverage_gate.rs:288` `raising_review_window_after_evidence_submission_delays_payout`, `:322` `lowering_review_window_after_evidence_submission_expedites_payout` |
| Evidence submitted for invoice A only | Invoice B still fails with `EvidenceRequired` | test `tests_coverage_gate.rs:337` |

Recording and reading back a commitment round-trips exactly
(`test.rs:1488` `claim_evidence_is_recorded_and_queryable`).

---

## 4. Retention: what the contract keeps, what it cannot do

### Contract-persisted (identifiers and status)

- `evidence_hash` + `submitted_at` per invoice, `Claimed(invoice_id)`,
  `ReviewWindowSeconds`, and the emitted events. These are identifiers,
  timestamps and status — never document content.
- These entries live in Soroban storage and are subject to the network's
  normal TTL/archival economics (see
  [storage-layout.md](storage-layout.md) and
  [storage-ttl-audit.md](storage-ttl-audit.md)). Archival is a liveness
  and rent concern, **not** a redaction feature.

### What the contract cannot promise

- **No deletion or redaction path exists.** `ClaimEvidence` is written
  with `set` (`lib.rs:1743`) and read with `get` (`lib.rs:1757`,
  `lib.rs:1800`); there is no `remove` and no amend entry point anywhere
  in the crate. A request to "delete the evidence from the chain" cannot
  be fulfilled by any admin, multisig or upgrade-free call, and this note
  must not be read as promising one.
- **No confidentiality guarantee.** The record and its event are readable
  by anyone, forever, by design of the ledger.
- **No off-chain retention control.** Whether the underlying document is
  kept, for how long, and under what access rules is decided and enforced
  entirely off-chain by the operator/reviewer organization — the contract
  neither knows nor records it.

### Recommended practice (not enforced by the contract)

- Decide the document retention period **before** the first claim, and
  treat the on-chain digest as the permanent index into whatever you
  keep — expect the digest to outlive the document.
- Store the document so that the designated reviewer can retrieve it
  without publishing it; the contract gives reviewers no way to obtain it.
- When a document reaches the end of its retention period, deleting it
  off-chain is the only deletion that happens. The on-chain
  `evidence_hash`/`submitted_at` pair will remain, and will then be a
  commitment to something no longer available — record that state
  internally rather than expecting the chain to reflect it.
- Re-submission is the only "correction" mechanism: it replaces the
  commitment and restarts the window (§2), so use it deliberately.

---

## 5. Privacy checklist

- [ ] No document content, plaintext, or document-identifying free text
      was submitted anywhere contract-visible (only `BytesN<32>` is
      accepted: `lib.rs:1731`).
- [ ] Reviewers were told the digest is public, and that matching it
      requires the document they were given out-of-band.
- [ ] The claim's existence for `invoice_id` is assumed public (event
      topics `["evidence", invoice_id]`, `lib.rs:415`–`418`).
- [ ] Retention owner and period for the off-chain document are recorded
      off-chain, not in this repository.
- [ ] No expectation of on-chain deletion was communicated to a
      claimant, LP or reviewer (§4).

This document deliberately names no storage service, no claimant, no
invoice contents and no deployment details: those are exactly the inputs
a privacy note must not leak.

---

## 6. Traceability

- **Entry points:** `submit_claim_evidence` (Admin only,
  `lib.rs:1731`), `get_claim_evidence` (Anyone, `lib.rs:1754`),
  `set_review_window_seconds` (Admin, `lib.rs:1773`),
  `get_review_window_seconds` (Anyone, `lib.rs:1785`),
  `is_claimed` (`lib.rs:1073`), `claim` (Admin-signed interface method,
  `lib.rs:2123`, gate call at `lib.rs:2139`).
- **Types and keys:** `ClaimEvidence` (`lib.rs:277`),
  `DataKey::ClaimEvidence(u64)` (`lib.rs:195`),
  `ClaimEvidenceSubmitted` (`lib.rs:413`), `InsuranceError::EvidenceRequired
  = 12` / `ReviewWindowNotElapsed = 13` (`lib.rs:102`, `lib.rs:105`).
- **Tests:** `contracts/insurance_pool/src/test.rs:1488`, `:1505`, `:1549`;
  `contracts/insurance_pool/src/tests_coverage_gate.rs:235`, `:288`,
  `:322`, `:337`.
- **Access roles:** `docs/access-control-matrix.generated.md` (`Admin` for
  `submit_claim_evidence`, `Anyone` for `get_claim_evidence`).
- **Documentation checker:** `python3
  scripts/check-contract-public-docs.py` — run from the repository root;
  this note adds no contract code, and the checker gates `#[contractimpl]`
  entry-point docs, which the entry points above already satisfy.
