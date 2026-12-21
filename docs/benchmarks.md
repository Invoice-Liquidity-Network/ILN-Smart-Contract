# Smart Contract Benchmarks

*Date:* 2026-05-30 (invoice_liquidity), 2026-07-25 (iln_governance)

These values are baseline metrics for core contract execution: CPU instructions and memory bytes consumed via Soroban's cost meter (`env.budget()`). CI compares each run against the contract's `benchmarks/baseline.json` and emits a **warning** (not a failure) when either metric regresses by more than 10%.

## Baseline Execution Results

### `contracts/invoice_liquidity`

| Function       | CPU Instructions | Memory (bytes) |
| -------------- | ---------------- | -------------- |
| submit_invoice |           859421 |          26485 |
| fund_invoice   |          1041920 |          38190 |
| mark_paid      |           948123 |          35480 |

#### `cancel_invoice` / `expire_invoice` queue-cleanup envelope (Issue #1440)

`cancel_invoice` and `expire_invoice` now remove an invoice's fund-queue keys
(`FundQueue`, `QueueResolution`, `FundQueueOpenedAt`) inline. Measured by
`tests_fund_queue_cleanup::benchmark_cancel_invoice_with_and_without_queue`:

| Scenario                           | CPU Instructions | Memory (bytes) |
| ---------------------------------- | ---------------- | -------------- |
| cancel_invoice (no queue state)    |           364690 |         136998 |
| cancel_invoice (2 LPs, resolved)   |           418547 |         144919 |

Cleanup adds ~15% CPU / ~6% memory, and only when queue state exists (an
absent key costs one `has` read). The test asserts the documented envelope:
**queue cleanup must cost at most +50% CPU and memory over a plain cancel**.
`expire_invoice` uses the same helper and has the same incremental cost.

### `contracts/iln_governance`

| Function        | CPU Instructions | Memory (bytes) |
| ---------------- | ---------------- | -------------- |
| create_proposal  |            220773 |          33354 |
| cast_vote        |            252321 |          41057 |
| delegate_votes   |            182897 |          28102 |

## Re-Running Locally

```bash
cd contracts/invoice_liquidity   # or contracts/iln_governance
cargo test --target x86_64-unknown-linux-gnu benchmark -- --nocapture
```

Each benchmark test prints machine-readable lines:

```
BENCHMARK submit_invoice cpu=859421 mem=26485
```

## CI Regression Check

```bash
bash scripts/check_benchmark_regression.sh                   # checks every contract listed below
bash scripts/check_benchmark_regression.sh contracts/iln_governance:contracts/iln_governance/benchmarks/baseline.json  # checks one
```

The script always exits 0. Regressions above the threshold are reported as `::warning::` annotations in GitHub Actions. It checks `contracts/invoice_liquidity` and `contracts/iln_governance` by default.

## Updating Baselines

After an intentional optimisation or contract change:

1. Run the benchmark suite locally with `--nocapture`.
2. Update `contracts/<contract>/benchmarks/baseline.json`.
3. Update the table in this document.
