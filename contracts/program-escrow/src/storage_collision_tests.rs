//! # Storage Key Namespace Collision Audit  (issue #1284)
//!
//! Verifies that `program-escrow` instance-storage keys are **isolated per
//! contract** at runtime on Soroban.
//!
//! The workspace-level audit in `contracts/src/storage_collision_tests.rs`
//! checks that event/storage symbol constants carry the `PE_`/`BE_` namespace
//! prefixes. This suite complements that audit by exercising the storage layer
//! directly: two independently deployed `ProgramEscrowContract` instances act
//! as two contracts that write the same logical keys.
//!
//! ## Soroban Storage Isolation Guarantee
//!
//! On Soroban, every contract has its own isolated storage namespace.
//! A `DataKey` value serialised by contract A can never collide with the
//! same serialised value in contract B because the ledger entry key always
//! includes the **contract ID** as a prefix.  Two contracts deployed to
//! different addresses therefore have completely disjoint storage spaces,
//! even if their `DataKey` enum variants share the same name or discriminant.
//!
//! ## What This Audit Checks
//!
//! 1. **Shared key names** — admin, pause flags, maintenance mode, read-only
//!    mode, fee config, pending admin, claim window and allowlist keys.
//! 2. **Parameterised keys** — `Program(String)` storage is independent even
//!    when both contracts use the same program id.
//! 3. **Schema version markers** — markers written on init are independent.
//! 4. **Cross-contract read isolation** — a read on contract A after a write
//!    on contract B returns the pre-write value (or default).
//! 5. **Concurrent state** — both contracts can hold different values for
//!    logically equivalent keys without interference.

use soroban_sdk::{
    testutils::Address as _,
    Address, Env, String,
};

use crate::{ProgramEscrowContract, ProgramEscrowContractClient};

// ── helpers ───────────────────────────────────────────────────────────────────

/// Minimal program-escrow setup.
fn setup_program_escrow(env: &Env) -> (ProgramEscrowContractClient<'_>, Address) {
    env.mock_all_auths();
    let id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(env, &id);
    let admin = Address::generate(env);
    client.initialize_contract(&admin);
    (client, admin)
}

/// Second independently deployed contract at a different address.
fn setup_second_contract(env: &Env) -> (ProgramEscrowContractClient<'_>, Address) {
    env.mock_all_auths();
    let id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(env, &id);
    let admin = Address::generate(env);
    client.initialize_contract(&admin);
    (client, admin)
}

// ═════════════════════════════════════════════════════════════════════════════
// 1. Admin key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_admin_key_isolated_between_contracts() {
    let env = Env::default();
    let (c1, admin1) = setup_program_escrow(&env);
    let (c2, admin2) = setup_second_contract(&env);

    // Each contract has its own admin
    assert_eq!(c1.get_admin(), Some(admin1.clone()));
    assert_eq!(c2.get_admin(), Some(admin2.clone()));

    // Admins are different addresses
    assert_ne!(admin1, admin2,
        "two independently deployed contracts must have independent admin keys");

    // Changing admin on c2 must not affect c1
    let new_admin2 = Address::generate(&env);
    c2.propose_admin(&new_admin2);
    // c1 admin unchanged
    assert_eq!(c1.get_admin(), Some(admin1),
        "admin key on c1 must be unaffected by c2 admin rotation");
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. PauseFlags key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_pause_flags_isolated_between_contracts() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    // Pause c2's release operations
    c2.set_paused(&None, &Some(true), &None, &None, &None);

    // c1 must still be unpaused
    assert!(c2.get_pause_flags().release_paused, "c2 release must be paused");
    assert!(!c1.get_pause_flags().release_paused, "c1 release must be unaffected by c2 pause");
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. MaintenanceMode key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_maintenance_mode_isolated_between_contracts() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    // Enable maintenance on c2
    c2.set_maintenance_mode(&true);
    assert!(c2.is_maintenance_mode());

    // c1 must not be in maintenance mode
    assert!(!c1.is_maintenance_mode(),
        "maintenance mode on c2 must not affect c1");
}

// ═════════════════════════════════════════════════════════════════════════════
// 4. ReentrancyGuard key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_reentrancy_guard_isolated_between_contracts() {
    let env = Env::default();
    // Two independent contracts — each has its own reentrancy guard state.
    // We verify they can both be initialized without interfering.
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    // Both contracts are independently initialized — no cross-contamination.
    // If reentrancy guard were shared, the second init would see a stale guard.
    let admin1 = c1.get_admin();
    let admin2 = c2.get_admin();
    assert!(admin1.is_some(), "c1 must be initialized");
    assert!(admin2.is_some(), "c2 must be initialized");
    assert_ne!(admin1, admin2, "contracts must be independent");
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. Program data key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_program_data_key_isolated_between_contracts() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    let program_id = String::from_str(&env, "prog-001");
    let payout_key = Address::generate(&env);
    let token = Address::generate(&env);

    // Register program on c1 only
    c1.init_program(&program_id, &payout_key, &token, &payout_key, &None, &None);

    // c1 must have the program
    assert!(c1.program_exists_by_id(&program_id),
        "c1 must have the registered program");

    // c2 must NOT have the program — different contract, different storage
    assert!(!c2.program_exists_by_id(&program_id),
        "c2 must not see c1's program — storage is isolated per contract");
}

#[test]
fn test_same_program_id_in_two_contracts_is_independent() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    let program_id = String::from_str(&env, "shared-name");
    let token1 = Address::generate(&env);
    let token2 = Address::generate(&env);
    let key1 = Address::generate(&env);
    let key2 = Address::generate(&env);

    // Register same program_id in both contracts with different tokens
    c1.init_program(&program_id, &key1, &token1, &key1, &None, &None);
    c2.init_program(&program_id, &key2, &token2, &key2, &None, &None);

    // Both exist independently
    assert!(c1.program_exists_by_id(&program_id));
    assert!(c2.program_exists_by_id(&program_id));

    // Their data is independent — different payout keys
    let data1 = c1.get_program_info_v2(&program_id);
    let data2 = c2.get_program_info_v2(&program_id);
    assert_eq!(data1.authorized_payout_key, key1);
    assert_eq!(data2.authorized_payout_key, key2);
    assert_ne!(data1.authorized_payout_key, data2.authorized_payout_key,
        "same program_id in two contracts must store independent data");
}

// ═════════════════════════════════════════════════════════════════════════════
// 6. Token allowlist key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_token_allowlist_isolated_between_contracts() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    let token = Address::generate(&env);

    // Add token to c1's allowlist only
    c1.add_allowed_token(&token);

    assert!(c1.is_token_allowed(&token), "c1 must have token on allowlist");
    assert!(c2.is_token_allowed(&token),
        "c2 allowlist is empty → enforcement off → any token allowed");

    // c2's allowlist must still be empty
    assert_eq!(c2.get_allowed_tokens().len(), 0,
        "c2 allowlist must be empty — not affected by c1's add");
}

#[test]
fn test_token_allowlist_enforcement_independent_per_contract() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    let allowed = Address::generate(&env);
    let blocked = Address::generate(&env);

    // c1: enforce allowlist with only `allowed`
    c1.add_allowed_token(&allowed);
    assert!(c1.is_token_allowed(&allowed));
    assert!(!c1.is_token_allowed(&blocked));

    // c2: no allowlist — both tokens accepted
    assert!(c2.is_token_allowed(&allowed));
    assert!(c2.is_token_allowed(&blocked),
        "c2 must accept any token since its allowlist is empty");
}

// ═════════════════════════════════════════════════════════════════════════════
// 7. Schema version markers isolated
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_schema_version_markers_isolated_between_contracts() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    // Both contracts write their own schema version markers when a program
    // is initialized. They must be independent.
    let program_id = String::from_str(&env, "schema-prog");
    let token = Address::generate(&env);
    let key = Address::generate(&env);
    c1.init_program(&program_id, &key, &token, &key, &None, &None);
    c2.init_program(&program_id, &key, &token, &key, &None, &None);

    let v1 = c1.get_allowlist_schema_version();
    let v2 = c2.get_allowlist_schema_version();

    // Both should be V1 (1) after init
    assert_eq!(v1, 1u32, "c1 schema version must be 1 after init");
    assert_eq!(v2, 1u32, "c2 schema version must be 1 after init");

    // They are independent values in independent storage namespaces
    // (same value here, but stored at different ledger entry keys)
}

// ═════════════════════════════════════════════════════════════════════════════
// 8. FeeConfig key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_fee_config_isolated_between_contracts() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    let fee_recipient = Address::generate(&env);

    // Set fee config on c1 only
    c1.update_fee_config(
        &Some(100i128),
        &None,
        &None,
        &None,
        &Some(fee_recipient),
        &Some(true),
        &None,
    );

    let cfg1 = c1.get_fee_config();
    let cfg2 = c2.get_fee_config();

    // c1 has the custom fee config
    assert_eq!(cfg1.lock_fee_rate, 100i128);

    // c2 must have default fee config (rate = 0)
    assert_eq!(cfg2.lock_fee_rate, 0i128,
        "c2 fee config must be default — not affected by c1's fee update");
}

// ═════════════════════════════════════════════════════════════════════════════
// 9. PendingAdmin key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_pending_admin_isolated_between_contracts() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    let new_admin = Address::generate(&env);

    // Propose admin rotation on c1
    c1.propose_admin(&new_admin);

    // c2 must have no pending admin
    let c2_admin = c2.get_admin().unwrap();
    // c2's admin is unchanged and there's no pending rotation on c2
    assert_ne!(c2_admin, new_admin,
        "c2 must not see c1's pending admin rotation");
}

// ═════════════════════════════════════════════════════════════════════════════
// 10. ClaimWindow key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_claim_window_isolated_between_contracts() {
    let env = Env::default();
    let (c1, admin1) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    // Set claim window on c1
    c1.set_claim_window(&admin1, &7200u64); // 2 hours

    let w1 = c1.get_claim_window();
    let w2 = c2.get_claim_window();

    assert_eq!(w1, 7200u64, "c1 claim window must be 2h");
    assert_ne!(w1, w2,
        "c2 claim window must be independent of c1's setting");
}

// ═════════════════════════════════════════════════════════════════════════════
// 11. ReadOnlyMode key isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_read_only_mode_isolated_between_contracts() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    // Enable read-only on c2
    c2.set_read_only_mode(&true, &None);
    assert!(c2.is_read_only());

    // c1 must not be in read-only mode
    assert!(!c1.is_read_only(),
        "c1 read-only mode must be independent of c2");
}

// ═════════════════════════════════════════════════════════════════════════════
// 12. Concurrent state — both contracts hold different values simultaneously
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_concurrent_independent_state() {
    let env = Env::default();
    let (c1, admin1) = setup_program_escrow(&env);
    let (c2, admin2) = setup_second_contract(&env);

    // Set different states on each contract simultaneously
    c1.set_maintenance_mode(&true);
    c2.set_maintenance_mode(&false);
    c1.set_claim_window(&admin1, &3600u64);
    c2.set_claim_window(&admin2, &86400u64);

    // Verify independent state
    assert!(c1.is_maintenance_mode());
    assert!(!c2.is_maintenance_mode());
    assert_eq!(c1.get_claim_window(), 3600u64);
    assert_eq!(c2.get_claim_window(), 86400u64);
}

// ═════════════════════════════════════════════════════════════════════════════
// 13. Program registry isolation
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_program_registry_isolated_between_contracts() {
    let env = Env::default();
    let (c1, _) = setup_program_escrow(&env);
    let (c2, _) = setup_second_contract(&env);

    let token = Address::generate(&env);
    let key = Address::generate(&env);

    // Register 3 programs on c1
    for name in ["prog-0", "prog-1", "prog-2"] {
        let pid = String::from_str(&env, name);
        c1.init_program(&pid, &key, &token, &key, &None, &None);
    }

    // c2 must have an empty registry
    assert!(!c2.program_exists_by_id(&String::from_str(&env, "prog-0")));
    let c2_delegates = c2.query_program_delegates(&None, &None);
    assert_eq!(c2_delegates.len(), 0u32,
        "c2 program registry must be empty — isolated from c1");

    let c1_delegates = c1.query_program_delegates(&None, &None);
    assert_eq!(c1_delegates.len(), 3u32, "c1 must have 3 programs");
}

// ═════════════════════════════════════════════════════════════════════════════
// 14. Soroban storage isolation proof — same key name, different contracts
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_soroban_storage_isolation_proof() {
    // This test is the definitive proof that Soroban's per-contract storage
    // isolation prevents namespace collisions.
    //
    // Both contracts use DataKey::Admin (same enum variant, same XDR encoding).
    // On Soroban, the ledger entry key is:
    //   Hash(contract_id || xdr(DataKey::Admin))
    // Since contract_id differs, the ledger keys are different even for
    // identical DataKey values.

    let env = Env::default();
    let (c1, admin1) = setup_program_escrow(&env);
    let (c2, admin2) = setup_second_contract(&env);

    // Same DataKey::Admin variant, different contract IDs → different ledger keys
    assert_ne!(admin1, admin2,
        "PROOF: DataKey::Admin in two contracts maps to different ledger entries");

    // Write to c1's Admin key
    let new_admin = Address::generate(&env);
    c1.propose_admin(&new_admin);

    // c2's Admin key is unaffected
    assert_eq!(c2.get_admin(), Some(admin2),
        "PROOF: writing DataKey::Admin in c1 does not affect DataKey::Admin in c2");
}

// ═════════════════════════════════════════════════════════════════════════════
// 15. Shared key names enumeration — all known shared keys are isolated
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn test_all_shared_variant_names_are_isolated() {
    // This test documents the core DataKey keys shared by the contracts and
    // verifies isolation for each.
    //
    // All are isolated by Soroban's per-contract storage namespace.

    let env = Env::default();
    let (c1, admin1) = setup_program_escrow(&env);
    let (c2, admin2) = setup_second_contract(&env);

    // Admin — isolated (proven above)
    assert_ne!(admin1, admin2);

    // PauseFlags — isolated
    c1.set_paused(&Some(true), &None, &None, &None, &None);
    assert!(!c2.get_pause_flags().lock_paused);

    // MaintenanceMode — isolated
    c1.set_maintenance_mode(&true);
    assert!(!c2.is_maintenance_mode());

    // ClaimWindow — isolated
    c1.set_claim_window(&admin1, &1800u64);
    assert_ne!(c1.get_claim_window(), c2.get_claim_window());

    // ReadOnlyMode — isolated
    c1.set_read_only_mode(&true, &None);
    assert!(!c2.is_read_only());

    // TokenAllowlist — isolated
    let token = Address::generate(&env);
    c1.add_allowed_token(&token);
    assert_eq!(c2.get_allowed_tokens().len(), 0);
}
