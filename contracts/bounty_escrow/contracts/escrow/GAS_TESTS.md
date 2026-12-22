# Gas Cost Profiling Report — Bounty Escrow Contract

> **Issue:** #600 – Add Comprehensive Gas/Cost Profiling for Critical Flows  
> **Branch:** `perf/gas-cost-profiling-critical-flows`  
> **Contract version:** v1  
> **Soroban SDK:** 21.7.7  
> **soroban-env-host:** 21.2.1  

---

## Overview

This report documents Soroban computation budget usage (CPU instructions and memory bytes) for every
critical user flow in the BountyEscrow contract. All measurements are taken using
`env.budget().reset_unlimited()` immediately before the call under test, so only the operation
itself is counted — setup cost is excluded.

Numbers are **deterministic per binary build** and safe to version-control.

---

## How to Reproduce

The profiler tests are `#[ignore]`, so the default test run skips them. Pass
`--ignored` to run them:

```bash
# Re-run the full profiling suite (prints all Markdown tables)
cargo test -p bounty-escrow gas_profile -- --ignored --nocapture --test-threads=1

# Run just the consolidated summary table
cargo test -p bounty-escrow gas_profile_scaling_summary -- --ignored --nocapture

# Run a specific flow
cargo test -p bounty-escrow gas_profile_lock   -- --ignored --nocapture
cargo test -p bounty-escrow gas_profile_refund -- --ignored --nocapture
cargo test -p bounty-escrow gas_profile_batch  -- --ignored --nocapture
```

---

## Soroban Budget Primer

| Meter | What it counts |
|---|---|
| `cpu_instruction_count` | Abstract CPU cost units (not real clock cycles). Capped at ~100 billion per transaction on mainnet. |
| `memory_bytes_count` | Heap bytes allocated during the call. Capped at ~40 MB per transaction. |

A Soroban **fee** is calculated from CPU instructions via a price-per-instruction rate set by
validators. Memory bytes contribute a smaller fee component. Both meters are hard limits — a
transaction that exceeds either is immediately rejected.

---

## Per-Operation Costs

> Numbers below were measured by the profiler with the command in *How to Reproduce*.

| Operation | CPU Instructions | Mem Bytes | Notes |
|---|---|---|---|
| `init` | 115246 | 10359 | One-time per contract deployment |
| `lock_funds` | 756439 | 105677 | Single bounty, amount=1000 |
| `release_funds` | 751231 | 101993 | Full release to contributor |
| `partial_release` (400/1000) | 582533 | 81188 | First tranche |
| `partial_release` (400/400) | 749103 | 104839 | Final tranche — closes escrow |
| `refund` (after deadline) | 842381 | 121815 | Standard path |
| `refund` (admin-approved full) | 868725 | 126091 | Before deadline, admin pre-approved |
| `refund` (admin-approved partial) | 755210 | 108482 | 400 of 1000 refunded |
| `approve_refund` | 252784 | 37117 | Admin approval write |
| `set_paused` (all=true) | 167996 | 23512 | Pause lock + release + refund |
| `set_paused` (all=false) | 193370 | 27709 | Full unpause |
| `authorize_claim` | 258437 | 42544 | Admin sets up claim window |
| `claim` | 885249 | 127468 | Beneficiary executes |
| `cancel_pending_claim` | 152310 | 25908 | Admin cancels before expiry |
| `set_whitelist` (add) | 157070 | 21709 | Exempts address from rate limit |
| `get_escrow_info` | 106561 | 14626 | View — 1 escrow |
| `get_aggregate_stats` (10) | 251718 | 27210 | Iterates 10 escrows |
| `query_escrows_by_status` (10) | 351099 | 37510 | Filtered paginated query |
| `get_refund_eligibility` | 184227 | 27768 | View — checks deadline + approval |

A `lock_funds` call on the 10th bounty (index length 9) costs 1024821 CPU and 146890 memory
bytes. The first `lock_funds` on an empty index costs 756439 CPU and 105677 memory bytes.

---

## Batch Lock Scaling

> `batch_lock_funds` — single whitelisted depositor, amount=100 each, `MAX_BATCH_SIZE = 20`

| Batch size n | Total CPU | Total Mem | CPU / item | Mem / item |
|---|---|---|---|---|
| 1 | 717978 | 101165 | 717978 | 101165 |
| 5 | 2568653 | 346409 | 513730 | 69281 |
| 10 | 5204254 | 731819 | 520425 | 73181 |
| 20 | 11448967 | 1769289 | 572448 | 88464 |

## Batch Release Scaling

> `batch_release_funds` — amount=1000 each, `MAX_BATCH_SIZE = 20`

| Batch size n | Total CPU | Total Mem | CPU / item | Mem / item |
|---|---|---|---|---|
| 1 | 864905 | 121963 | 864905 | 121963 |
| 5 | 3320869 | 452683 | 664173 | 90536 |
| 10 | 6733319 | 1007998 | 673331 | 100799 |
| 20 | 15454645 | 2599278 | 772732 | 129963 |

**Note:** Each `lock_funds` appends to both `EscrowIndex` (all bounties) and
`DepositorIndex(address)`. As these grow, read-modify-write cost increases linearly. This is not a
concern at typical workloads (<10k bounties per instance) but should be monitored.

---

## Pricing Guidance for Product & Ops

Soroban transaction fees consist of:

1. **Resource fee** = `cpu_instructions × price_per_instruction + mem_bytes × price_per_byte`  
2. **Inclusion fee** = base fee bid to validators (separate from resource)

At Stellar mainnet rates (~0.000001 XLM per 10k CPU instructions, indicative), typical operation
costs are in the **sub-cent** range. Use the CPU instruction counts above with the current
[fee schedule](https://developers.stellar.org/docs/networks/resource-limits-fees) to compute exact
XLM costs.

Key takeaways for UX planning:

- **Single lock/release/refund** — negligible fee, suitable for individual user actions.
- **Batch operations (n=20)** — roughly 20× single-op cost. Still cheap in absolute XLM terms,
  but worth surfacing to users as "batch transactions may have higher fees."
- **Admin operations** (pause, approve_refund, set_claim_window) — minimal cost; no user-facing fee concerns.
- **View functions** (get_escrow_info, get_aggregate_stats) — zero on-chain fee when called
  off-chain via simulation; factor in call frequency for RPC cost budgeting.

---

## Notes on Test Methodology

- `env.mock_all_auths()` is used so auth cost is not double-counted.
- The depositor is **whitelisted** (`set_whitelist(&depositor, &true)`) before profiling so
  anti-abuse storage reads/writes don't inflate the numbers for the core flows.
- To profile including anti-abuse overhead: remove the `set_whitelist` call in `Setup::new()` and
  set `update_anti_abuse_config` cooldown to 0.
- `env.budget().reset_unlimited()` between setup and measurement ensures only the target operation
  is captured.

---

## Versioning

Re-run and update this report whenever:

- A new function is added or an existing function's storage access pattern changes.
- The Soroban SDK or env-host version is bumped.
- Batch size limits (`MAX_BATCH_SIZE`) are changed.

Commit the updated report together with the code change using the prefix `perf:`.

---

## Fixture Stability & Reproducibility

### Determinism Guarantees

All gas measurements in this suite are **deterministic per binary build**:

- `Env::default()` always starts from ledger sequence 0, timestamp 0, empty storage
- `Address::generate(&env)` produces deterministic addresses for a given call sequence
- `register_contract(None, ...)` produces deterministic contract IDs
- `env.budget().reset_unlimited()` resets counters to zero before measurement
- `env.budget()` meters accumulate deterministically for fixed inputs

**Result:** Running `cargo test gas_profile -- --ignored --nocapture` twice on the same
binary prints **identical** CPU and memory numbers every time.

### What Changes the Numbers

| Trigger | Effect |
|---------|--------|
| Soroban SDK version bump | Internal cost accounting may change |
| Rust compiler version change | Different WASM codegen may change instruction count |
| Contract code changes | Adding storage writes, events, or computation changes cost |
| `MAX_BATCH_SIZE` change | Affects batch scaling curves |

### What Does NOT Change the Numbers

- Re-running the same test binary (100% deterministic)
- Different OS / architecture (Soroban host is platform-independent)
- Parallel vs. sequential execution (each `Env` is isolated)
- Wall-clock time, machine load, etc. (no real-time dependency)

### Fixture Hardening

The test suite includes dedicated fixture hardening tests in `test_gas_budget.rs` that
verify the stability properties above. See `FIXTURE_HARDENING.md` for the full
regression surface documentation.