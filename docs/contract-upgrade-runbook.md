# Contract Upgrade Runbook (all five contracts)

Operational steps for upgrading `invoice_liquidity`, `insurance_pool`,
`iln_distribution`, `reputation_bonus` and `iln_governance`. The design and
trust model are in [ADR-015](adr/ADR-015-governed-upgrade-paths.md). ILN
specifics that predate ADR-015 (multisig flow, v1→v2 migration script) are in
[upgrade-guide.md](upgrade-guide.md).

Shell variables used below: `NET` (network alias), `SRC` (signing
identity), and contract IDs `ILN`, `POOL`, `DIST`, `REP`, `GOV` (see
`.contracts-<network>.env`, written by the deploy scripts).

## 1. Prepare the WASM

```sh
git checkout <release-tag>
stellar contract build --package <crate>          # e.g. insurance_pool
WASM=target/wasm32v1-none/release/<crate>.wasm
sha256sum "$WASM"                                  # record in the proposal
HASH=$(stellar contract upload --network "$NET" --source "$SRC" --wasm "$WASM")
echo "$HASH"                                       # must equal sha256 above
```

Checks before proposing:

- [ ] The new code still exports `upgrade`, `migrate`, `get_storage_version`
      and `get_upgrade_authority`, so it can be upgraded again. A WASM
      without them is a one-way door.
- [ ] If the storage layout changed, `CURRENT_STORAGE_VERSION` is bumped and
      `migrate` has a step for every older version.
- [ ] `cargo test --workspace upgrade` passes, including
      `governance_upgrade_e2e_test`.
- [ ] Rehearsed on localnet (`make localnet-smoke`) and testnet.
- [ ] For `iln_governance`: the new code correctly handles proposals that are
      `Passed` but not yet executed. They will run under the new code.

## 2. Snapshot state (before)

| Contract | Read and save |
|---|---|
| `invoice_liquidity` | `get_invoice_count`, `get_protocol_status`, `get_config`, a sample of `get_invoice <id>`, `get_storage_version` |
| `insurance_pool` | `get_pool_balance`, `get_backstop_balance`, `get_coverage`, token `balance --id <usdc> -- --id $POOL`, `get_premiums_paid` for sample LPs, `get_upgrade_authority` |
| `iln_distribution` | `get_lp_reward_rate` / `get_freelancer_reward_rate` / `get_payer_reward_rate`, `get_reward_balance` for sample participants, `get_rate_checkpoint_count`, `get_upgrade_authority` |
| `reputation_bonus` | `get_config`, `get_reputation` for sample addresses, `get_upgrade_authority` |
| `iln_governance` | `get_min_quorum_bps`, `get_execution_delay`, `get_gov_token_total_supply`, `get_veto_signers`, `list_proposals` (all statuses), escrowed deposits |

Example:

```sh
stellar contract invoke --network "$NET" --source "$SRC" --id "$POOL" -- get_pool_balance
```

## 3. Upgrade through governance (normal path)

Each contract's upgrade authority must be `$GOV`. Check with
`get_upgrade_authority`. For ILN this is its admin, handed to governance
under ADR-012.

```sh
TARGET=$POOL   # or $ILN, $DIST, $REP, $GOV (self-upgrade)
stellar contract invoke --network "$NET" --source "$SRC" --id "$GOV" -- \
  create_proposal --proposer "$(stellar keys address "$SRC")" \
  --action "{\"UpgradeContract\":[\"$TARGET\",\"$HASH\"]}" \
  --description_hash <sha256-of-the-upgrade-writeup> --proposed_value 0
```

1. **Vote** (`cast_vote`) during the voting period (`VOTING_PERIOD_SECS`, 3 days).
2. **Pass:** call `execute_proposal <id>` once after voting ends. The
   proposal becomes `Passed` and `timelock_scheduled` reports
   `eta_ledger`. For upgrades the delay is at least
   `MIN_UPGRADE_EXECUTION_DELAY_LEDGERS` (17,280 ledgers, about 24h).
3. **Review window:** the veto multisig can `veto_proposal` until
   execution. Verify that `$HASH` matches the reproducible build of the
   tagged source.
4. **Execute:** after `eta_ledger`, anyone calls `execute_proposal <id>`.
   * Other contracts: governance calls `upgrade` then `migrate` in the same
     transaction. Expect `upgraded` (and `migrated` if the schema version
     changed) from the target, then `timelock_executed` and
     `proposal_executed` from governance.
   * Governance itself: expect `upgraded` from `$GOV`. Then call
     `stellar contract invoke --id "$GOV" -- migrate`. It is
     permissionless and idempotent.
5. If execution returns `ExecutionFailed` (hash not uploaded, target does not
   name governance as authority, `migrate` failed), the proposal stays
   `Passed`. Fix the cause and call `execute_proposal` again.

## 4. Verify (after)

- `get_storage_version` equals the new `CURRENT_STORAGE_VERSION`.
- `get_upgrade_authority` is unchanged (`$GOV`).
- Every snapshot value from §2 is identical, except for intended changes.
- Token balances held by the contract are unchanged. An upgrade never moves
  funds.
- Smoke-test one user flow per contract (`scripts/localnet-smoke.sh`
  scenarios on testnet).
- Indexer: the `upgraded` event was ingested, and event schemas are
  unchanged (or the schema migration note was followed; see `docs/events.md`).

## 5. Rollback

Rollback is another upgrade back to the previous hash. The previous WASM is
still on chain, keyed by its hash, so re-uploading is not needed. Use the
same proposal flow with `UpgradeContract(target, <previous-hash>)`.

If the bad version changed the storage schema, the previous code may not
read the migrated layout. In that case ship a forward fix instead of rolling
back. Schema changes should be additive so that rollback stays possible.

## 6. Fallback: redeploy and migrate state

Use this only when the normal path cannot work:

* governance itself is broken (for example a bad self-upgrade made
  `execute_proposal` unusable), or
* the instance predates #1444 (legacy testnet deployments) and has no
  `upgrade` entry point.

Order matters, because addresses flow from one contract to the next (see
`docs/initialization-hardening.md`). A new deployment uses
`scripts/lib/deploy-protocol.sh`. Then, per contract:

| Contract | State export | New deployment | Re-pointing | Verification |
|---|---|---|---|---|
| `iln_governance` | open proposals and votes cannot be carried over. Settle or let them expire. Export config (quorum, delay, veto signers, deposit settings). | precompute the new address; constructor with the same ILN/dist/rep/token | ILN `set_admin(new GOV)` (by the current ILN admin or multisig); `insurance_pool` / `iln_distribution` `set_upgrade_authority(new GOV)` signed by the old authority. If the old governance cannot sign, those contracts stay on old code until a redeploy. `reputation_bonus`'s admin is not changeable, so it needs a redeploy. | `get_upgrade_authority` on every contract = new GOV |
| `reputation_bonus` | `get_config`; reputation history per address (indexer) | constructor `admin = GOV` | governance constructor arg, so governance must be redeployed or use a new governance instance; ILN reads reputation from its own state (ADR-011), so nothing to re-point there | `get_config` matches |
| `iln_distribution` | per participant: `get_reward_balance`, `get_accrual_breakdown` (indexer has the full list) | constructor `(ILN, gov_token, GOV)` | gov-token SAC `set_admin(new DIST)` (moves mint authority); ILN `set_distribution_contract(new DIST)`; governance needs a new instance, because its distribution address is fixed | unclaimed balances re-seeded or paid out before cut-over; old DIST can no longer mint |
| `insurance_pool` | `get_pool_balance`, `get_backstop_balance`, per-LP premiums and enrollment, open claims and evidence | constructor `(ILN, coverage, token, GOV)` | pause new premiums; settle open claims on the old pool; move funds with an approved transfer; ILN `set_insurance_pool(new POOL)` | new pool balances = old; LPs re-enroll or are migrated |
| `invoice_liquidity` | all invoices, funders, reputation and NFTs (indexer plus `migrate-v1-v2.ts`) | constructor `(admin, usdc, eurc, xlm)` | every contract that stores the ILN address is fixed at construction (insurance admin, distribution, governance), so all must be redeployed | full invoice reconciliation (`docs/indexer-reconciliation.md`) |

Because cross-contract addresses are constructor-fixed, redeploying anything
except `insurance_pool` cascades. That is why ADR-015 makes the governed
upgrade the primary path.

## 7. Legacy testnet instances

Testnet instances deployed before #1444 have no `upgrade` entry point
(except ILN) and no `StorageVersion` key. They cannot be upgraded in place.
Redeploy them with the current deploy scripts. See
`docs/initialization-hardening.md`, section "Existing testnet deployments".
