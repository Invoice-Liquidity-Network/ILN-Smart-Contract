# Dependency Interface Versions and Deprecation Windows

**Issue:** #1391 · **Scope:** `invoice_liquidity`'s two versioned cross-contract dependencies (oracles, the insurance pool) · **Companion:** [dependency-failure-matrix.md](dependency-failure-matrix.md) (what happens when a call to these dependencies fails at runtime, as opposed to at registration time, which is this document's subject)

This matrix states, for each dependency interface `invoice_liquidity` depends on: the version it currently expects, which of its own entry points actually check that version, and what a partner deployer needs to do, in what order, to upgrade safely. Every claim below is checked against the current registration call sites — not a declared compatibility policy, because the repository does not have one beyond what's enforced in code.

## 1. Versioned dependencies and who checks them

| Dependency | Version constant | Current value | Checked by | Not checked by |
|---|---|---|---|---|
| Oracle (Identity or Price feed) | `oracle_interface::ORACLE_INTERFACE_VERSION` (`contracts/invoice_liquidity/src/oracle_interface.rs:13`) | `1` | `register_oracle` (`oracle_registry.rs:259`), `register_token_oracle` (`oracle_registry.rs:312`) — both call `verify_oracle_interface_version` (`oracle_registry.rs:950`) | `add_identity_oracle` (`oracle_registry.rs:1168`), `add_price_source` (`oracle_registry.rs:1015`) — **neither calls `verify_oracle_interface_version` at all** |
| Insurance pool | `insurance_interface::INSURANCE_INTERFACE_VERSION` (`contracts/insurance_pool/src/insurance_interface.rs:21`) | `1` | **Nothing.** `set_insurance_pool` (`contracts/invoice_liquidity/src/lib.rs:1033`) never calls `interface_version()` on the address it's given. | Every registration path |

**The insurance pool's own interface doc comment describes a check that does not exist in the caller.** `InsurancePoolInterface::interface_version`'s doc comment reads *"Callers should reject configuration of a pool that reports a different value"* (`insurance_interface.rs:30`–`31`) — but `set_insurance_pool` does not call it, so any address, including one that doesn't implement the interface at all, can be configured. `storage::set_insurance_pool_interface_version`/`get_insurance_pool_interface_version` (`storage.rs:501`–`510`) exist to record a verified version, exactly mirroring the oracle registry's pattern, but nothing in `lib.rs` ever calls the setter — they are currently dead code. **This is a gap in the current implementation, not a documented compatibility policy; closing it is tracked as a recommendation in [§4](#4-recommendations-not-yet-implemented), not reported here as working behavior.**

**Multi-source oracle registration skips the version check the single-oracle path enforces.** `register_oracle`/`register_token_oracle` (the original, single-oracle-per-feed path) reject an oracle whose `interface_version()` doesn't exactly equal `ORACLE_INTERFACE_VERSION` (`ContractError::IncompatibleInterfaceVersion`). `add_identity_oracle` and `add_price_source` — the newer multi-oracle quorum and multi-source price paths added after Issue #1047/#1064 — accept any address with no version call at all. An oracle added only through these two functions is never checked for interface compatibility, at registration or afterward.

## 2. Compatibility policy: what's actually enforced

- **No backward compatibility window.** Where a version check runs at all (oracle `register_oracle`/`register_token_oracle` only), it is **exact equality**: `version != ORACLE_INTERFACE_VERSION` is rejected outright (`oracle_registry.rs:954`–`957`). There is no "supported range," no deprecated-but-tolerated older version, and no forward-compatibility for a newer oracle reporting a version this build of `invoice_liquidity` doesn't recognize yet.
- **The check only runs at registration time, never again.** `verify_oracle_interface_version` is called from `register_oracle`/`register_token_oracle` and nowhere else — not from any read path, not from a periodic health check, and not automatically after an `invoice_liquidity` contract upgrade. If a future `invoice_liquidity` build bumps `ORACLE_INTERFACE_VERSION`, every oracle registered under the old value stays registered and is still queried normally; nothing re-verifies it. The bump only takes effect for the *next* `register_oracle`/`register_token_oracle` call.
- **A rejected registration changes nothing.** `register_oracle`/`register_token_oracle` return `Err(ContractError::IncompatibleInterfaceVersion)` before any storage write, so a failed upgrade attempt leaves the previously-registered oracle (if any) exactly as it was — see [dependency-failure-matrix.md](dependency-failure-matrix.md) for the general "rejection is state-free" pattern this follows.

## 3. Safe upgrade ordering

Given the asymmetry in §1, "safe order" differs by path:

**Oracle, via `register_oracle` / `register_token_oracle` (version-checked):**
1. Deploy the new oracle contract build reporting the target `interface_version()`. (Soroban contract code is immutable once deployed except via that contract's own `upgrade()` if it has one — this is a new address, not an in-place change, unless the oracle implementation deliberately supports upgrade.)
2. Confirm the target version matches this `invoice_liquidity` build's compiled-in `ORACLE_INTERFACE_VERSION` — if it was bumped in the same release as the oracle, deploy/upgrade the `invoice_liquidity` contract first, or the registration call in step 3 will reject the new oracle under the *old* constant.
3. Call `register_oracle`/`register_token_oracle` with the new address. A version mismatch rejects cleanly (§2) and the old oracle (if any) remains registered and in service — so this step is safe to retry.
4. Only after step 3 succeeds does the old oracle stop being queried for that feed/token. There is no explicit "retire" step beyond pointing the registration at the new address (or `remove_oracle` to unregister entirely).

**Oracle, via `add_identity_oracle` / `add_price_source` (not version-checked):** there is no enforced ordering, because there is no check to satisfy. An operator relying on these paths is responsible for confirming interface compatibility out-of-band before calling them — the contract will accept an incompatible or non-conforming address without complaint until it is actually queried (see [dependency-failure-matrix.md §2.1](dependency-failure-matrix.md#21-funding--fund_invoice) for what a non-responding oracle does at query time: the multi-oracle paths degrade gracefully to "no opinion" rather than reverting, so a genuinely broken oracle silently stops contributing instead of surfacing an error here either).

**Insurance pool:** there is no enforced ordering, for the same reason — `set_insurance_pool` accepts any address immediately. An operator upgrading the insurance pool should independently confirm the new pool's `interface_version()` equals `INSURANCE_INTERFACE_VERSION` before calling `set_insurance_pool`, since the contract will not do it for them.

## 4. Recommendations (not yet implemented)

These are suggestions for closing the gaps in §1 — not claims about current behavior:

- Wire `set_insurance_pool` to call `interface_version()` on the candidate address and reject a mismatch, mirroring `verify_oracle_interface_version` exactly, and have it call the already-present (currently dead) `storage::set_insurance_pool_interface_version` on success.
- Either add the same version check to `add_identity_oracle`/`add_price_source`, or document in their own doc comments (not just here) that they intentionally skip it, so a future reader doesn't assume parity with `register_oracle`.
- Consider re-verifying a registered oracle/pool's version after an `invoice_liquidity` contract `upgrade()` that bumps either version constant, so a stale dependency doesn't silently continue serving requests under a version this build no longer intends to support.

## 5. What this document does not claim

- It does not declare a committed deprecation timeline for `ORACLE_INTERFACE_VERSION` or `INSURANCE_INTERFACE_VERSION` version `1` — no newer version exists in this repository to deprecate against yet.
- It does not change contract behavior; every gap described in §1 and §3 is the current, as-shipped behavior, reported as-is.
