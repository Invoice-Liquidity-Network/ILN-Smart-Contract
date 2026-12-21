# Initialization authority audit

Who chooses each privileged value when a contract is created, and how that
choice is protected. Updated for constructor-based initialization (#1447)
and the governed upgrade paths (#1444).

## Per contract

### invoice_liquidity

| Value | Chosen by | Protection | Changed later by |
|---|---|---|---|
| `admin` | deployer, constructor arg | atomic with deployment | `set_admin` (admin, rate limited); multisig flow (ADR-008) |
| `usdc/eurc/xlm` token set | deployer, constructor arg | atomic with deployment | `add_token` / `remove_token` (admin or governance) |
| distribution / insurance pool addresses | admin | `require_admin` | admin |
| WASM | admin | `require_admin` + `UPGRADE_COOLDOWN_LEDGERS` | `upgrade`, or governance `Upgrade` / `UpgradeContract` |

### insurance_pool

| Value | Chosen by | Protection | Changed later by |
|---|---|---|---|
| `admin` (files claims; the ILN core in production) | deployer, constructor arg | atomic with deployment | two-step `propose_admin` / `accept` with timelock |
| `coverage` | deployer, constructor arg (`> 0`) | atomic with deployment | timelocked coverage change, or governance |
| `token` | deployer, constructor arg | atomic with deployment | not changeable |
| WASM (`upgrade_authority`) | deployer, constructor arg (precomputed governance address) | atomic with deployment | `upgrade` by the authority (governance `UpgradeContract`); authority rotated by `set_upgrade_authority` (current authority) |

### iln_distribution

| Value | Chosen by | Protection | Changed later by |
|---|---|---|---|
| `iln_contract` (sole accrual caller) | deployer, constructor arg | atomic with deployment | not changeable |
| `gov_token` (minted on claim) | deployer, constructor arg | atomic with deployment | not changeable |
| mint authority on `gov_token` | token issuer, via SAC `set_admin(distribution)` after deployment | issuer signature | issuer / current SAC admin |
| WASM (`upgrade_authority`) | deployer, constructor arg (precomputed governance address) | atomic with deployment | `upgrade` by the authority (governance `UpgradeContract`); authority rotated by `set_upgrade_authority` (current authority) |

### reputation_bonus

| Value | Chosen by | Protection | Changed later by |
|---|---|---|---|
| `admin` (governance in production) | deployer, constructor arg (precomputed governance address) | atomic with deployment | not changeable |
| `Config` | admin | `update_config` checks caller == admin | admin |
| WASM | admin (governance) | `require_auth` on admin | `upgrade` via governance `UpgradeContract` |

### iln_governance

| Value | Chosen by | Protection | Changed later by |
|---|---|---|---|
| ILN / distribution / reputation / token addresses | deployer, constructor args | atomic with deployment | not changeable |
| `admin` | deployer, constructor arg | atomic with deployment | veto multisig configuration |
| `gov_token_total_supply` | deployer, constructor arg | atomic with deployment | `set_gov_token_total_supply` (ILN-gated) |
| WASM | itself | no `upgrade` entry point | executed, timelocked `UpgradeContract(self, hash)` proposal (ADR-015) |

## Remaining operational trust

Constructors close the front-running window, but these steps still rely on
the deployer:

1. **Argument correctness.** A wrong address passed to a constructor is
   permanent for the "not changeable" rows above. `scripts/lib/deploy-protocol.sh`
   prints every constructor argument before submitting (`--dry-run` prints
   them without submitting), and the post-deploy verification matrix
   re-reads them.
2. **Governance address precomputation.** `reputation_bonus` is deployed
   with the governance address before governance exists. The deploy library
   asserts that the salted governance deployment lands on that address and
   aborts otherwise.
3. **Gov-token SAC admin handoff.** Until the issuer calls
   `set_admin(distribution)` on the token, claims cannot mint. This only
   delays rewards. It does not grant anything to a third party.

See `docs/initialization-hardening.md` for the deployment order and the
legacy testnet path.
