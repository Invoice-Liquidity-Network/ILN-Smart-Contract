# ADR-015: Authoritative Reputation Input for Insurance Premium Discounts

**Date:** 2026-12-21  
**Status:** Proposed

## Context

The insurance pool prices LP premiums as
`base_rate + default_count × risk_multiplier` (Issue #528). Issue #1442 asks
for a reputation-based discount on that default loading, and identifies two
ways it can go wrong:

1. **Wrong source.** `reputation_bonus` exposes `get_reputation(addr) ->
   ReputationScore { invoices_submitted, invoices_paid, invoices_defaulted,
   score }`. Its scores come from `reputation_bonus::mark_paid`, which only
   needs the payer's signature and moves no tokens. So those scores are not
   evidence of real settlement. They also track freelancers and payers, not
   LPs. [ADR-011](ADR-011-reputation-state-source-of-truth.md) is explicit:
   *protocol decisions use only `invoice_liquidity` reputation*, and
   insurance pricing is a protocol decision that protects pool solvency.
2. **Silent type mismatch.** Decoding a struct-returning cross-contract call
   as a bare `u32` with `unwrap_or(0)` always "succeeds" with `0`. The
   discount silently disappears, and a mock that returns `u32` would hide
   the bug.

## Decision

**The only reputation input for LP premium discounts is
`invoice_liquidity::lp_score(lp) -> u32`.**

| Concern | Rule |
|---------|------|
| Source | The `invoice_liquidity` deployment configured via `set_lp_reputation_source`. Never `reputation_bonus`. |
| Why that score | It is changed only by real protocol activity: +1 each time the LP fully funds an invoice, with tokens moving in `fund_invoice`. It is LP-scoped, so it matches the subject being priced. |
| Interface | A typed `#[contractclient]` (`LpReputationSourceClient`) declares `fn lp_score(env, lp: Address) -> u32`, the exact ILN signature. No `Val` is decoded by hand. |
| Config validation | `set_lp_reputation_source` (admin) makes a probe `try_lp_score` call and rejects a target that does not return a `u32` (`InvalidReputationSource`). Pointing it at `reputation_bonus` or any other wrong contract fails at configuration time. |
| Score domain | ILN caps LP scores at 100 (`set_lp_score`); new LPs read as the neutral `DEFAULT_LP_SCORE = 50`. The pool clamps the score to `[0, 100]` anyway, as defense in depth. |
| Score → discount | `discount_pct = clamp(score − 50, 0, 50) × 2`. A score at or below neutral 50 earns no discount; 75 earns 50%; 100 earns 100%. Anchoring at neutral means simply being new does not halve everyone's default loading. |
| Applying the discount | `effective_defaults = default_count × (100 − discount_pct) / 100`, applied to the default-loading term only. Since `discount_pct ∈ [0, 100]`, the effective count is in `[0, default_count]`: it can never go negative or price below `base_rate`. |
| Lookup failure | Fail closed: no discount (full risk premium). Emit `rep_fail` `(lp, source)` from `calculate_premium_rate_bps`. Also expose the view `get_reputation_discount_pct(lp)`, which returns `Err(ReputationLookupFailed)`, so failures are visible in simulation as well as in transactions. |
| No source configured | No discount; identical to pre-ADR pricing. |
| Cost | The cross-contract call is made only when `default_count > 0`, the only case where a discount can change the rate. LPs with no defaults pay no extra CPU. |

## Alternatives Considered

| Alternative | Why rejected |
|-------------|--------------|
| Keep `reputation_bonus` and fix the decoding | Its scores are not settlement-backed and are not LP-scoped. Contradicts ADR-011. |
| Map raw score linearly (`effective = defaults × (100 − score)`) | With neutral 50, every new LP would get a 50% discount. A score above 100 (from a misconfigured or upgraded source) would make the effective default count negative. |
| Depend on the `invoice_liquidity` crate for its client | `invoice_liquidity` already depends on `insurance_pool`, so this would create a crate cycle. A one-method interface trait is enough and pins the ABI. |
| Fail open (apply the max discount) when the lookup fails | Under-prices risk exactly when the system is misconfigured, which is the failure mode #1442 is about. |
| Pass the score into `calculate_premium_rate_bps` from ILN | Lets the caller choose its own discount. The pool must read the authoritative source itself. |

## Consequences

**Positive:**
- Premium discounts rest on settlement-backed, LP-scoped reputation, in line with ADR-011.
- Type mismatches surface at configuration time, not as a silent zero.
- A failed lookup is observable (event + view) and always errs toward solvency.

**Negative / Trade-offs:**
- ILN LP scores only increase today, because defaults do not lower `lp_score`. Default history is still priced through the pool's own `default_count`. The discount only softens that loading for LPs with a long funding record. If ILN later penalises LP defaults, the discount tightens automatically.
- One cross-contract call per premium calculation for LPs with defaults. Covered by the `insurance_reputation_integration` cost check.
