# Initialization hardening: constructors (Issue #1447)

All five ILN contracts are initialized by a Soroban `__constructor`. The
constructor runs inside the same host operation that creates the contract
instance, so there is no moment at which a deployed contract exists without
its admin, token or cross-contract addresses. A front-runner has nothing to
race.

## Why

Before #1447 every contract was deployed first and initialized by a second
call (`initialize`, or `init` for `reputation_bonus`). Whoever made that call
first chose the admin, the ILN address or the token:

| Contract | Old entry point | Gate on the old entry point | Impact of a front-run |
|---|---|---|---|
| `invoice_liquidity` | `initialize(admin, usdc, eurc, xlm)` | none; its "already initialized" guard read `InvoiceCount`, which is never written, so it could be called again at any time to replace the admin | protocol admin takeover |
| `insurance_pool` | `initialize(admin, coverage, token)` | `admin.require_auth()`, which proves the *named* admin consented but lets an attacker name themselves | admin over LP premiums and backstop |
| `iln_distribution` | `initialize(iln_contract, gov_token)` | none | attacker-chosen ILN address gets mint authority over the governance token |
| `reputation_bonus` | `init(admin)` | none, and no double-init guard | attacker controls reputation bonus config |
| `iln_governance` | `initialize(...)` | none | attacker picks the protocol addresses and admin |

Protection relied on deploying and initializing in one script. Nothing in the
code enforced it.

## Constructor signatures

The arguments and validation are the same as the old initializers, except
that `insurance_pool` and `iln_distribution` also take `upgrade_authority`
(ADR-015, Issue #1444), normally the precomputed governance address.

| Contract | `__constructor` arguments | Validation |
|---|---|---|
| `invoice_liquidity` | `admin, usdc_token, eurc_token, xlm_token` | rejects a second initialization |
| `insurance_pool` | `admin, coverage: i128, token, upgrade_authority` | `coverage > 0` (`InvalidAmount`) |
| `iln_distribution` | `iln_contract, gov_token, upgrade_authority` | none (same as before) |
| `reputation_bonus` | `admin` | none (same as before) |
| `iln_governance` | `iln_contract, distribution_contract, reputation_bonus_contract, gov_token, admin, gov_token_total_supply: i128` | none (same as before) |

A constructor that returns an error, or panics, aborts the whole deployment.
No half-initialized instance is left on chain. A deployment that passes no
constructor arguments is also rejected, so a bare `stellar contract deploy`
cannot produce an un-initialized instance.

`insurance_pool` no longer calls `admin.require_auth()` during
initialization. Atomic deployment makes it unnecessary, and it blocked naming
a contract (the ILN core) as admin, since a contract cannot co-sign a deploy
transaction.

## Deployment order and circular references

Some addresses depend on each other. Constructors cannot defer a value to a
later call, so each cycle is resolved explicitly. `scripts/lib/deploy-protocol.sh`
encodes this order, and every deploy script and the localnet smoke test
(#1446) use it.

1. Upload all five WASMs.
2. Precompute the governance address: `stellar contract id wasm --salt <GOV_SALT> --source <deployer>`.
   The contract address depends only on the network, the deployer and the
   salt, not on the WASM.
3. `invoice_liquidity(admin, usdc, eurc, xlm)`.
4. `insurance_pool(admin = ILN, coverage, token = usdc, upgrade_authority = GOV)`.
5. `iln_distribution(iln_contract = ILN, gov_token, upgrade_authority = GOV)`, then hand the governance
   token SAC admin to the distribution contract (`set_admin`) so it can mint
   rewards. The token cannot name distribution as admin up front, because
   distribution does not exist yet.
6. `reputation_bonus(admin = <precomputed governance address>)`.
7. `iln_governance(...)`, deployed with `--salt <GOV_SALT>`. The script
   asserts that the resulting ID equals the precomputed one.
8. Wiring on ILN (`set_distribution_contract`, `set_insurance_pool`) and the
   cross-contract verification checks.

Tests follow the same pattern. When a test needs an address before the
contract exists, it reserves one with `Address::generate` and later runs the
constructor with `env.register_at(&addr, Contract, (args,))`, the in-process
equivalent of a salted deploy.

## Minimum protocol version

* Constructors need protocol 22 or later.
* The workspace builds with `soroban-sdk` 29, which stamps each WASM with
  interface version 29. The target network must therefore run protocol 29 or
  later. Check with `stellar network info` / `getVersionInfo` before
  deploying.

## Existing testnet deployments (legacy init)

Constructors run only when an instance is created. They do not run on
`upgrade`. Instances deployed before #1447 have already been initialized
through the old entry point and stay as they are until redeployed.

To bring up an older instance that was deployed but never initialized (for
example while reproducing a testnet incident), build with the
`legacy-init` feature:

```sh
stellar contract build --package invoice_liquidity --features legacy-init
```

This re-enables `initialize` (`init` for `reputation_bonus`) with its old
signature. It is **testnet only**:

* It is rejected (`AlreadyInitialized`, or the "already initialized" panic
  in `iln_distribution`) once the constructor, or an earlier legacy call, has
  run.
* The legacy `invoice_liquidity` guard now keys on `Admin`, which is always
  written, instead of `InvoiceCount`, so the re-initialization hole is closed
  on that path too.
* Mainnet builds must never enable it. `scripts/deploy-mainnet.sh` builds
  without features.

Upgrading a legacy instance to a constructor-based WASM is safe: the new
WASM's constructor does not run, and the stored state from the old
`initialize` is used as-is.

## Verification

```sh
grep -rn "__constructor" contracts --include=*.rs | grep -v test
cargo test --workspace
cargo test -p invoice_liquidity --features legacy-init tests_constructor
```

Each contract has a test showing that `initialize`/`init` cannot run after a
constructor-based deployment:

* `invoice_liquidity`: `tests_constructor::test_initialize_cannot_run_after_constructor`
* `insurance_pool`: `test::initialize_cannot_run_after_constructor`
* `iln_distribution`: `test::initialize_cannot_run_after_constructor`
* `iln_governance`: `test::test_initialize_cannot_run_after_constructor`
* `reputation_bonus`: `tests/constructor.rs::test_init_cannot_run_after_constructor`

These pass in both the default and the `legacy-init` build. The call fails
because the function does not exist in the default build, and with
`AlreadyInitialized` in the legacy build.

---

> **Background: the audit below predates constructors (#1447).** Where it
> describes calling `initialize` in a separate transaction, or a front-run
> window between deployment and initialization, the constructor flow above
> supersedes it. That entry point now exists only in `legacy-init` builds.

## Initialization Hardening (Issue #1162)

This document describes how `invoice_liquidity` initialization is authorized,
why it is safe against replay and competing first callers, and how operators
should recover from a failed or interrupted initialization.

---

### 1. Background

Soroban separates **WASM deployment** (`stellar contract deploy`) from
**initialization** (`initialize`). Deployment installs the instance; a separate
transaction must then establish the privileged `admin` address.

Before #1162, `initialize(env, admin, usdc_token, eurc_token, xlm_token)` in
[lib.rs](../contracts/invoice_liquidity/src/lib.rs) had two weaknesses:

1. It never called `admin.require_auth()`, so **anyone** could be the first
   caller.
2. It inferred "already initialized" from the presence of `DataKey::InvoiceCount`
   alone — an optional-looking signal that a partially set-up instance might not
   have.

Because the admin controls fees, approved tokens, oracle settings, pause state,
upgrades, migrations, and other governance-integrated operations, an
unauthorized first caller could seize the instance during the public window
between deployment and initialization.

---

### 2. Authenticated initialization flow

`initialize` now **requires the supplied `admin` to authorize the call**:

```rust
if crate::storage::is_initialized(&env) {
    return Err(ContractError::AlreadyInitialized);
}

// The intended initializer must authorize the call.
admin.require_auth();

// Checks-effects-interactions: write the marker first.
env.storage()
    .instance()
    .set(&crate::storage::DataKey::Initialized, &true);
env.storage()
    .instance()
    .set(&crate::storage::DataKey::Admin, &admin);
```

Consequences:

- The `admin` argument **must be the same identity that signs the transaction**.
- A deployer, CI key, or any other key **cannot** authorize initialization on
  behalf of a *different* administrator. If the intended admin is not the
  deployer, that admin must submit the `initialize` transaction themselves
  (e.g. `stellar contract invoke --source <admin-key> ... -- initialize ...`).

#### Deployer vs. administrator

| Scenario | Whoever may call `initialize` |
|----------|-------------------------------|
| Admin == deployer | The deployer (single signed transaction) |
| Admin != deployer | The admin identity only — the deployer cannot authorize for it |

`scripts/deploy-testnet.sh` handles both: when `INVOICE_LIQUIDITY_ADMIN`
matches the deployer it initializes automatically; otherwise it prints the exact
`stellar contract invoke --source <admin-key>` command to run manually.

---

### 3. Replay safety and competing initializers

Initialization is **one-shot and fail-closed**:

- **Authoritative marker.** `DataKey::Initialized` is written *before* any other
  state (checks-effects-interactions), so once setup begins the instance is
  already marked and a competing call fails deterministically.
- **Legacy signal detection.** `storage::is_initialized` additionally treats the
  historical `Admin` / `Config` / `NextInvoiceId` / `InvoiceCount` keys as
  "already initialized". An instance created before #1162 therefore **cannot be
  re-initialized after an upgrade**, closing the takeover path on existing
  deployments.
- **Deterministic failure.** Any repeated or competing call returns
  `ContractError::AlreadyInitialized` (code `16`) rather than silently
  succeeding or partially overwriting admin.

The `Initialized` key is **appended last** in the `DataKey` enum on purpose:
`#[contracttype]` encodes variants by position, so inserting it earlier would
renumber every following key and corrupt existing storage. See
[storage-layout.md](./storage-layout.md).

#### Invariants

| ID | Invariant |
|----|-----------|
| INV-INIT1 | `initialize` succeeds only when `admin.require_auth()` passes. |
| INV-INIT2 | After a successful `initialize`, a second call returns `AlreadyInitialized`. |
| INV-INIT3 | A competing caller (different signer/address) can never change the stored `Admin`. |
| INV-INIT4 | Any pre-existing initialization signal (marker **or** legacy key) blocks re-initialization. |
| INV-INIT5 | A reverted `initialize` commits **no** authority (marker/admin/config) and **no** token state (approvals/decimals/list). |
| INV-INIT6 | A successful `initialize` commits authority *and* fully registered bootstrap tokens together; `get_initialization_state().consistent` is then `true`. |

---

### 4. Write-sequence hardening and partial-setup detection

Issue #1166 hardens the *write sequence* itself and makes the
"all-or-nothing" property externally verifiable.

#### 4.1 Post-condition guard in `initialize`

After every write, `initialize` re-checks the instance with
`storage::initialization_is_consistent` and returns
`ContractError::InitializationInconsistent` (code `53`) if authority and the
three bootstrap tokens are not *all* present. Because a Soroban call that
returns `Err` rolls back the entire invocation, this means an instance that
carries **partial authority or token state can never be committed** — even if a
future maintainer reorders the writes or inserts a fallible step between them.
The `Initialized` event is therefore only emitted on a fully consistent setup.

#### 4.2 Verifying an instance in the field

`get_initialization_state()` (Access: **Anyone**) returns an
`InitializationState` snapshot so operators and indexers can confirm an instance
was not left half-configured:

| Field | Meaning |
|-------|---------|
| `initialized` | Any initialization signal is present (see `is_initialized`). |
| `marker_set` | The authoritative `Initialized` marker is present. |
| `admin_set` | An `Admin` is recorded. |
| `config_set` | A `Config` is recorded. |
| `token_list_len` | Number of tokens in the `TokenList` (`0` = none). |
| `consistent` | Authority **and** all three bootstrap tokens (approved, with decimals) are present. |

The snapshot is O(1): it inspects instance keys plus only the three bootstrap
tokens named by `Config`, so it never iterates the (unbounded) approved-token
list.

> **Residual risk.** `consistent` asserts the three *bootstrap* tokens are fully
> registered; it does not audit tokens added later via `add_token`, nor does it
> re-derive each token's on-chain `decimals()` (see
> [token-decimals-audit](./token-decimals-audit.md) for that
> per-token check). A `false` `consistent` on an `initialized == true` instance
> indicates a partial setup to investigate; it is not, by itself, proof of a
> security incident.

---

### 5. Failure recovery

| Situation | Symptom | Recovery |
|-----------|---------|----------|
| Init transaction rejected (auth) | `Unauthorized` | Re-run `initialize` **from the intended admin key**. |
| Init ran but the app never recorded success | Chain shows `AlreadyInitialized` on retry | Initialization **already succeeded**; no action needed — verify via `get_admin`. |
| Partial/reverted setup | Transaction reverted | Nothing was committed (Soroban transactions are atomic); re-run `initialize`. Confirm with `get_initialization_state()` — a reverted call leaves `initialized == false`. |
| Partial setup committed by an older build | `get_initialization_state()` shows `initialized == true` but `consistent == false` | Investigate which signal is missing via the snapshot fields; recover through the documented admin/governance flow (§4.2) — `initialize` cannot re-run. |
| Wrong admin was set (pre-#1162 instance) | `get_admin` returns an unexpected address | Rotate admin via the governance/admin flow (see [multisig-admin-runbook.md](./multisig-admin-runbook.md)); `initialize` cannot re-run. |
| Admin identity differs from deployer | Deployer-init fails with auth error | The admin must submit `initialize` themselves (see §2). |

Because the transaction is atomic, there is no partially-initialized on-chain
state to clean up: a failed `initialize` leaves the instance exactly as it was
(INV-INIT5).

---

### 6. Operational scripts

- `scripts/deploy-testnet.sh` — performs the **authenticated** `initialize`
  step immediately after deployment (tolerating `AlreadyInitialized` as a
  no-op), or prints the manual command when admin ≠ deployer.
- `scripts/seed.ts` — initializes only if `get_invoice_count` is unavailable;
  its admin argument is the same key that signs the transaction.
- `scripts/smoke-test.ts` — same pattern; the `admin` argument equals the
  signing key.

---

### 7. Tests

Coverage lives in
[tests_initialization_hardening.rs](../contracts/invoice_liquidity/src/tests_initialization_hardening.rs):

Issue #1162:

- `initialize_requires_admin_authorization`
- `initialize_succeeds_when_admin_authorizes`
- `repeated_initialize_fails_deterministically`
- `competing_initializer_cannot_seize_admin`
- `explicit_marker_alone_blocks_reinitialization`
- `legacy_initialized_deployment_cannot_be_reinitialized`

Issue #1166:

- `reverted_initialize_leaves_no_partial_authority_or_token_state`
- `successful_initialize_commits_complete_consistent_state`
- `initialization_state_view_detects_partial_setup`
- `competing_initialize_leaves_authority_and_token_state_intact`

---

### 8. References

- Issue #1162 — Secure deploy-time initialization and prevent unauthorized admin selection
- Issue #1166 — Harden `initialize` storage writes against partial setup
- [storage-layout.md](./storage-layout.md)
- [upgrade-guide.md](./upgrade-guide.md)
- [multisig-admin-runbook.md](./multisig-admin-runbook.md)
