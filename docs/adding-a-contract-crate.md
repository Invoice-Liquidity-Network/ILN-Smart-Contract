# Contributor Guide — Adding a New Soroban Contract Crate (Issue #1330)

**Audience:** a contributor introducing a new contract crate to this
workspace.

**What this is:** the exact checklist plus a minimal crate skeleton —
crate naming, workspace membership, test registration, ABI/spec
generation, dependency wiring, access-control documentation, and release
gates — with every command tied to the repository target that actually
runs it.

**What this is not:** it does not add a crate, and it does not change
workspace, build, security or release automation. Throughout, each item is
labelled **[automatic]** (current tooling does it for you), **[manual]**
(current tooling requires you to wire it), or **[recommended]** (a
convention this guide proposes; nothing enforces it). Nothing here
promises automatic registration or deployment that the repository does
not perform.

---

## 1. How the workspace discovers crates

**Source of truth: the repository-root [`Cargo.toml`](../Cargo.toml).**
There is no `contracts/Cargo.toml` and none should be described to
contributors — the root manifest is the only workspace manifest.

```toml
members = [
  "contracts/*",            # Cargo.toml:3–5
]

# `contracts/*` globs every directory under contracts/, including ones that
# are containers rather than crates (no Cargo.toml of their own). Cargo errors
# out on those, so they have to be excluded explicitly.
exclude = [
  "contracts/tests",        # Cargo.toml:11 — container of *.rs test files
  "contracts/examples",     # Cargo.toml:13 — holds twap_oracle/, an example
]                          #                    crate that is not part of the build
```

| Directory | Status | Notes |
| --- | --- | --- |
| `contracts/<name>/Cargo.toml` present | **[automatic]** workspace member | The `contracts/*` glob picks it up on the next `cargo` invocation; nothing else to edit in the root manifest. |
| `contracts/tests/` | excluded (`Cargo.toml:11`) | A container of integration-test `.rs` files with no `Cargo.toml` of its own; Cargo errors on it if not excluded. Its `upgrade_probe/` subdirectory *is* a standalone crate (`name = "upgrade_probe"`), built by `make upgrade-probe`, but lives under the excluded path and is not a workspace member. |
| `contracts/examples/` | excluded (`Cargo.toml:13`) | Holds `twap_oracle/` (`name = "twap_oracle_example"`), an example crate that is **not** part of the build — useful as a reference for a standalone crate, never as a member. |
| Workspace members today | — | `invoice_liquidity`, `iln_governance`, `iln_distribution`, `insurance_pool`, `reputation_bonus`, plus `contracts/fuzz` (package `iln_fuzz`). |

**Crate naming [recommended]:** package name = directory name, lowercase
snake_case (`contracts/example_hello/` → package `example_hello`). Two
precedents deviate deliberately and should not be copied: `contracts/fuzz`
holds package `iln_fuzz`, and the excluded `contracts/examples/twap_oracle`
holds `twap_oracle_example`.

The harmless example crate used throughout this guide is
**`example_hello`** — a contract whose only entry point returns a constant
and performs **no token transfer, no admin action and no storage write**,
so a mistake in it cannot move funds.

---

## 2. Minimum files and package metadata

```
contracts/example_hello/
├── Cargo.toml
└── src/
    └── lib.rs
```

`contracts/example_hello/Cargo.toml` (mirrors
[`contracts/insurance_pool/Cargo.toml`](../contracts/insurance_pool/Cargo.toml)):

```toml
[package]
license = "MIT"
name = "example_hello"        # = directory name [recommended]
version = "0.1.0"
edition = "2021"
publish = false

[lib]
crate-type = ["lib", "cdylib"]   # cdylib = the WASM export surface
doctest = false

[dependencies]
soroban-sdk = { workspace = true }

[dev-dependencies]
soroban-sdk = { workspace = true, features = ["testutils"] }
proptest = { workspace = true }
```

`contracts/example_hello/src/lib.rs` (shape only — fill in real logic):

```rust
#![no_std]

use soroban_sdk::{contract, contractimpl, Env};

#[contract]
pub struct ExampleHello;

#[contractimpl]
impl ExampleHello {
    /// Returns a constant. No storage, no token movement.
    ///
    /// # Arguments
    /// * `env` — host environment
    ///
    /// # Returns
    /// * `Ok(...)` on success; see Errors
    ///
    /// # Errors
    /// * none (this entry point performs no checked operation)
    ///
    /// Access: Anyone
    pub fn hello(env: Env) -> u32 {
        let _ = env; // no state read or write
        42
    }
}
```

Notes on what the skeleton must satisfy:

- `#![no_std]` is the contract-crate rule
  ([`CONTRIBUTING.md`](../CONTRIBUTING.md), "Contract crates use
  `#![no_std]`"); use `soroban-sdk` types instead of `std`.
- Every `#[contractimpl] pub fn` needs a doc comment and an `Access:`
  line; mutating ones additionally need `# Arguments`, `# Returns` and
  `# Errors` — that is what `python3
  scripts/check-contract-public-docs.py` gates (§5). **[automatic check,
  manual fix]**.
- Errors belong in a `#[contracterror]` enum in the crate (pattern:
  `contracts/invoice_liquidity/src/errors.rs`); events in a
  `#[contractevent]` type (pattern: `contracts/insurance_pool/src/lib.rs`).
  **[recommended]** structure, but the ABI and docs tooling expects it.

### Dependency wiring

- **Workspace dependencies [automatic]:** declare
  `soroban-sdk = { workspace = true }`, and likewise `proptest` / `rand` /
  `soroban-env-host`. The versions live only in the root manifest
  (`Cargo.toml:16`–`22`: `soroban-sdk = "29.0.1"`,
  `soroban-env-host = "29.0.1"`, `proptest = "1"`, `rand = "0.10.1"`).
  **Do not pin a version inside the crate** — the root comment at
  `Cargo.toml:18`–`19` exists precisely because `soroban-env-host` must
  match what `Cargo.lock` resolves.
- **Cross-crate dependencies [manual]:** use `path = "../other_crate"`.
  Precedent is dev-dependencies only:
  `contracts/invoice_liquidity/Cargo.toml:19`–`35` (insurance_pool,
  iln_governance, iln_distribution, reputation_bonus, plus
  `soroban-sdk = { workspace = true, features = ["testutils"] }` and
  `soroban-env-host = { workspace = true, features = ["testutils"] }`),
  and `contracts/insurance_pool/Cargo.toml` (reputation_bonus).
  Production-side code sharing in this repo is done with an explicit
  `#[path]` include of a single interface file
  (`contracts/invoice_liquidity/src/lib.rs:36`), whose comment explains why
  linking the crate itself would be wrong — **[recommended]**: do not
  introduce a new production cross-crate dependency without maintainer
  discussion.
- **`Cargo.lock` [automatic but required]:** adding a crate changes it.
  Commit the updated lockfile with the crate.

---

## 3. Tests: where they go and how they are registered

| Kind of test | Where it lives | Registration | Source |
| --- | --- | --- | --- |
| Unit / contract tests for the new crate | `src/test.rs` and/or `src/tests_*.rs` | Declare the modules under `#[cfg(test)]` in `src/lib.rs` (`mod tests_token_safety;` etc.). **[automatic]** — `cargo test -p <crate>` picks them up. | `contracts/invoice_liquidity/src/lib.rs:7` (`#[cfg(test)] extern crate std;`) and the "TEST MODULES" block at `lib.rs:5818` onward |
| Integration test file in `contracts/tests/` (workspace-excluded container) | `contracts/tests/<your_test>.rs` | **[manual]** — add a `[[test]]` target with an explicit `path` in the owning crate's `Cargo.toml`. | `contracts/invoice_liquidity/Cargo.toml:37`–`82` (`name = "multi_token_test"`, `path = "../tests/multi_token_test.rs"`, …) |
| Shared test helper | `contracts/tests/event_snapshot.rs` | **[manual]** — `#[path = "../../tests/event_snapshot.rs"]` inside a test module. | `contracts/invoice_liquidity/src/tests_event_snapshots.rs:11` |

> **Warning [verified precedent]:** an unregistered
> `contracts/tests/*.rs` file is *not* compiled and *not* run. The repo hit
> exactly this: `audit_regression_test` "existed but was never registered,
> so it never compiled or ran" — see the comment at
> `contracts/invoice_liquidity/Cargo.toml:73`–`75`.

Commands (all local, no transactions):

```bash
cargo test -p example_hello      # the new crate only
make test-rust                   # = cargo test, whole workspace (Makefile)
make test-invoice                # per-crate targets exist for the five
                                 # existing crates (Makefile: test-invoice,
                                 # test-governance, test-distribution,
                                 # test-insurance)
```

---

## 4. ABI / spec generation

| Artifact | Command | Coverage today |
| --- | --- | --- |
| `docs/contract-spec.json` | `make spec` (Makefile: `stellar contract inspect` on the built WASM if the `stellar` CLI and `target/wasm32v1-none/release/invoice_liquidity.wasm` exist, otherwise `npx --yes tsx scripts/gen-spec.ts`) | **[manual]** — `scripts/gen-spec.ts:28`–`29` reads only `invoice_liquidity` and `insurance_pool` source dirs |
| `docs/contract-abi.md` | `npx --yes tsx scripts/gen-abi.ts` (the exact command the release gate runs: `scripts/release-gate.sh:93`) | **[manual]** — `scripts/gen-abi.ts:19`–`33` lists only `InvoiceLiquidityContract` and `InsurancePool` |

**[automatic]:** both files are regenerated and diffed by the release
gate's `abi-drift` step (`scripts/release-gate.sh:92`–`96`), which fails if
the committed copies do not match the source. **[manual]:** a new crate
appears in neither file until its name is added to `gen-abi.ts` /
`gen-spec.ts` — and then the regenerated docs must be committed in the
same change, or `abi-drift` fails. There is no automatic registration.

---

## 5. Documentation, access matrix and event gates

| Gate | Command | New-crate coverage today |
| --- | --- | --- |
| Public entry-point docs (doc comment + `Access:`; `# Arguments`/`# Returns`/`# Errors` on mutating fns) | `python3 scripts/check-contract-public-docs.py` (`--fix-access` inserts missing `Access:` lines) | **[manual]** — fixed `CRATES` list of the five protocol crates (`scripts/check-contract-public-docs.py:23`–`29`) |
| Access-control matrix drift | `python3 scripts/generate-access-control-matrix.py --check` (writes `docs/access-control-matrix.generated.md` without `--check`) | **[manual]** — same fixed `CRATES` list (`scripts/generate-access-control-matrix.py:19`–`25`) |
| Event coverage (every state-mutating entry point emits an event or is an approved exemption) | `make event-coverage` (`scripts/check-event-coverage.ts --check`) | **[manual]** — fixed `CONTRACTS` list (`scripts/check-event-coverage.ts:89`–`95`) |
| No `unwrap()` / `expect()` in non-test contract source | `make check-no-unwrap` | **[automatic]** — scans contract source by path, not by crate list |
| Dependency licenses / advisories / bans | `cargo deny check advisories licenses bans sources` (CI: `.github/workflows/cargo-deny.yml`, config `deny.toml`) | **[automatic]** — workspace-wide; the workflow already triggers on `contracts/**/Cargo.toml` |

CI reference: `.github/workflows/contract-docs-and-access-matrix.yml` runs
the two Python gates on PRs touching `contracts/**` (and on every push to
`dev` / `main`); `.github/workflows/event-coverage.yml` runs the event
gate. Both are therefore **[automatic]** in CI once the new crate is
compiled — but note they only *check the crates they are told about*.

Access-control conventions a new crate must follow (documented, not
enforced by tooling): [access-control.md](access-control.md),
[authority-matrix.md](authority-matrix.md), and an `Access:` line per
entry point. Admin-only paths use `require_admin`; caller-scoped paths use
`require_auth` on exactly the address that must consent — see
`docs/access-control-matrix.generated.md` for the current roles.

---

## 6. Build, lint and size checks (local, no transactions)

```bash
make help                 # lists every target
make fmt-check            # cargo fmt --all -- --check
make clippy               # cargo clippy --all-targets -- -D warnings
make lint                 # fmt-check + clippy + check-no-unwrap +
                          # event-coverage + check-wasm-size (Makefile)
make build-rust           # cargo build --target wasm32v1-none --release
make spec                 # regenerate docs/contract-spec.json
```

WASM size gate: `bash scripts/check_wasm_size.sh example_hello`
(**[automatic for the arg form]** — `DEFAULT_CONTRACTS` at
`scripts/check_wasm_size.sh:52` is the five existing crates, but the
script accepts crate names as arguments, so a new crate can be size-checked
today without editing anything; `make check-wasm-size` runs the default
list only).

---

## 7. Release gates

`make release-gate` (`scripts/release-gate.sh`, documented in
[release-gate.md](release-gate.md)) is the single pass/fail check before
tagging or deploying a revision that changes contract code. Its steps:
`fmt`, `clippy`, `no-unwrap`, `test`, `wasm-build`, `wasm-size`,
`access-matrix`, `public-docs`, `abi-drift`, `release-manifest`,
`deploy-dry-run`.

- **[automatic]:** the gate applies when `RELEASE_GATE_BASE...HEAD`
  (default `origin/main`) touches `contracts/`, `Cargo.toml` or
  `Cargo.lock` — a new crate under `contracts/` **does** trigger it, and
  committing the changed `Cargo.lock` triggers it too. If the base ref
  cannot be resolved the gate **fails closed** and runs everything.
- **[automatic]:** exit `0` pass, `1` fail, `2` nothing failed but steps
  were skipped via `RELEASE_GATE_SKIP` (a skip can never look like a pass).
- **[automatic]:** `deploy-dry-run` is `scripts/deploy-mainnet.sh --dry-run`
  — pre-flight only, **no transactions** (Makefile also exposes
  `make deploy-mainnet-dry-run`).
- **[recommended]:** a security review for new contract code is a
  maintainer activity, not a gate — nothing in CI reviews new logic.
  Follow [pre-audit-checklist.md](pre-audit-checklist.md) and
  [SECURITY.md](../SECURITY.md) for what a reviewer will expect.

CI reference: `.github/workflows/release-gate.yml` runs the gate's
toolchain-free script tests on PRs touching the gate or Makefile, and the
full gate on `v*` tags and manual dispatch.

---

## 8. Deployment is wired by hand — and needs configuration

**[manual] — and out of scope for the local verification path.**
Deployment scripts list contracts explicitly:
`scripts/deploy-testnet.sh` (`CONTRACT_NAMES` / `CONTRACT_WASM_PATHS`,
lines 151–162) and its `init_contract` calls, plus
`scripts/deploy-mainnet.sh`, `scripts/deploy-local.sh`,
`scripts/deploy-insurance-pool.sh`. A new crate is **not** deployed
automatically; adding it to those scripts (and to whatever reads
`deploy-summary.json`) is a separate, deliberate change.

Those commands also require network and secret configuration
(`.contracts-testnet.env`, `.contracts-mainnet.env`, signer material —
see [deployment-secrets.md](deployment-secrets.md),
[offline-deployment.md](offline-deployment.md)). **No command in this
guide's verification sequence (§9) needs any of that.**

---

## 9. Clean, no-transaction verification sequence

Copy-paste, in order. Nothing here submits a transaction, contacts a
network, or needs secret configuration; every path is a repository target
from this guide.

```bash
# 1. formatting + lints  (local)
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings

# 2. the new crate's own tests  (local)
cargo test -p example_hello

# 3. the whole workspace still passes  (local)
cargo test

# 4. build the release WASM for the new crate  (local, no deploy)
cargo build --target wasm32v1-none --release -p example_hello
#    workspace alias for step 4:  cargo build-wasm  (.cargo/config.toml)

# 5. size gate for the new crate  (local)
bash scripts/check_wasm_size.sh example_hello

# 6. panic-path gate  (local)
bash scripts/check-no-unwrap-in-contract-source.sh

# 7. contract public-doc gate  (local; fixed CRATES list — see §5)
python3 scripts/check-contract-public-docs.py

# 8. access-matrix drift  (local; fixed CRATES list — see §5)
python3 scripts/generate-access-control-matrix.py --check

# 9. ABI / spec regeneration, then confirm nothing drifted  (local)
npx --yes tsx scripts/gen-abi.ts
make spec
git diff --exit-code -- docs/contract-abi.md docs/contract-spec.json

# 10. optional: the full release gate (local; includes a deploy DRY RUN)
make release-gate
```

Steps 7–9 pass **as written** for a brand-new crate because those tools
still only scan their fixed lists — that is current behavior, not
coverage. If you extend those lists (§4, §5), the same commands become
real checks for your crate.

---

## 10. Checklist

| # | Step | Where / command | Status today |
| --- | --- | --- | --- |
| 1 | Create `contracts/<name>/` with `Cargo.toml` + `src/lib.rs` (§2) | root `Cargo.toml:3`–`5` glob | **[automatic]** membership |
| 2 | Confirm no excluded path is involved | root `Cargo.toml:7`–`14` | **[automatic]** — `contracts/tests`, `contracts/examples` stay excluded |
| 3 | Package name = directory name, `#![no_std]`, `crate-type = ["lib", "cdylib"]`, `publish = false` | §2 | **[recommended]** (matches every member crate) |
| 4 | Dependencies via `{ workspace = true }`; cross-crate via `path = "../..."`; commit `Cargo.lock` | root `Cargo.toml:16`–`22` | **[automatic]** versions, **[manual]** lockfile |
| 5 | Unit tests as `mod tests_*` under `#[cfg(test)]` | `src/lib.rs` | **[automatic]** |
| 6 | Register any `contracts/tests/*.rs` file as a `[[test]]` target | owning crate's `Cargo.toml` (precedent: `invoice_liquidity/Cargo.toml:37`–`82`) | **[manual]** — unregistered files never run |
| 7 | Doc comment + `Access:` (+ `# Arguments`/`# Returns`/`# Errors` on mutating fns) | `python3 scripts/check-contract-public-docs.py` | **[manual]** fix, **[automatic]** CI check for listed crates |
| 8 | Add crate to ABI/spec generators if it should be published there | `scripts/gen-abi.ts:19`–`33`, `scripts/gen-spec.ts:28`–`29`, then `make spec` + commit | **[manual]** — no auto-registration |
| 9 | Add crate to access-matrix / event-coverage lists if it should be gated | `scripts/generate-access-control-matrix.py:19`–`25`, `scripts/check-event-coverage.ts:89`–`95` | **[manual]** — no auto-registration |
| 10 | Size gate | `bash scripts/check_wasm_size.sh <name>` | **[automatic]** with the crate-name argument |
| 11 | Release gate | `make release-gate` | **[automatic]** whenever `contracts/`, `Cargo.toml` or `Cargo.lock` changed |
| 12 | Security/access review of the new logic | [pre-audit-checklist.md](pre-audit-checklist.md), [access-control.md](access-control.md) | **[recommended]** — no automated review exists |
| 13 | Deployment wiring (only if the crate is meant to ship) | `scripts/deploy-*.sh` explicit lists | **[manual]**; requires network + secret config (§8) |

Scope reminder: this guide documents membership, tests, spec/ABI
generation, dependency wiring, access controls and release checks for a
new Soroban contract crate. It adds no crate and changes no workspace,
build, security or release automation.
