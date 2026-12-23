# Token decimal normalization invariants (Issue #1177)

This document records the **verified** decimal-normalization behavior of the
`invoice_liquidity` contract across every financial entry point that touches a
token amount: submission, funding, settlement and outbound payout. It is a
bounded review, not a claim that a defect exists. Verified observations are
separated from residual risk in [§6](#6-verified-findings-vs-residual-risk).

- **Scope file:** [`contracts/invoice_liquidity/src/token_safety.rs`](../contracts/invoice_liquidity/src/token_safety.rs)
  (decimals registration/validation) and the funding/settlement call sites in
  `contracts/invoice_liquidity/src/lib.rs`.
- **Compatibility:** no API, storage key or error-variant change is introduced
  by this review. Everything below describes behavior that already ships.
- **Terminology:** *registered decimals* is the `u32` stored under
  `DataKey::TokenDecimals(token)`. *Native precision* is the integer scale the
  token's own `decimals()` reports (e.g. 7 for a classic-asset SAC, 6 for a
  6-decimal SEP-41 token).

---

## 1. Source of truth for precision

| Layer | Source | Enforced by |
| --- | --- | --- |
| Registered decimals | `DataKey::TokenDecimals(token)` | `token_safety::registered_token_decimals` (`token_safety.rs:64`) |
| On-chain decimals | token's `decimals()` | `token_safety::validate_token_decimals` (`token_safety.rs:44`) |
| Mismatch audit | both of the above | `token_safety::audit_token_decimals` (`token_safety.rs:107`) |

- `initialize` writes bootstrap decimals directly: USDC `6`, EURC `6`, XLM `7`
  (`lib.rs:175-207`). These values are **not** checked against the token's own
  `decimals()`.
- `add_token` requires `declared == token.decimals()`; a token that cannot
  report decimals is rejected with `TokenDecimalsUnavailable`, and an
  out-of-range or mismatched value with `InvalidTokenDecimals`
  (`token_safety.rs:44-60`). `MAX_TOKEN_DECIMALS = 18`.
- `registered_token_decimals` **fails closed** with
  `TokenDecimalsNotConfigured` when a token has no registered entry; there is no
  silent fallback to 6.

---

## 2. Single precision source (Issue #1443)

The governance-managed decimals registry (`add_token(token, decimals)`,
`get_token_decimals`, `audit_token_decimals`) is the **only** source of token
precision in the contract.

Before Issue #1443, `fund_invoice` and `mark_paid` branched on whether the
invoice token was the configured XLM, EURC or USDC address and called a
per-asset "normalize" helper. Each helper returned its input unchanged despite
a doc comment promising a decimal conversion, and the transferred amount was
computed from the "normalized" value while accounting used the raw value.
That dead layer has been removed:

**INV-DN1 (no rescaling):** amounts are stored, accounted and transferred in the
token's **native precision**. No scaling, shifting or truncation occurs, and
registered decimals are never used to rescale an amount.

**INV-DN2 (one amount variable):** in `fund_invoice` the transferred `cost` and
the recorded `amount_funded`, funder contribution, outstanding principal and
`add_volume` all derive from `fund_amount`; in `mark_paid` the payer transfers
exactly the `amount` added to `amount_paid` and subtracted from outstanding
principal.

If the protocol ever needs cross-decimal normalization (for example a
USD-denominated cap or distribution accrual), it must be computed from
`get_token_decimals(token)` in one checked helper and applied to the transfer
and every accounting write alike.

The `is_xlm_token` / `is_usdc_token` / `is_eurc_token` matchers remain only to
attribute the legacy `TotalVolumeXlm/Usdc/Eurc` counters in `add_volume`. The
`Config::xlm_sac_address` / `usdc_sac_address` / `eurc_sac_address` fields they
read are **legacy**; removing them changes the on-chain `Config` layout and is
left to a follow-up storage migration.

---

## 3. Amount floor (the one place decimals are consumed)

`validate_invoice_terms_with_token` (`lib.rs:4347`) computes

```
min_amount = ten_pow(registered_token_decimals(token))
```

and rejects `amount < min_amount` with `InvalidAmount`. `ten_pow`
(`lib.rs:4281`) is `10^exp` with saturating multiplication.

- 6-decimal token → floor `1_000_000` (= 1 whole unit at 6 decimals).
- 7-decimal token → floor `10_000_000` (= 1 whole unit at 7 decimals).

**INV-DN4 (floor scaling):** the invoice amount floor is exactly `10^registered
decimals`, and an unregistered token fails closed with
`TokenDecimalsNotConfigured` before any amount comparison.

Call sites: `submit_invoice` (`lib.rs:1989`), `update_invoice` (`lib.rs:2105`),
`submit_invoices_batch` (`lib.rs:2230`). This is the only entry point that
consumes decimals for an amount comparison; the former decimals-blind helper
with a hardcoded 6-decimal floor was removed in Issue #1051.

---

## 4. Entry-point map

| Entry point | Amount handling | Decimals used? |
| --- | --- | --- |
| `submit_invoice` | floor via `validate_invoice_terms_with_token`; stored as-is | floor only |
| `update_invoice` | same floor; stored as-is | floor only |
| `submit_invoices_batch` | same floor per item; stored as-is | floor only |
| `convert_invoice_token` | target token must be approved; amount unchanged | no |
| `fund_invoice` | transfer `cost = fund_amount - discount`; ledger fields, funder list and `add_volume` record the same `fund_amount` | no |
| `mark_paid` | transfer `amount`; `amount_paid` records the same `amount` | no |
| `token_safety::transfer_out_strict` / `pay_or_escrow` / `claim_pending` | transfer the exact `amount` argument | no |
| `add_token` | fee-on-transfer probe at fixed `1_000_000`; validates `declared == decimals()` | validation only |

**INV-DN3 (accounting parity):** along every funding, settlement and payout
path, the number of base units moved equals the number of base units recorded.
This holds because transfer and accounting use one amount variable (INV-DN2);
it is asserted, not assumed, by the tests in §5.

**INV-DN5 (payouts unscaled):** `token_safety.rs` performs no scaling at all —
`transfer_out_strict` (`token_safety.rs:240`), `pay_or_escrow`
(`token_safety.rs:259`) and `claim_pending` (`token_safety.rs:305`) transfer the
exact amount they are given, and `pending_payout` bookkeeping stores that same
value. Any rescaled amount handed to them would be paid out verbatim.

---

## 5. Tests

`contracts/invoice_liquidity/src/tests_token_decimal_normalization.rs` (Issue
#1177) pins the invariants above:

- `fund_and_settle_balance_deltas_match_accounting_for_every_token_class` —
  INV-DN1/INV-DN2 (Issue #1443): exact LP, freelancer and payer balance deltas
  for funding plus partial and full settlement, in a 6-decimal token (USDC), a
  7-decimal token (XLM) and a third approved token added via `add_token`.
- `six_decimal_token_floor_is_one_whole_unit` / `seven_decimal_token_floor_is_one_whole_unit`
  — INV-DN4 at the exact boundary (below-floor rejected, at-floor accepted).
- `unregistered_token_fails_closed` — `TokenDecimalsNotConfigured`.
- `funding_transfers_exactly_amount_minus_discount_in_native_units` — INV-DN3
  end-to-end across a full fund.
- `settlement_transfers_exactly_amount_in_native_units` — INV-DN3 across
  `mark_paid`.
- `custom_token_amount_is_not_rescaled` — a custom (non-USDC/EURC/XLM) token's
  amount is not rescaled.

These tests document observed behavior; they do not assert a vulnerability.

---

## 6. Verified findings vs. residual risk

### Verified findings (observed, no defect inferred)

- **VF-1 — There is no normalization layer.** Amounts are native-precision
  throughout (INV-DN1); the former identity helpers were removed in #1443.
- **VF-2 — Decimals are used only for the submission/update floor.** No other
  code path rescales an amount by registered decimals.
- **VF-3 — Parity holds today.** Transferred base units equal accounted base
  units in funding, settlement and payouts (INV-DN3, INV-DN5).
- **VF-4 — Unregistered tokens fail closed.** `registered_token_decimals`
  returns `TokenDecimalsNotConfigured`; there is no silent 6-decimal default.

### Residual risk (latent; not a live vulnerability)

- **RR-1 / RR-2 / RR-3 — Resolved (Issue #1443).** The dual accounting of the
  funding and settlement amounts, the raw-vs-normalized `add_volume` input, and
  custom tokens sharing a "USDC" normalizer branch all came from the removed
  per-asset helpers. Transfer and accounting now use one amount variable.
- **RR-4 — Bootstrap decimals are unvalidated and may already diverge.** USDC
  and EURC are registered as `6` in `initialize` without probing the token.
  Classic-asset SACs (including real USDC/EURC on Mainnet) report `7`, so the
  stored floor can be one decade too small for those tokens. This is observable
  on-chain via `audit_token_decimals` / `TokenDecimalsAudit::matches` and by an
  off-chain monitor; it is documented as a known limitation in
  `docs/token-safety.md`. Because amounts are never rescaled, a wrong registered
  value affects **only** the minimum-amount floor, not the transferred amount.
- **RR-5 — Stale parameter documentation.** The `InvoiceParams::amount` doc
  comment in `invoice.rs:99` describes the amount as "stroops
  (1 USDC = 10_000_000)", i.e. 7 decimals, which contradicts the bootstrap 6
  decimals recorded for USDC. Off-chain integrators should rely on the
  token's own `decimals()`, not this comment.

### Assumptions and data sources

- Amounts are signed `i128` base units in the invoice's `token`.
- Registered decimals are assumed stable for a token once written; removing a
  token does not clear its `TokenDecimals` entry (`lib.rs:1052-1082`).
- Authorization for every entry point above is unchanged by this review: funding
  and settlement require the caller's `require_auth`; `add_token` /
  `remove_token` / `set_token_volume_cap` are admin-only.

---

## 7. Operator guidance

1. After `initialize`, call `audit_token_decimals` for each bootstrap token and
   reconcile any divergence with the values the SACs actually report before
   relying on the amount floor.
2. Do not assume the on-chain amount is rescaled; it is always in the token's
   native precision.
3. Treat INV-DN2 as a review gate: any future cross-decimal conversion must come
   from `get_token_decimals` in one checked helper and be applied to the
   transfer, every accounting write and the `add_volume` call alike, or parity
   breaks.
