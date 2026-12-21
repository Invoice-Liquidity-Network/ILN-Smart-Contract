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
