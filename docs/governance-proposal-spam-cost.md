# Governance proposal spam: cost model and mitigation (Issue #768)

Scope: `create_proposal` in `contracts/iln_governance/src/lib.rs`. Stress
tests: `contracts/iln_governance/tests/audit_768_proposal_spam.rs`.

Question: is `MinProposalBalance` high enough to stop someone opening ~100
proposals at once and burying real ones on the `/governance` list page?

**Answer: no.** The gate checks that the proposer *holds* a balance. Proposing
does not spend or lock that balance, so its cost does not grow with the
number of proposals.

## 1. Cost of a 100-proposal flood (before this change)

Assumptions: the governance token has 7 decimals (Stellar asset), so the
default `MinProposalBalance = 1_000` stroops is **0.0001 tokens**. The deposit
(`MinProposalDeposit`, #814) is `0` by default. Network fees are rough
estimates of the Soroban resource fee for one `create_proposal` (about
10 persistent writes): about 0.1 XLM each.

| Strategy | Tokens needed | Tokens lost | Network fees (100 tx) |
| --- | --- | --- | --- |
| One wallet, 100 calls | 0.0001 | 0 | ~10 XLM |
| 100 wallets, one balance passed between them | 0.0001 | 0 | ~10 XLM, plus 100 transfers |
| 100 wallets, each pre-funded | 0.01 | 0 | ~10 XLM, plus account reserves (recoverable) |

Token price barely matters. At $0.01, $1 or $100 per token, the token cost of
a flood stays at or below $1, and the attacker gets all of it back. The
network fee (single-digit dollars at typical XLM prices) is the only real
cost.

Raising `MinProposalBalance` alone does not fix this. A flood still needs only
**one** threshold's worth of tokens, which can be borrowed, used and handed
back (`recycled_balance_clears_the_gate_from_many_wallets`).

Impact: `list_proposals` returns at most 20 proposals per page. 100 spam
proposals push every honest proposal at least five pages deep
(`default_config_lets_one_wallet_flood_for_free`).

## 2. Mitigation

Two controls are needed, because each one covers a gap in the other:

1. **Per-proposer cooldown (new, this change).** `set_proposal_cooldown(secs)`
   stops an address from creating a proposal until `secs` have passed since
   its previous one. It returns `ProposalCooldownActive` (49). The limit is
   inclusive: a proposal is allowed again at exactly `last + secs`. Values
   above `MAX_PROPOSAL_COOLDOWN_SECS` (30 days) are rejected with
   `InvalidProposalCooldown` (50). The setter needs ILN-contract auth, like
   the other governance parameters, and emits `parameter_updated` with name
   `proposal_cooldown`. `get_next_proposal_allowed_at(proposer)` tells a
   front end when an address can propose again.
   - The last-proposal time is stored even while the cooldown is `0`, so
     enabling it applies at once to addresses that just proposed.
   - A failed creation does not start the cooldown.
   - On its own this limits **one wallet** to one proposal per window. It does
     not stop the multi-wallet strategy, because fresh addresses are free.
2. **Forfeitable deposit (existing, #814).** Each proposal escrows
   `MinProposalDeposit`. The deposit is forfeited if the proposal is rejected,
   expires or is vetoed. Combined with the cooldown, the escrowed funds cannot
   be reused within a window, so a flood of N proposals locks
   `N × deposit` and forfeits it when the proposals fail
   (`deposit_scales_flood_cost_linearly_with_proposal_count`).

## 3. Recommended mainnet values

| Parameter | Recommended | Effect |
| --- | --- | --- |
| `ProposalCooldownSecs` | `259_200` (one voting period) | At most one active proposal per address at a time |
| `MinProposalDeposit` | Set so that `100 × deposit` is a cost the DAO considers prohibitive (for example 0.1% of supply per proposal) | Flood cost grows with N and is forfeited when the proposals fail |
| `MinProposalBalance` | Keep `> 0` (#1204); raising it is optional | Prevents dust-only proposers |

The cooldown defaults to `0` (off), as the deposit does, so already-deployed
contracts and existing integrations behave exactly as before. Enable both
through governance before mainnet launch.
