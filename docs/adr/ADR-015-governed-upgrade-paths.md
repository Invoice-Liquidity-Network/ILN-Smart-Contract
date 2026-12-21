# ADR-015: Governed Upgrade Paths for All Five Contracts

**Date:** 2026-12-21  
**Status:** Accepted

## Context

Before Issue #1444, only `invoice_liquidity` could replace its WASM, and it
did so with the `update_current_contract_wasm` method that soroban-sdk 29
deprecates. `iln_governance`, `iln_distribution`, `insurance_pool` and
`reputation_bonus` had no upgrade entry point at all. Governance could
upgrade only ILN, through `ProposalAction::Upgrade(BytesN<32>)`.

Those four contracts hold the protocol's most sensitive state:

* `insurance_pool` holds LP premiums and the capital backstop.
* `iln_distribution` holds mint authority over the governance token, plus
  every participant's accrued and claimed rewards.
* `iln_governance` holds protocol control, open proposals and escrowed
  proposal deposits.
* `reputation_bonus` holds reputation-bonus configuration and history.

Without an upgrade path, any audit finding in one of them would mean a new
deployment, a hand-written state migration, and re-pointing every
cross-contract address, all under time pressure. Moving pooled LP funds and
mint authority that way is itself a high-risk operation.

## Decision

All five contracts are **upgradeable**. Each upgrade is gated by a single
authority, and in production that authority is the governance contract
acting on a passed, timelocked, vetoable proposal.

| Contract | Upgradeable | Upgrade authority | How the authority is set | Migration hook |
|---|---|---|---|---|
| `invoice_liquidity` | yes (since #539) | ILN `admin`: the governance contract after the ADR-012 handoff, the admin multisig before it | constructor `admin`; `set_admin` / multisig rotation | `migrate()`, admin-gated (unchanged) |
| `insurance_pool` | yes | dedicated `UpgradeAuthority` (governance) | constructor arg `upgrade_authority`; rotatable via `set_upgrade_authority` by the current authority | `migrate()`, permissionless and idempotent |
| `iln_distribution` | yes | dedicated `UpgradeAuthority` (governance) | constructor arg `upgrade_authority`; rotatable via `set_upgrade_authority` by the current authority | `migrate()`, permissionless and idempotent |
| `reputation_bonus` | yes | its `admin` (governance) | constructor `admin`, the precomputed governance address | `migrate()`, permissionless and idempotent |
| `iln_governance` | yes | itself, only via an executed `UpgradeContract(self, hash)` proposal | n/a | `migrate()`, permissionless and idempotent |

### Uniform interface

Tooling can read all five contracts the same way:

* `get_storage_version() -> u32`: the storage schema version (the #539/#1371
  pattern). Each constructor writes `CURRENT_STORAGE_VERSION`. Instances
  that predate the key report `1`.
* `get_upgrade_authority() -> Address`: who may upgrade the contract.
* `upgrade(new_wasm_hash)`: on the four non-governance contracts. It
  calls `require_auth` on the authority, emits an `upgraded` event (topic:
  authority; data: `new_wasm_hash`, `storage_version`) and calls
  `env.deployer().update_current_contract(ContractExecutable::Wasm(hash))`,
  the non-deprecated SDK 29 API.
* `migrate() -> u32`: moves `StorageVersion` forward to the
  `CURRENT_STORAGE_VERSION` compiled into the running code and emits
  `migrated`. It never moves backwards and is a no-op when already current.

### Why the new contracts use a dedicated upgrade authority

`insurance_pool`'s `admin` is the ILN core contract, because ILN files claims
on a confirmed default. Governance cannot act as that admin, and ILN has no
reason to forward upgrades. `iln_distribution` has no admin at all: its
privileged caller is the ILN core, for accruals. A separate
`UpgradeAuthority` keeps "who operates the contract" apart from "who may
replace its code". `reputation_bonus`'s admin is already governance, so it
reuses that.

### Why `migrate` is permissionless on the four new contracts

`migrate` takes no arguments and can only apply the migration compiled into
the WASM that governance already approved. Calling it early, late or twice
changes nothing beyond what that code defines. Making it permissionless is
also required for the governance self-upgrade: inside the executing
proposal, governance cannot call its own new code. A contract cannot
re-enter itself, and the new WASM only applies after the invocation ends.
A future migration that needs parameters or careful timing must add its own
gate. ILN keeps its existing admin-gated `migrate`, and governance, as ILN's
admin, calls it.

### Governance actions

* New `ProposalAction::UpgradeContract(Address, BytesN<32>)`.
  * **Another contract:** governance calls `target.upgrade(hash)` and then
    `target.migrate()` in the same execution. The host applies the new WASM
    when `upgrade` returns, so `migrate` already runs the new code and the
    new code never serves a request on an un-migrated schema. If either call
    fails, the execution fails and the proposal stays `Passed` for a retry
    (#531 semantics).
  * **`target == governance`:** governance calls `update_current_contract`
    directly. The old code finishes the execution and records the proposal
    as `Executed`. The new code applies from the next invocation. Anyone may
    then call `migrate()`.
  * Targets are not allow-listed. A call succeeds only if the target names
    governance as its upgrade authority, because the target's own
    `require_auth` decides. Governance's invoker auth covers only the direct
    `upgrade`/`migrate` calls, so a hostile target cannot reuse it against
    tokens governance holds.
* `ProposalAction::Upgrade(BytesN<32>)` is kept for compatibility. It
  upgrades ILN only and does not call `migrate`. New proposals should use
  `UpgradeContract(iln, hash)`.

### Timelock, veto and replay (#986, #1000)

* **Timelock floor.** Upgrade proposals (`Upgrade` and `UpgradeContract`)
  wait at least `MIN_UPGRADE_EXECUTION_DELAY_LEDGERS` (17,280 ledgers, about
  24h) after passing, whatever the configurable execution delay is. A zero
  or short `ExecutionDelay` therefore cannot remove the veto window for code
  swaps. The `timelock_scheduled` event reports the effective delay.
* **Veto.** A `Passed` upgrade proposal can be vetoed by the veto multisig
  throughout the timelock.
* **Replay.** A proposal moves to `Executed` in the same invocation that
  performs the upgrade, and an `Executed` proposal returns `AlreadyResolved`.
  On a self-upgrade the old code writes `Executed` before the new code ever
  runs, so the new code inherits an already-executed record.
* **Pending proposals across a self-upgrade.** Proposals that are `Passed`
  but not yet executed when governance upgrades itself will execute under
  the new code. Reviewers of a governance upgrade must check the new code's
  handling of in-flight proposals. The runbook lists this as a pre-vote
  check.
* **Bypass.** No contract exposes an upgrade path that skips its authority.
  Governance exposes no `upgrade` entry point at all, which a test asserts.

### Bootstrapping

Deployment (`scripts/lib/deploy-protocol.sh`, see
`docs/initialization-hardening.md`) precomputes the governance address
(salted deploy) and passes it as `upgrade_authority` to `insurance_pool` and
`iln_distribution` and as `admin` to `reputation_bonus`. Governance is
therefore the upgrade authority from the first ledger, with no handoff
window. ILN's admin is handed to governance per ADR-012.

## Alternatives Considered

| Alternative | Why rejected |
|-------------|--------------|
| Keep the four contracts immutable and document a migration | Moving pooled LP funds and mint authority to a fresh contract under incident pressure is riskier than a reviewed, timelocked code swap. It also needs every cross-contract address re-pointed. Kept as the fallback for a governance failure (runbook §5). |
| Multisig as the direct upgrade authority | Faster in an emergency, but it bypasses token-holder approval for code that holds LP funds. The veto multisig already gives a fast *stop*. A multisig-controlled authority is still possible by rotating `UpgradeAuthority`, if ever needed. |
| Allow-list upgrade targets in governance | Adds configuration that can drift. The target's own authority check already rejects anything that does not name governance. |
| Gate `migrate` behind the upgrade authority everywhere | Blocks governance self-migration, which cannot call itself, and would need a second proposal for every upgrade. |
| Reuse `insurance_pool`'s `admin` as upgrade authority | That admin is the ILN core contract, which would then need a forwarding entry point. It also mixes operation with code replacement. |

## Consequences

**Positive:**
- An audit finding in any contract can be fixed in place, keeping LP funds,
  mint authority, proposals and every cross-contract address.
- One upgrade flow (`UpgradeContract`) for all five contracts, with a
  guaranteed veto window.
- `get_storage_version` / `get_upgrade_authority` read the same way on all
  five contracts.
- `update_current_contract_wasm` is gone from the codebase.

**Negative / Trade-offs:**
- Governance becomes able to replace the code of every contract. The trust
  model is "token holders plus the veto multisig", not immutability.
  Mitigated by the 24h floor and veto.
- A malicious or buggy governance self-upgrade could lock governance. The
  fallback is the redeploy-and-migrate procedure in the runbook.
- Upgrade proposals take at least a day longer than parameter changes.

## References

- Issue #1444; #539/#1371 (ILN storage versioning); #531 (failed execution
  stays `Passed`); #986/#1000 (timelock bypass and replay); ADR-005, ADR-012
- `docs/contract-upgrade-runbook.md`
- `contracts/tests/governance_upgrade_e2e_test.rs`
