# Program Escrow Error Codes

Canonical typed errors for `contracts/program-escrow` live in
[`src/errors.rs`](./src/errors.rs) as `ContractError` (`#[contracterror]`).

Deployable entrypoints must surface failures via `Result<_, ContractError>` or
`panic_with_error!(&env, &ContractError::…)` — never bare `unwrap()` / `panic!`
(opaque host traps). Test-only modules under `#[cfg(test)]` remain exempt.

## Ranges

| Range | Domain |
| --- | --- |
| 1–99 | General (auth, validation, state; includes `IdempotencyKeyInvalid = 21`) |
| 100–199 | Program management |
| 200–299 | Fund operations |
| 300–399 | Payouts |
| 400–499 | Schedules |
| 500–599 | Claims |
| 600–699 | Disputes |
| 700–799 | Fees |
| 800–899 | Circuit breaker |
| 900–999 | Threshold monitoring |
| 1000–1099 | Batch recovery |
| 1100–1199 | Token allowlist |
| 1200–1299 | Role rotation / FoT routing |
| 1300–1399 | Dynamic pricing / oracle |

## Stability

Error discriminants are stable across minor releases. New variants may be added;
existing codes are not renumbered without a major version bump. Messages in
`ContractError::message()` stay generic (no addresses or amounts).

## CI gate

`scripts/check-program-escrow-no-traps.py` fails when a new `.unwrap()` or
`panic!` appears in deployable `src/lib.rs`. Validate the gate locally:

```bash
python3 scripts/check-program-escrow-no-traps.py
python3 scripts/check-program-escrow-no-traps.py \
  --fixture scripts/tests/fixtures/program_escrow_unwrap_trap.rs \
  --expect-fail
```

## Validation precedence

Pinned by `src/test_deterministic_error_ordering.rs` and
`src/test_error_discrimination.rs`. Higher rows run first; when two guards are
violated at once, the higher-precedence error wins.

| Rank | Guard | Error | Entrypoints |
| --- | --- | --- | --- |
| 1 | Reentrancy | panic `Reentrancy detected` | `batch_lock`, `batch_release`, `batch_payout*`, `single_payout*`, `trigger_program_releases*` |
| 2 | Contract/program initialized | `ProgramInitFailed` (100); claim helpers still panic with `"Program not initialized"` | `lock_program_funds*`, admin/config, payouts, schedules, claims |
| 3 | Program lifecycle (Draft) | `ProgramNotActive` (107) | `batch_payout*`, `single_payout*`, `batch_lock`, `batch_release`, `create_program_release_schedule`, `release_program_schedule_manual`, delegate operations |
| 4 | Read-only mode | `InvalidState` (14) | `lock_program_funds_v2`, `single_payout_v2`, `batch_lock`, `batch_release` |
| 5 | Paused / maintenance | `Paused` (3); `BatchError::FundsPaused` (407) | `lock_program_funds*`, `batch_lock`, `batch_release`, `batch_payout*`, `single_payout*`, `create_pending_claim`, `execute_claim`, `cancel_claim` |
| 6 | Open dispute | `DisputeAlreadyOpen` (600) | `single_payout*`, `batch_payout*` |
| 7 | Circuit breaker | `CircuitBreakerOpen` (800) | `single_payout*`, `batch_payout*` |
| 8 | Authorization | `Unauthorized` (1), or a host auth trap | payouts, schedules, delegates, admin/config |
| 9 | Input validation | `InvalidAmount` (2), `InvalidBatchSize` (302), `BatchError::InvalidBatchSizeProgram` (403), `BatchError::DuplicateProgramId` (402) | `lock_program_funds*`, payouts, schedules, batch APIs, fee config |
| 10 | Business logic | `SpendLimitExceeded` (904), `InsufficientBalance` (10), fee errors | `single_payout*`, `batch_payout*`, claims, schedule release |

Notes:

- Maintenance mode blocks lock operations through the same `check_paused`
  path as `lock_paused`, so it returns `Paused` (3).
- Batch payout length mismatch is rejected as `InvalidAmount` (2) by the input
  validation guard; empty batches use `InvalidBatchSize` (302).
- Claim helpers under `src/claim_period.rs` still surface their internal errors
  as legacy panic strings (`"Claim not found"`, `"Claim expired"`,
  `"ClaimAlreadyProcessed"`); the typed `Paused` check in `lib.rs` runs before
  those helpers.
