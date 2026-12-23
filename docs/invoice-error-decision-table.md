# Invoice Error Decision Table for Wallet Implementers (Issue #1326)

**Audience:** wallet, SDK and integration authors handling
`invoice_liquidity` failures.

**What this is:** one row per stable error code from
[`contracts/invoice_liquidity/src/errors.rs`](../contracts/invoice_liquidity/src/errors.rs)
(the source of truth for every number below), naming the operation that
can return it, what the user-facing meaning is, whether a retry can help,
and which read view or party resolves it. Codes link to their line in
`errors.rs`, so any row can be verified without leaving this page.

**What this is not:** it adds, renumbers or changes no error, and it does
not change wallet behavior. It is a mapping — and an inaccurate
retryability claim is the one thing that can cost a user funds or fees, so
every "retry" cell says *what must be true first*, never "just retry."

---

## How to read the table

| Class | Meaning for a wallet | Retry policy |
| --- | --- | --- |
| **Input** | The arguments were wrong or out of bounds. | Retry **only** with corrected arguments; the identical call will fail identically. |
| **Auth** | The signer is not the party that must consent (or the account cannot receive the token). | Retry **only** with the required authority / after the authority changes; never re-sign with the same signer. |
| **Wait** | An external condition (time, oracle, queue, pause, cooldown) must change first. | Do **not** blind-retry; poll the named read view and resubmit only once it reports the condition cleared. |
| **Terminal** | The invoice / claim / proposal is in a final state for this operation. | Never retry; switch to the operation that matches the current state. |
| **Operator** | Admin, governance or the token issuer must act; a wallet cannot resolve it. | Do not retry; escalate with the named party. |
| **None** | Defined in the enum but **not currently returned** by any code path. | Treat as unreachable; do not build user-facing flows on it. |

General rules that apply to every row:

1. **Classify before resubmitting.** A resubmitted transaction that fails
   again pays another fee and changes nothing.
2. **Read first.** Every "next step" below names a public read view (all
   are `Access: Anyone`); use it to confirm the condition before any
   second attempt.
3. **No operator secrets are needed** for any row: everything here is
   observable from public views, events and the error code itself.

---

## The table

Codes: `errors.rs` (1–90). Operations: `#[contractimpl]` entry points of
`contracts/invoice_liquidity/src/lib.rs`.

| Code | Error | Operation(s) that can return it | User-facing meaning | Class | Safe next step |
| --- | --- | --- | --- | --- | --- |
| 1 | [`InvoiceNotFound`](../contracts/invoice_liquidity/src/errors.rs#L6) | `get_invoice`, `fund_invoice`, `mark_paid`, `claim_default` | No invoice with that id exists. | Input | Re-read the id from the `submit_invoice` result or `list_invoices_by_submitter`; do not resubmit the same id. |
| 2 | [`AlreadyFunded`](../contracts/invoice_liquidity/src/errors.rs#L7) | `fund_invoice`, `join_fund_queue`, `update_invoice` | The invoice already reached its funded state. | Terminal | `get_invoice` → status; stop funding attempts. |
| 3 | [`AlreadyPaid`](../contracts/invoice_liquidity/src/errors.rs#L8) | `mark_paid`, `fund_invoice`, `cancel_invoice`, `dispute_invoice` | The invoice was already settled. | Terminal | `get_invoice` → status `Paid`; no further payment/funding calls. |
| 4 | [`NotFunded`](../contracts/invoice_liquidity/src/errors.rs#L9) | `mark_paid`, `claim_default`, `quote_settlement`, `transfer_lp_position` | The operation needs a funded invoice; this one is not funded. | Wait | Fund it first (`fund_invoice`) or wait for funding; re-read `get_invoice` before retrying. |
| 5 | [`Unauthorized`](../contracts/invoice_liquidity/src/errors.rs#L10) | `submit_invoice`, `fund_invoice`, `mark_paid`, `add_token`, `upgrade`, `set_fee_recipient` | The signer is not the party this operation requires. | Auth | Check the required role in the entry point's `Access:` line ([access-control-matrix.generated.md](access-control-matrix.generated.md)); re-sign with that party, never the same one. |
| 6 | [`InvalidAmount`](../contracts/invoice_liquidity/src/errors.rs#L11) | `submit_invoice`, `fund_invoice`, `mark_paid`, `quote_settlement` | Amount is non-positive or below the token's minimum (1 whole unit = `10^decimals`). | Input | Read `get_token_decimals(token)` for the floor, fix the amount, resubmit. |
| 7 | [`InvalidDiscountRate`](../contracts/invoice_liquidity/src/errors.rs#L12) | `submit_invoice`, `quote_invoice_submission`, `update_max_discount` | Rate is `0` or above the configured maximum. | Input | Correct the rate; the maximum is admin-configured via `update_max_discount` (default 5 000 bps, no public getter), so treat this error as the bound signal and resubmit once. |
| 8 | [`InvalidDueDate`](../contracts/invoice_liquidity/src/errors.rs#L13) | `submit_invoice`, `update_invoice`, `submit_invoices_batch` | Due date is not in the future (or exceeds `u32::MAX`). | Input | Pick a future due date inside the allowed horizon and resubmit. |
| 9 | [`InvoiceDefaulted`](../contracts/invoice_liquidity/src/errors.rs#L14) | `fund_invoice`, `mark_paid`, `cancel_invoice`, `claim_default` | The invoice already defaulted. | Terminal | Use the default flow (`claim_default`, `appeal_default`) instead of settlement/funding. |
| 10 | [`NothingToClaim`](../contracts/invoice_liquidity/src/errors.rs#L15) | `claim_yield`, `claim_pending_payout` | Nothing is claimable for this invoice/pair (already claimed, or never accrued/escrowed). | Terminal | Read `get_pending_payout(recipient, token)` / `get_invoice`; do not retry the claim. |
| 11 | [`NotYetDefaulted`](../contracts/invoice_liquidity/src/errors.rs#L16) | `claim_default`, `expire_invoice` | The default flow was called before default conditions were met. | Wait | Wait until default is due, re-read `get_invoice`, then retry once. |
| 12 | [`OverfundingRejected`](../contracts/invoice_liquidity/src/errors.rs#L17) | `fund_invoice` | The amount would exceed what the invoice still needs. | Input | Fund only the remaining amount (read `get_invoice`). |
| 13 | [`InvoiceExpired`](../contracts/invoice_liquidity/src/errors.rs#L18) | `fund_invoice`, `mark_paid`, `cancel_invoice`, `expire_invoice` | The invoice passed its lifecycle window. | Terminal | Use the expiry/closure path (`expire_invoice`); do not retry funding or payment. |
| 14 | [`BatchTooLarge`](../contracts/invoice_liquidity/src/errors.rs#L19) | `submit_invoices_batch`, `get_invoices_batch` | Batch (or page) size exceeds the contract maximum. | Input | Split into smaller batches / smaller pages. |
| 15 | [`AlreadyCancelled`](../contracts/invoice_liquidity/src/errors.rs#L20) | `cancel_invoice`, `mark_paid`, `fund_invoice`, `claim_default` | The invoice was already cancelled. | Terminal | `get_invoice` → status `Cancelled`; no further state changes. |
| 16 | [`AlreadyInitialized`](../contracts/invoice_liquidity/src/errors.rs#L21) | `__constructor` (and the `legacy-init`-only `initialize`) | Initialization ran twice. | Terminal | Deployment issue — do not retry; report to operators. |
| 17 | [`AlreadyAppealed`](../contracts/invoice_liquidity/src/errors.rs#L24) | `appeal_default` | An appeal is already open. | Terminal | Wait for `resolve_appeal`; read `get_invoice`. |
| 18 | [`AppealWindowClosed`](../contracts/invoice_liquidity/src/errors.rs#L26) | `appeal_default` | The appeal deadline has passed. | Terminal | No appeal is possible; follow the post-appeal resolution path. |
| 19 | [`NotDefaulted`](../contracts/invoice_liquidity/src/errors.rs#L28) | `appeal_default`, `resolve_appeal` | The action requires the `Defaulted` state; the invoice is not there. | Wait | Re-read `get_invoice`; act only once the state matches. |
| 20 | [`AlreadyInQueue`](../contracts/invoice_liquidity/src/errors.rs#L31) | `join_fund_queue` | This LP is already in the invoice's fund queue. | Terminal | Wait for `resolve_fund_queue` / `recover_fund_queue`; no re-join needed. |
| 21 | [`NotApprovedFunder`](../contracts/invoice_liquidity/src/errors.rs#L33) | `fund_invoice`, `join_fund_queue` | The priority queue selected a different LP. | Wait | Wait for queue resolution, then fund only if selected (re-read `get_invoice`). |
| 22 | [`InvoiceAppealed`](../contracts/invoice_liquidity/src/errors.rs#L35) | `fund_invoice`, `mark_paid`, `cancel_invoice`, `claim_default` | An appeal is in progress; the invoice is frozen for other actions. | Wait | Wait for the appeal outcome (`get_invoice`), then retry the matching action. |
| 23 | [`AlreadyDisputed`](../contracts/invoice_liquidity/src/errors.rs#L36) | `dispute_invoice` | A dispute is already open. | Terminal | Follow the dispute-resolution path instead. |
| 24 | [`NotDisputed`](../contracts/invoice_liquidity/src/errors.rs#L37) | `resolve_dispute`, `auto_resolve_dispute` | There is no dispute to resolve. | Terminal | Read `get_invoice`; do not retry. |
| 25 | [`InvoiceDisputed`](../contracts/invoice_liquidity/src/errors.rs#L38) | `fund_invoice`, `mark_paid`, `cancel_invoice`, `claim_default` | A dispute is active. | Wait | Wait for `resolve_dispute`; re-read `get_invoice` first. |
| 26 | [`ContractPaused`](../contracts/invoice_liquidity/src/errors.rs#L39) | `submit_invoice`, `fund_invoice`, `mark_paid`, `cancel_invoice`, `claim_pending_payout`, `claim_default`, `resolve_dispute` | The protocol is paused (incident response or maintenance). | Operator | Poll `is_paused` / `get_protocol_status`; retry only after an operator unpauses. |
| 27 | [`DueDateTooSoon`](../contracts/invoice_liquidity/src/errors.rs#L40) | `submit_invoice`, `update_invoice`, `submit_invoices_batch` | Due date is closer than the minimum lead time. | Input | Move the due date later and resubmit. |
| 28 | [`DueDateTooFar`](../contracts/invoice_liquidity/src/errors.rs#L41) | `submit_invoice`, `update_invoice`, `submit_invoices_batch` | Due date is beyond the maximum horizon. | Input | Move the due date earlier and resubmit. |
| 29 | [`SelfInvoice`](../contracts/invoice_liquidity/src/errors.rs#L42) | `submit_invoice`, `transfer_invoice` | Payer and freelancer are the same address. | Input | Use distinct addresses; fix the invoice data. |
| 30 | [`OverpaymentRejected`](../contracts/invoice_liquidity/src/errors.rs#L43) | `mark_paid`, `quote_settlement` | Payment exceeds the amount still due. | Input | Pay exactly the remaining amount (read `get_invoice` / `quote_settlement`). |
| 31 | [`PayerReputationTooLow`](../contracts/invoice_liquidity/src/errors.rs#L45) | `fund_invoice` | The payer's reputation is below the configured minimum. | Wait | Read `payer_score` vs `min_payer_reputation`; fund with a qualifying payer or wait for reputation to recover. The threshold itself is governance-set. |
| 32 | [`ArithmeticOverflow`](../contracts/invoice_liquidity/src/errors.rs#L46) | `submit_invoice`, `fund_invoice`, `mark_paid`, `claim_pending_payout` | A checked computation overflowed. | Input | Re-check amounts/ids for implausible values; do not retry unchanged. |
| 33 | [`FeeOnTransferToken`](../contracts/invoice_liquidity/src/errors.rs#L49) | `add_token` | The token takes a fee on transfer, which would break ILN accounting. | Operator | Do not approve that token; use a token that transfers the exact amount. |
| 34 | [`PayerUnverified`](../contracts/invoice_liquidity/src/errors.rs#L52) | `fund_invoice` | The identity oracle did not verify the payer while verification is required. | Wait | Verify the payer with the registered oracle (read `check_oracle_verification` / `get_oracle_status`), then retry; disabling the requirement is a governance action. |
| 35 | [`OracleDataStale`](../contracts/invoice_liquidity/src/errors.rs#L55) | `fund_invoice`, `get_verified_price`, `get_twap_price` | Oracle data is older than `max_oracle_age_ledgers` — or dated ahead of the current ledger, which is treated as stale. | Wait | Wait for a fresh reading; check `get_oracle_status` / `get_oracle_health`. A future-dated timestamp means a buggy or dishonest oracle — investigate, do not accommodate. |
| 36 | [`AmountTooSmall`](../contracts/invoice_liquidity/src/errors.rs#L57) | **none** — no code path returns it (the enum entry and a value-only test exist) | Reserved code for a below-minimum invoice. | None | Do not build a flow on it; the amount floor is enforced as `InvalidAmount` (code 6). |
| 37 | [`Reentrancy`](../contracts/invoice_liquidity/src/errors.rs#L59) | `claim_pending_payout`, `fund_invoice`, `cancel_invoice`, `mark_paid`, `claim_default`, `resolve_dispute` | Another invocation of the contract was already in flight. | Wait | Transient: state is unchanged; retry once after the in-flight call finishes. |
| 38 | [`RateLimited`](../contracts/invoice_liquidity/src/errors.rs#L61) | `add_token`, `update_fee_rate`, `set_admin`, `upgrade`, `correct_token_decimals` (any rate-limited entry point) | The per-function cooldown has not elapsed. | Wait | Wait out the cooldown; admins can read `get_recent_admin_actions`. Never immediate-retry. |
| 39 | [`QueueNotMature`](../contracts/invoice_liquidity/src/errors.rs#L66) | `resolve_fund_queue` | The queue's maturity delay has not elapsed. | Wait | Wait for the delay (see `get_fund_queue_ttl_margins`), then resolve once. |
| 40 | [`IncompatibleInterfaceVersion`](../contracts/invoice_liquidity/src/errors.rs#L69) | `register_oracle`, `register_token_oracle`, `set_distribution_contract` | A cross-contract dependency reports an incompatible interface version. | Operator | Operators must align versions; do not retry until then. |
| 41 | [`OracleCircuitOpen`](../contracts/invoice_liquidity/src/errors.rs#L74) | `fund_invoice`, `get_verified_price`, `get_oracle_price_source_health` | Every oracle for this feed is circuit-tripped or absent. | Operator | Read `get_oracle_status` / `is_oracle_circuit_tripped`; follow [oracle-recovery-decision-table.md](oracle-recovery-decision-table.md) — never treat tripped data as verified. |
| 42 | [`NoPriceSource`](../contracts/invoice_liquidity/src/errors.rs#L77) | `get_verified_price`, `get_price_provenance` | No price source is registered, or none responded. | Operator | Register/repair a source (admin); read `get_oracle_price_source_health` for per-source status. |
| 43 | [`AllPriceSourcesRejected`](../contracts/invoice_liquidity/src/errors.rs#L81) | `get_verified_price`, `get_price_provenance` | Every source deviated beyond the threshold; no price survived. | Operator | Diagnose per source with `get_oracle_price_source_health`; do not pick a source by hand. |
| 44 | [`MaxInvoiceAmountExceeded`](../contracts/invoice_liquidity/src/errors.rs#L84) | `submit_invoice`, `submit_invoices_batch`, `quote_invoice_submission` | The invoice exceeds the governance per-invoice cap. | Input | Lower the amount; the cap itself is governance-set (`max_invoice_amount`). |
| 45 | [`GlobalVolumeCapExceeded`](../contracts/invoice_liquidity/src/errors.rs#L87) | `fund_invoice` | Funding would push the token past the staged-rollout volume cap. | Operator | Wait for cap headroom or a governance change; do not retry unchanged. |
| 46 | [`InvalidTwapWindow`](../contracts/invoice_liquidity/src/errors.rs#L90) | `set_twap_window` | Requested TWAP window is outside the governance-bounded range. | Input | Read `get_twap_window`, set a value inside the allowed range (admin). |
| 47 | [`QueueFull`](../contracts/invoice_liquidity/src/errors.rs#L93) | `join_fund_queue` | The queue is at `MAX_FUND_QUEUE_LEN` and this LP's score does not clear the tie-score margin. | Wait | Wait for queue resolution/recovery; joining again will not help until then. |
| 48 | [`QueueNotStalled`](../contracts/invoice_liquidity/src/errors.rs#L96) | `recover_fund_queue` | Nothing to recover yet (no stalled resolution, grace not elapsed). | Wait | Wait for the grace period (`get_fund_queue_ttl_margins`), then retry once. |
| 49 | [`PriceQuorumNotMet`](../contracts/invoice_liquidity/src/errors.rs#L99) | **none** — no code path returns it | Reserved code for a price-source quorum shortfall. | None | Do not build a flow on it; quorum failures surface as codes 42/43. |
| 50 | [`MultisigAlreadyConfigured`](../contracts/invoice_liquidity/src/errors.rs#L103) | `initialize_multisig_admin` | The multisig signer set was already bootstrapped. | Terminal | Read `get_multisig_admin`; no retry. |
| 51 | [`InvalidMultisigConfig`](../contracts/invoice_liquidity/src/errors.rs#L105) | `initialize_multisig_admin`, `propose_rotate_signer`, `execute_proposal` | Signer set / threshold combination is invalid. | Input | Correct the configuration (admin) and resubmit once. |
| 52 | [`MultisigNotConfigured`](../contracts/invoice_liquidity/src/errors.rs#L107) | `propose_*`, `sign_proposal`, `execute_proposal`, `finalize_signer_rotation`, `cancel_signer_rotation` | Multisig administration was never bootstrapped. | Operator | Operators must run `initialize_multisig_admin` first; read `get_multisig_admin`. |
| 53 | [`NotAuthorizedSigner`](../contracts/invoice_liquidity/src/errors.rs#L109) | `sign_proposal`, `execute_proposal`, `propose_*`, `finalize_signer_rotation`, `cancel_signer_rotation` | The caller is not in the multisig signer set. | Auth | Check the signer set via `get_multisig_admin`; re-sign with a current signer. |
| 54 | [`DuplicateProposal`](../contracts/invoice_liquidity/src/errors.rs#L111) | `propose_pause`, `propose_unpause`, `propose_remove_token`, `propose_set_fee_rate`, `propose_set_max_discount`, `propose_update_multisig`, `propose_rotate_signer` | An identical pending proposal already exists. | Terminal | Find it with `get_multisig_proposal`; sign/execute that one instead. |
| 55 | [`ProposalNotFound`](../contracts/invoice_liquidity/src/errors.rs#L113) | `sign_proposal`, `execute_proposal` | No proposal with that id. | Input | Re-read the id from the `propose_*` result. |
| 56 | [`ProposalAlreadyExecuted`](../contracts/invoice_liquidity/src/errors.rs#L115) | `sign_proposal`, `execute_proposal` | The proposal already ran. | Terminal | No retry; read `get_multisig_proposal`. |
| 57 | [`ProposalExpired`](../contracts/invoice_liquidity/src/errors.rs#L117) | `sign_proposal`, `execute_proposal` | The proposal passed its expiry. | Terminal | Create a new proposal; the old id is dead. |
| 58 | [`AlreadySigned`](../contracts/invoice_liquidity/src/errors.rs#L119) | `sign_proposal` | This signer already approved. | Terminal | Nothing to do; wait for the threshold (`get_multisig_proposal`). |
| 59 | [`ThresholdNotReached`](../contracts/invoice_liquidity/src/errors.rs#L121) | `execute_proposal` | Not enough approvals yet. | Wait | Collect approvals, then execute once the threshold is met. |
| 60 | [`RotationAlreadyPending`](../contracts/invoice_liquidity/src/errors.rs#L123) | `propose_rotate_signer` | A signer rotation is already scheduled. | Terminal | Read `get_pending_signer_rotation`. |
| 61 | [`RotationNotFound`](../contracts/invoice_liquidity/src/errors.rs#L125) | `finalize_signer_rotation`, `cancel_signer_rotation` | No rotation is scheduled. | Input | Read `get_pending_signer_rotation` before acting. |
| 62 | [`RotationTimelockNotExpired`](../contracts/invoice_liquidity/src/errors.rs#L127) | `finalize_signer_rotation` | The rotation timelock has not elapsed. | Wait | Wait until the ETA in `get_pending_signer_rotation`, then finalize once. |
| 63 | [`InsufficientTwapObservations`](../contracts/invoice_liquidity/src/errors.rs#L129) | **none exported** — raised only by `oracle_registry::get_twap_aware_price`, which is not an entry point today | Too few TWAP observations for a strict read. | None | Not reachable through the exported API; `get_twap_price` reports `None` instead. Do not build UX on this code. |
| 64 | [`QueueIndexOutOfBounds`](../contracts/invoice_liquidity/src/errors.rs#L131) | `resolve_fund_queue` | Internal queue invariant violated (should be unreachable). | Operator | Report to operators with the invoice id; do not retry. |
| 65 | [`FunderIndexOutOfBounds`](../contracts/invoice_liquidity/src/errors.rs#L133) | `fund_invoice`, `mark_paid`, `resolve_dispute`, `get_funder_yield_breakdown` | Internal funder-list invariant violated (should be unreachable). | Operator | Report to operators; do not retry. |
| 66 | [`InvalidDecayRate`](../contracts/invoice_liquidity/src/errors.rs#L135) | `update_config` | `decay_rate_bps` outside its governance bound. | Input | Correct the parameter (admin) and resubmit once. |
| 67 | [`InvalidRepThreshold`](../contracts/invoice_liquidity/src/errors.rs#L137) | `update_config` | `high_rep_threshold` outside its bound. | Input | Correct the parameter (admin) and resubmit once. |
| 68 | [`TokenDecimalsUnavailable`](../contracts/invoice_liquidity/src/errors.rs#L141) | `add_token`, `correct_token_decimals` | The token does not answer `decimals()`, so its precision cannot be verified. | Operator | Use a SAC / SEP-41 token; not retryable against the same token. |
| 69 | [`InvalidTokenDecimals`](../contracts/invoice_liquidity/src/errors.rs#L144) | `add_token`, `correct_token_decimals` | Declared decimals exceed `MAX_TOKEN_DECIMALS` or differ from the token's own `decimals()`. | Input | Read `audit_token_decimals(token)` and pass the on-chain value (admin). |
| 70 | [`TokenDecimalsNotConfigured`](../contracts/invoice_liquidity/src/errors.rs#L147) | `submit_invoice`, `update_invoice`, `submit_invoices_batch`, `quote_invoice_submission` | An approved token has no registered decimals (legacy state), so the amount floor cannot be computed. | Operator | Re-register the precision or run `migrate` (per the variant's doc); check `get_token_decimals(token)` first. |
| 71 | [`AccountFrozen`](../contracts/invoice_liquidity/src/errors.rs#L150) | `claim_pending_payout` (recipient), `fund_invoice` (funder/freelancer), `mark_paid` (payer), `add_token` (admin) | The account's trustline/balance for this token is deauthorized (frozen) or missing. | Auth | **Issuer** must re-authorize the account; escrowed amounts stay reserved and claimable afterwards — see [token-deauthorization-incident-playbook.md](token-deauthorization-incident-playbook.md). Do not retry before re-authorization. |
| 72 | [`TokenAuthorizationUnavailable`](../contracts/invoice_liquidity/src/errors.rs#L153) | `claim_pending_payout`, `fund_invoice`, `mark_paid`, `add_token` | The token does not expose the SAC `authorized()` interface, so freezes cannot be detected. | Operator | Not retryable: the token is unsuitable for this flow; operators must act (e.g. `remove_token`) with the issuer. |
| 73 | [`InsufficientContractBalance`](../contracts/invoice_liquidity/src/errors.rs#L156) | `claim_pending_payout`, `mark_paid`, `cancel_invoice`, `fund_invoice` | The contract's unreserved balance cannot cover the payout (typically after an issuer clawback). | Operator | Restore the shortfall to the contract, then retry once; escrowed records remain intact meanwhile. |
| 74 | [`ScoreBelowTieMargin`](../contracts/invoice_liquidity/src/errors.rs#L164) | **none** — no code path returns it | Reserved code for a queue-join score below the tie-score margin. | None | Do not build a flow on it. |
| 75 | [`QueueStateArchived`](../contracts/invoice_liquidity/src/errors.rs#L171) | `resolve_fund_queue` | The queue record is missing/archived; the contract fails closed rather than skipping the maturity delay. | Operator | Report to operators (TTL/archival issue); do not retry. |
| 76 | [`TooManyPriceSources`](../contracts/invoice_liquidity/src/errors.rs#L176) | `add_price_source` | The feed already has `MAX_PRICE_SOURCES_PER_FEED` sources. | Input | Remove a source first (admin), then add; read `get_price_sources`. |
| 77 | [`OracleTimestampRegression`](../contracts/invoice_liquidity/src/errors.rs#L182) | `fund_invoice` | An oracle returned a data timestamp older than the last recorded one (replayed/rolled-back data). | Operator | Investigate the oracle; do not retry expecting a different result. |
| 78 | [`OracleDuplicateUpdate`](../contracts/invoice_liquidity/src/errors.rs#L188) | `fund_invoice` | An oracle repeated the same timestamp past the allowed consecutive-duplicate limit (stalled feeder). | Operator | Investigate/replace the feeder; see [oracle-recovery-decision-table.md](oracle-recovery-decision-table.md). |
| 79 | [`TooManyIdentityOracles`](../contracts/invoice_liquidity/src/errors.rs#L194) | `add_identity_oracle` | The feed's identity-oracle list is full. | Input | Remove one first (admin); read `get_identity_oracles`. |
| 80 | [`InvalidIdentityQuorum`](../contracts/invoice_liquidity/src/errors.rs#L199) | `set_identity_quorum` | Quorum is `0`, or larger than the registered identity-oracle list. | Input | Read `get_identity_quorum` / `get_identity_oracles`, set a value in range. |
| 81 | [`TooManyFeeTiers`](../contracts/invoice_liquidity/src/errors.rs#L204) | `update_fee_tiers` | The tier list exceeds `MAX_FEE_TIERS`. | Input | Shorten the list; read `get_fee_tiers` first. |
| 82 | [`UpgradeRemovesTtlFields`](../contracts/invoice_liquidity/src/errors.rs#L209) | `upgrade` | Sampled state has TTLs below the pre-upgrade safety threshold. | Operator | Operators refresh TTLs, then retry the upgrade; not a user-facing condition. |
| 83 | [`RollbackUnsafe`](../contracts/invoice_liquidity/src/errors.rs#L213) | `rehearse_rollback` | Storage layout makes rolling the WASM back unsafe. | Operator | Operators repair the flagged entries first; never attempt the rollback as-is. |
| 84 | [`InvalidFeeRate`](../contracts/invoice_liquidity/src/errors.rs#L216) | `update_fee_rate`, `update_fee_tiers`, `propose_set_fee_rate`, `execute_proposal` | A protocol fee rate exceeds `MAX_PROTOCOL_FEE_BPS`. | Input | Use a rate within the bound (admin/governance); see [custody-and-payout-matrix.md](custody-and-payout-matrix.md) F-01. |
| 85 | [`IncompatibleCursorVersion`](../contracts/invoice_liquidity/src/errors.rs#L219) | `list_invoices_by_lp_cursor` | The pagination cursor's `version` does not match `LP_INVOICE_CURSOR_VERSION`. | Input | Upgrade the cursor handling to the current version (SDK update); do not retry with the old cursor. |
| 86 | [`StaleCursor`](../contracts/invoice_liquidity/src/errors.rs#L224) | `list_invoices_by_lp_cursor` | The cursor points at an invoice no longer in the LP's list (e.g. transferred away) — no safe resume point. | Input | Restart pagination with `cursor = None`. |
| 87 | [`NotAFunder`](../contracts/invoice_liquidity/src/errors.rs#L227) | `get_funder_yield_breakdown` | The address never appears in this invoice's funder list. | Input | Verify the address against `get_invoice`'s funder list. |
| 88 | [`InitializationInconsistent`](../contracts/invoice_liquidity/src/errors.rs#L230) | `__constructor` (and the `legacy-init`-only `initialize`) | Initialization left authority or bootstrap-token state incomplete, and rolled the whole call back. | Operator | Deployment/configuration issue — report to operators; do not retry. |
| 89 | [`InvalidFeeRecipient`](../contracts/invoice_liquidity/src/errors.rs#L232) | `set_fee_recipient` | The fee recipient would be the contract itself. | Input | Choose a different address (admin). |
| 90 | [`TransferToCurrentFreelancer`](../contracts/invoice_liquidity/src/errors.rs#L235) | `transfer_invoice` | A no-op transfer to the invoice's current freelancer. | Input | Pass a different freelancer address; no event or index change occurs. |

---

## Codes with no current producer

Codes **36**, **49**, **74** are declared in `errors.rs` but are not
returned by any code path in the crate today (a value-only construction
exists for 36 in
[`tests_error_cases.rs:605`](../contracts/invoice_liquidity/src/tests_error_cases.rs#L605)).
Code **63** is raised only by `oracle_registry::get_twap_aware_price`,
which has no `#[contractimpl]` wrapper, so no exported entry point
returns it. They are listed here for enum completeness — a wallet should
still map them to an "unexpected contract error" state rather than crash,
but must not present them as a condition the user can act on.

## Retryability in one sentence per class

- **Input / Auth:** retrying the identical call is guaranteed to fail
  again; only a changed payload or a different signer can succeed.
- **Wait:** the condition is visible in a read view — poll that view, and
  submit at most once after it clears.
- **Terminal:** the state machine has moved past this operation; retrying
  is not just wasteful but wrong.
- **Operator:** the fix is off-wallet (admin, governance or token
  issuer); surface it as "action required" rather than an error loop.
- **None:** unreachable today; treat as a contract bug report if it ever
  appears.

## Representative sources and tests

| Claim | Where to verify |
| --- | --- |
| Every code and variant name above | [`contracts/invoice_liquidity/src/errors.rs`](../contracts/invoice_liquidity/src/errors.rs) (source of truth; the table links each row to its line) |
| Entry points named in the table | [`docs/access-control-matrix.generated.md`](access-control-matrix.generated.md) (generated from the `#[contractimpl]` blocks) and the entry point's `Access:` doc line |
| Codes 1–49 exercised end to end | [`tests_error_cases.rs`](../contracts/invoice_liquidity/src/tests_error_cases.rs) — e.g. `InvoiceNotFound` `:104`, `InvalidAmount` `:168`, `InvalidDueDate` `:201`, `BatchTooLarge` `:284`, `OracleDataStale` `:599` |
| Codes 71/72/73 (token authorization & escrow) | [`tests_token_safety.rs`](../contracts/invoice_liquidity/src/tests_token_safety.rs) `:597`–`:611`, `:748`, `:770` |
| Code 37 (`Reentrancy`) | [`tests_reentrancy_guard.rs`](../contracts/invoice_liquidity/src/tests_reentrancy_guard.rs) |
| Code 38 (`RateLimited`) | [`tests_access_control.rs`](../contracts/invoice_liquidity/src/tests_access_control.rs) `:338` onward |
| Codes 85/86 (cursor pagination) | [`tests_lp_invoice_cursor_pagination.rs`](../contracts/invoice_liquidity/src/tests_lp_invoice_cursor_pagination.rs) |
| Code 84 (`InvalidFeeRate`) | [`tests_custody_accounting.rs`](../contracts/invoice_liquidity/src/tests_custody_accounting.rs) `:422` onward |
| Generated ABI / function+error list | [`docs/contract-abi.md`](contract-abi.md) — regenerate from source with `npx --yes tsx scripts/gen-abi.ts`; if a generated or hand-maintained reference (e.g. [error-codes.md](error-codes.md)) disagrees with `errors.rs`, **`errors.rs` wins** |
| Entry-point doc gate | `python3 scripts/check-contract-public-docs.py` (repository root) |

Scope reminder: this table maps existing invoice errors to operations,
meanings, retryability and next steps for wallet implementers. It adds no
error code, renumbers none, and changes no wallet or contract behavior.
No step requires operator or signer secrets.
