# Verification follow-ups (drafts)

Issue #1429. Draft follow-up issues for the *Broken* and *Missing* rows in
[`verification-matrix.md`](verification-matrix.md) and for the pre-audit checklist
items that re-verification downgraded. Rows are grouped by root cause, so one
follow-up covers many matrix rows.

These are **drafts and have not been filed yet**. Once one is filed, replace its
`F<n>` id in `scripts/verify-closed-issues.followups.tsv` with the issue link and
regenerate the matrix. The matrix's *Follow-up* column then links the real issue.

Scope note: #1429 files gaps rather than fixing them. Fixing any of these is out
of scope for the PR that adds the matrix.

---

## F1

**testing(contract): wire in the 48 test files that are never compiled**

*Problem.* 48 files under `contracts/` contain `#[test]` functions but are not
declared with `mod`, `#[path]` or a Cargo `[[test]]` target, so they never compile
or run. 40 are in `contracts/invoice_liquidity/src/` (e.g.
`tests_lifecycle_invariants.rs`, the primary evidence of
`docs/invoice-lifecycle-invariants.md`), plus files in `iln_distribution`,
`insurance_pool` and `contracts/tests/`. The full list is in the matrix under
"Test files that are not compiled". Issues closed with these tests as evidence
are not backed by any run.

*Expected outcome.* Each file is declared (or deleted, if superseded), compiles
against the current API, and passes, or its failures are filed separately.
Add a CI check that fails when a `tests_*.rs` file is not declared.

*Matrix rows:* every row whose follow-up includes F1.

*Precedent.* #1430/#1431 wired `tests_state_transitions.rs` and
`tests_cancel_expire_accounting.rs`. That took three small API-drift fixes, and
the run exposed two documented behaviors that were not true (side-effect expiry,
`expire_invoice` error order).

## F2

**testing(contract): fix tests that fail on `dev`**

*Problem.* With every target run separately, these fail (see "Failing tests" in
the matrix): admin rotation (`test_set_admin_*`,
`rotated_out_admin_loses_every_privilege`, `g1_old_admin_key_cannot_bypass_governance`,
likely drift after the two-step admin handoff in #1435), reputation decay and
isolation, NFT lead-LP transfer, reentrancy-guard coverage, event snapshots,
TWAP accumulator, the resource-limit boundary, `storage_layout_audit` /
`storage_ttl_audit`, 12 `insurance_pool` tests (reputation discount #1442,
pair-collusion, stress, tiered coverage) and 5 `iln_fuzz` TWAP properties.
`recover_purges_state_for_cancelled_and_expired_invoices` fails because
`cancel_invoice`/`expire_invoice` do not clear fund-queue state inline although
#1440 and `docs/events.md` say they do.

*Expected outcome.* For each failure: fix the code or the test, and say which was
wrong. `cargo test --workspace` passes.

*Matrix rows:* every row whose follow-up includes F2.

## F3

**docs(audit): link evidence for closed issues that have no traceable artifact**

*Problem.* For these issues no code, test or doc in the repository mentions the
issue number, so the matrix cannot tell whether the work landed:
#1163, #1188, #1189, #1200–#1203, #1208–#1212, #1214–#1223, #1258–#1261, #1266,
#1267, #1320–#1325, #1327, #1329, #1332, #1337–#1347, #1383, #1384,
#1421–#1425, #1436. Some are known gaps: #1345 (delegation path never compiled),
#1347 (claim-eligibility view landed in the wrong crate). Others probably landed
untagged, such as the compile fixes #1421–#1425, which the green build on `dev`
supports.

*Expected outcome.* For each issue, a maintainer either adds the issue tag to the
test that proves it (then it is checked automatically) or reopens the issue.

## F4

**testing(contract): add tests for issues that have code but no test**

*Problem.* #1181 (NFT consistency), #1433 (appeal window anchored to the default
timestamp), #1434 (upheld appeal restores only the penalty) and #1435 (two-step
admin transfer) are referenced in contract code, but no test references them.

*Expected outcome.* A tagged regression test per issue.

## F5

**bug(contract): multisig proposal expiry write is rolled back**

*Problem.* `multisig.rs` (sign and execute paths) sets `proposal.state = Expired`,
saves, and then returns `Err(ProposalExpired)`. A failed Soroban invocation
commits no writes, so the proposal is never marked `Expired` on-chain. This is
the same pattern #1430 removed from the invoice entry points.
`docs/pre-audit-checklist.md` item 6.10 claimed the opposite.

*Expected outcome.* Same choice as #1430: drop the dead write (expiry stays
enforced by refusal), or add an explicit permissionless expiry call.

## F6

**security(build): restore the gates the pre-audit checklist marked as passing**

*Problem.* Re-verification found:

* `invoice_liquidity.wasm` is 263,538 bytes, over the 131,072-byte limit in
  `scripts/check_wasm_size.sh` (it was already 261,304 bytes on `dev` @ `c0b0f69`).
* `scripts/check-no-unwrap-in-contract-source.sh` fails in all five crates.
* No CI job builds WASM, runs clippy with `-D warnings`, or produces coverage on
  contract changes (`release-gate.yml` only triggers on Makefile/script changes).
* Plain `cargo build --target wasm32v1-none --release` fails with soroban-sdk 29.

*Expected outcome.* Each gate runs in CI on contract changes and passes, or its
checklist item stays open with a tracked justification.
