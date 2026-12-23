# Program Escrow Storage Layout

This document defines the definitive storage layout for the `program-escrow` contract. All state mutations and future upgrades must preserve compatibility with this layout or include explicit data migration logic.

## Storage Schema Version: 2

Circuit breaker storage uses its own marker: `CIRCUIT_BREAKER_SCHEMA_VERSION_V2 = 2`.

Below are all storage keys utilized by the contract.

| Key | Variant/Constant | Tier | Type | Notes |
|-----|-----------------|------|------|-------|
| `DataKey::Admin` | `Admin` | Instance | `Address` | Set once at init |
| `DataKey::PauseFlags` | `PauseFlags` | Instance | `PauseFlags` | Granular pause per-operation |
| `DataKey::MaintenanceMode` | `MaintenanceMode` | Instance | `bool` | Set to `false` by `initialize_contract`; blocks lock mutations |
| `DataKey::ReadOnlyMode` | `ReadOnlyMode` | Instance | `bool` | Set to `false` by `initialize_contract`; prevents writes during indexer backfills |
| `DataKey::RateLimitConfig` | `RateLimitConfig` | Instance | `RateLimitConfig` | |
| `DataKey::ClaimWindow` | `ClaimWindow` | Instance | `u64` | |
| `DataKey::Program(String)` | `Program(program_id)` | Instance | `ProgramData` | Per-program configuration and state |
| `DataKey::MultisigConfig(String)` | `MultisigConfig(program_id)` | Persistent | `MultisigConfig` | |
| `DataKey::ReleaseSchedule(String, u64)` | `ReleaseSchedule(program_id, schedule_id)` | Persistent | `ProgramReleaseSchedule` | |
| `DataKey::ReleaseHistory(String)` | `ReleaseHistory(program_id)` | Instance | `Vec<ProgramReleaseHistory>` | |
| `DataKey::PendingClaim(String, u64)` | `PendingClaim(program_id, schedule_id)` | Persistent | `ClaimRecord` | |
| `DataKey::ProgramDependencies(String)` | `ProgramDependencies(program_id)` | Instance | `Vec<String>` | |
| `DataKey::DependencyStatus(String)` | `DependencyStatus(program_id)` | Instance | `DependencyStatus` | |
| `PROGRAM_DATA` | (Symbol) | Instance | `ProgramData` | Legacy single-program key |
| `RECEIPT_ID` | (Symbol) | Instance | `u64` | Monotone receipt counter |
| `SCHEDULES` | (Symbol) | Instance | `Vec<ProgramReleaseSchedule>` | Release schedules list |
| `RELEASE_HISTORY` | (Symbol) | Instance | `Vec<ProgramReleaseHistory>`| Release history list |
| `NEXT_SCHEDULE_ID` | (Symbol) | Instance | `u64` | Next schedule id counter |
| `PROGRAM_INDEX` | (Symbol) | Instance | `Vec<String>` | Program index list |
| `AUTH_KEY_INDEX` | (Symbol) | Instance | `Vec<Address>` | Auth key index |
| `FEE_CONFIG` | (Symbol) | Instance | `FeeConfig` | Fee configuration |
| `PROGRAM_REGISTRY` | (Symbol) | Instance | `Vec<String>` | Registry of program ids |
| `CircuitBreakerKey::ErrorLog` | `ErrorLog` | Persistent | `Vec<ErrorEntry>` | Hot circuit failure log capped at 50 entries |
| `CircuitBreakerKey::ErrorArchive(String)` | `ErrorArchive(program_id)` | Persistent | `CompactFailureArchive` | Per-program compact archive of pruned failure timestamps, error codes, and failure counts |
| `DataKey::Twa(TwaStorageKey::TwaLastLock)` | `Twa(TwaLastLock)` | Instance | `u64` | Ledger timestamp of the most recent successful lock (TWA settlement-time baseline) |
| `DataKey::Twa(TwaStorageKey::TwaBucket(i))` | `Twa(TwaBucket(i))` | Instance | `TwaBucket` | 24 hourly TWA buckets keyed by `period_id % 24`; stale periods are reset on write and skipped on read |

`TwaStorageKey` is nested inside the single `DataKey::Twa` variant so the
`DataKey` enum stays at the 50-case `ScSpecUdtUnionCaseV0` limit and existing
discriminants do not move.

## Type-Layout Fixture (CI-enforced)

`contracts/storage-layout/program-escrow.json` carries a `type_layouts` fixture that pins
the declared encoding (field order, field names and encoding types) of **every**
`#[contracttype]` type in `contracts/program-escrow/src/types.rs` — the persisted value
types listed above as well as the `DataKey` storage-key enum.

The Storage Layout Checks workflow runs `python3 scripts/verify-storage-layout-manifest.py`,
which re-parses `types.rs` and fails when:

- a `#[contracttype]` type is declared but absent from the fixture (for example a newly
  persisted type or a new storage-key enum);
- a fixture entry no longer exists in the source;
- a field is added, removed, reordered or retyped (the recorded encoding no longer matches
  the source);
- the recorded `xdr_sha256` no longer matches the serialization golden for a type that has
  one.

### Changing a persisted type

1. Bump `STORAGE_SCHEMA_VERSION` in `lib.rs` and add a migration note.
2. Regenerate the serialization goldens: `python3 contracts/scripts/gen_serialization_goldens.py`.
3. Regenerate the type-layout fixture: `python3 contracts/scripts/gen_storage_layout_types.py`.
4. Re-run `python3 scripts/verify-storage-layout-manifest.py`.

### Validation

Add an unused field to any persisted struct above (for example `ProgramData`), run
`python3 scripts/verify-storage-layout-manifest.py`, and confirm it fails with an
`encoding changed` diagnostic before reverting the field.

## Storage-Layout Self-Check

`verify_storage_layout()` is a read-only view that returns a `StorageLayoutReport`
with the following fields:

| Field | Meaning |
|-------|---------|
| `schema_version` | Value of `STORAGE_SCHEMA_VERSION` (currently `2`) |
| `admin_set` | `DataKey::Admin` is present and readable as an `Address` |
| `pause_flags_set` | `DataKey::PauseFlags` is present and readable as `PauseFlags` |
| `maintenance_mode_set` | `DataKey::MaintenanceMode` is present and readable as `bool` |
| `read_only_mode_set` | `DataKey::ReadOnlyMode` is present and readable as `bool` |

`initialize_contract` writes all four instance keys before returning, so a freshly
initialized contract reports all four flags as `true`. Legacy deployments that
predate the `ReadOnlyMode` key report `read_only_mode_set == false`; the key is
lazy in the read path (a missing `ReadOnlyMode` behaves as `false`). Operators and
upgrade scripts can call this view to confirm that a deployment matches the
expected layout without mutating state.

## Migration Rules
- When a type definition changes, the `STORAGE_SCHEMA_VERSION` constant within `lib.rs` MUST be incremented.
- Upgrades must provide a migration path that reads the old struct format and writes the new one, or leave old struct variants and add V2 keys.
- Deleting an `Instance` tier key can cause `verify_storage_layout` to fail.
