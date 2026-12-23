// ============================================================================
// Tests for Multi-Token Balance Invariants (Issue #960)
//
// Covers:
//   INV-1  Per-Escrow Sanity
//   INV-2  Aggregate-to-Ledger
//   INV-4  Refund Consistency
//   INV-5  Index Completeness
//   Property-style fund conservation tests
// ============================================================================

use crate::{
    multitoken_invariants::{
        check_all_invariants, check_anon_escrow_sanity, check_anon_refund_consistency,
        check_escrow_sanity, check_refund_consistency, count_orphaned_index_entries,
        get_contract_token_balance, sum_active_escrow_balances, InvariantReport,
    },
    AnonymousEscrow, BountyEscrowContract, BountyEscrowContractClient, DataKey, Escrow,
    EscrowStatus, RefundMode, RefundRecord,
};
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    token, vec, Address, BytesN, Env, Vec,
};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

struct TestEnv {
    env: Env,
    contract_id: Address,
    admin: Address,
    token_id: Address,
}

impl TestEnv {
    fn setup() -> Self {
        let env = Env::default();
        env.mock_all_auths();

        let admin = Address::generate(&env);
        let token_id = env.register_stellar_asset_contract(admin.clone());
        let contract_id = env.register_contract(None, BountyEscrowContract);

        let client = BountyEscrowContractClient::new(&env, &contract_id);
        client.init(&admin, &token_id);

        TestEnv {
            env,
            contract_id,
            admin,
            token_id,
        }
    }

    fn client(&self) -> BountyEscrowContractClient<'_> {
        BountyEscrowContractClient::new(&self.env, &self.contract_id)
    }

    /// Run a closure inside the contract context (storage reads require it).
    fn with_contract<R>(&self, f: impl FnOnce() -> R) -> R {
        self.env.as_contract(&self.contract_id, f)
    }

    /// Mint `amount` tokens to `to`.
    fn mint(&self, to: &Address, amount: i128) {
        token::StellarAssetClient::new(&self.env, &self.token_id).mint(to, &amount);
    }

    /// Advance ledger timestamp by `delta` seconds.
    fn advance_time(&self, delta: u64) {
        let now = self.env.ledger().timestamp();
        self.env.ledger().set_timestamp(now + delta);
    }

    /// Return actual contract token balance.
    fn contract_balance(&self) -> i128 {
        self.with_contract(|| get_contract_token_balance(&self.env))
    }

    /// Return sum of all active escrow remaining amounts.
    fn sum_remaining(&self) -> i128 {
        self.with_contract(|| sum_active_escrow_balances(&self.env))
    }

    /// Run `check_all_invariants` inside the contract context.
    fn check_invariants(&self) -> InvariantReport {
        self.with_contract(|| check_all_invariants(&self.env))
    }

    fn orphan_count(&self) -> u32 {
        self.with_contract(|| count_orphaned_index_entries(&self.env))
    }

    /// Deadline safely in the future.
    fn future_deadline(&self) -> u64 {
        self.env.ledger().timestamp() + 86_400
    }

    /// Read an escrow record from contract storage.
    fn read_escrow(&self, bounty_id: u64) -> Escrow {
        self.with_contract(|| {
            self.env
                .storage()
                .persistent()
                .get(&DataKey::Escrow(bounty_id))
                .unwrap()
        })
    }

    /// Read an anonymous escrow record from contract storage.
    fn read_anon_escrow(&self, bounty_id: u64) -> AnonymousEscrow {
        self.with_contract(|| {
            self.env
                .storage()
                .persistent()
                .get(&DataKey::EscrowAnon(bounty_id))
                .unwrap()
        })
    }

    /// Write an escrow record directly to storage (used to simulate corruption).
    fn tamper_escrow(&self, bounty_id: u64, escrow: &Escrow) {
        self.with_contract(|| {
            self.env
                .storage()
                .persistent()
                .set(&DataKey::Escrow(bounty_id), escrow);
        });
    }

    /// Write an anonymous escrow record directly to storage.
    fn tamper_anon_escrow(&self, bounty_id: u64, anon: &AnonymousEscrow) {
        self.with_contract(|| {
            self.env
                .storage()
                .persistent()
                .set(&DataKey::EscrowAnon(bounty_id), anon);
        });
    }

    /// Append a bounty id to the global escrow index.
    fn append_index_entry(&self, bounty_id: u64) {
        self.with_contract(|| {
            let mut index: Vec<u64> = self
                .env
                .storage()
                .persistent()
                .get(&DataKey::EscrowIndex)
                .unwrap_or(Vec::new(&self.env));
            index.push_back(bounty_id);
            self.env
                .storage()
                .persistent()
                .set(&DataKey::EscrowIndex, &index);
        });
    }

    /// Disable the InvOff guard so we can write bad state manually in tests.
    fn disable_invariant_guard(&self) {
        self.with_contract(|| {
            self.env
                .storage()
                .instance()
                .set(&soroban_sdk::Symbol::new(&self.env, "InvOff"), &true);
        });
    }
}

fn make_escrow(
    env: &Env,
    depositor: Address,
    amount: i128,
    remaining_amount: i128,
    status: EscrowStatus,
    deadline: u64,
    refund_history: Vec<RefundRecord>,
) -> Escrow {
    Escrow {
        depositor,
        amount,
        remaining_amount,
        status,
        deadline,
        refund_history,
        archived: false,
        archived_at: None,
    }
}

fn make_anon(
    env: &Env,
    commitment: BytesN<32>,
    amount: i128,
    remaining_amount: i128,
    status: EscrowStatus,
    deadline: u64,
    refund_history: Vec<RefundRecord>,
) -> AnonymousEscrow {
    AnonymousEscrow {
        depositor_commitment: commitment,
        amount,
        remaining_amount,
        status,
        deadline,
        refund_history,
        archived: false,
        archived_at: None,
    }
}

fn record(recipient: &Address, amount: i128, mode: RefundMode) -> RefundRecord {
    RefundRecord {
        amount,
        recipient: recipient.clone(),
        timestamp: 0,
        mode,
    }
}

// ============================================================
// INV-1: Per-Escrow Sanity â€” check_escrow_sanity
// ============================================================

#[test]
fn test_inv1_valid_locked_escrow_passes() {
    let env = Env::default();
    let escrow = make_escrow(
        &env,
        Address::generate(&env),
        1_000,
        1_000,
        EscrowStatus::Locked,
        999,
        vec![&env],
    );
    assert!(check_escrow_sanity(&escrow));
}

#[test]
fn test_inv1_negative_amount_fails() {
    let env = Env::default();
    let escrow = make_escrow(
        &env,
        Address::generate(&env),
        -1,
        0,
        EscrowStatus::Locked,
        999,
        vec![&env],
    );
    assert!(!check_escrow_sanity(&escrow));
}

#[test]
fn test_inv1_remaining_exceeds_amount_fails() {
    let env = Env::default();
    let escrow = make_escrow(
        &env,
        Address::generate(&env),
        500,
        501,
        EscrowStatus::Locked,
        999,
        vec![&env],
    );
    assert!(!check_escrow_sanity(&escrow));
}

#[test]
fn test_inv1_released_with_nonzero_remaining_fails() {
    let env = Env::default();
    let escrow = make_escrow(
        &env,
        Address::generate(&env),
        1_000,
        1,
        EscrowStatus::Released,
        999,
        vec![&env],
    );
    assert!(!check_escrow_sanity(&escrow));
}

#[test]
fn test_inv1_refunded_with_nonzero_remaining_fails() {
    let env = Env::default();
    let escrow = make_escrow(
        &env,
        Address::generate(&env),
        1_000,
        500,
        EscrowStatus::Refunded,
        999,
        vec![&env],
    );
    assert!(!check_escrow_sanity(&escrow));
}

#[test]
fn test_inv1_released_with_zero_remaining_passes() {
    let env = Env::default();
    let escrow = make_escrow(
        &env,
        Address::generate(&env),
        1_000,
        0,
        EscrowStatus::Released,
        9_999_999,
        vec![&env],
    );
    assert!(check_escrow_sanity(&escrow));
}

#[test]
fn test_inv1_refunded_with_zero_remaining_passes() {
    let env = Env::default();
    let escrow = make_escrow(
        &env,
        Address::generate(&env),
        1_000,
        0,
        EscrowStatus::Refunded,
        9_999_999,
        vec![&env],
    );
    assert!(check_escrow_sanity(&escrow));
}

#[test]
fn test_inv1_partially_refunded_with_partial_remaining_passes() {
    let env = Env::default();
    let escrow = make_escrow(
        &env,
        Address::generate(&env),
        1_000,
        400,
        EscrowStatus::PartiallyRefunded,
        9_999_999,
        vec![&env],
    );
    assert!(check_escrow_sanity(&escrow));
}

// --- Anonymous escrow INV-1 ---

#[test]
fn test_inv1_anon_valid_passes() {
    let env = Env::default();
    let anon = make_anon(
        &env,
        BytesN::from_array(&env, &[0u8; 32]),
        1_000,
        1_000,
        EscrowStatus::Locked,
        9_999_999,
        vec![&env],
    );
    assert!(check_anon_escrow_sanity(&anon));
}

#[test]
fn test_inv1_anon_negative_amount_fails() {
    let env = Env::default();
    let anon = make_anon(
        &env,
        BytesN::from_array(&env, &[0u8; 32]),
        -100,
        0,
        EscrowStatus::Locked,
        9_999_999,
        vec![&env],
    );
    assert!(!check_anon_escrow_sanity(&anon));
}

#[test]
fn test_inv1_anon_released_nonzero_remaining_fails() {
    let env = Env::default();
    let anon = make_anon(
        &env,
        BytesN::from_array(&env, &[0u8; 32]),
        1_000,
        100,
        EscrowStatus::Released,
        9_999_999,
        vec![&env],
    );
    assert!(!check_anon_escrow_sanity(&anon));
}

#[test]
fn test_inv1_anon_refunded_nonzero_remaining_fails() {
    let env = Env::default();
    let anon = make_anon(
        &env,
        BytesN::from_array(&env, &[0u8; 32]),
        1_000,
        1,
        EscrowStatus::Refunded,
        9_999_999,
        vec![&env],
    );
    assert!(!check_anon_escrow_sanity(&anon));
}

#[test]
fn test_inv1_report_flags_tampered_escrow() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);
    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());

    t.disable_invariant_guard();
    let mut escrow = t.read_escrow(1);
    escrow.remaining_amount = 2_000; // exceeds original amount
    t.tamper_escrow(1, &escrow);

    let report = t.check_invariants();
    assert!(!report.healthy);
    assert_eq!(report.per_escrow_failures, 1);
}

// ============================================================
// INV-2: Aggregate-to-Ledger
// ============================================================

#[test]
fn test_inv2_single_lock_invariant_holds() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 5_000);

    t.client()
        .lock_funds(&depositor, &1u64, &5_000, &t.future_deadline());

    assert_eq!(t.sum_remaining(), t.contract_balance());
}

#[test]
fn test_inv2_multiple_locks_invariant_holds() {
    let t = TestEnv::setup();

    for i in 1u64..=5 {
        let depositor = Address::generate(&t.env);
        t.mint(&depositor, 1_000);
        t.client()
            .lock_funds(&depositor, &i, &1_000, &t.future_deadline());
    }

    assert_eq!(t.sum_remaining(), t.contract_balance());
    assert_eq!(t.contract_balance(), 5_000);
}

#[test]
fn test_inv2_lock_then_release_invariant_holds() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    let contributor = Address::generate(&t.env);
    t.mint(&depositor, 3_000);

    t.client()
        .lock_funds(&depositor, &1u64, &3_000, &t.future_deadline());
    t.client().release_funds(&1u64, &contributor);

    // After release the escrow is no longer active; sum should be 0.
    assert_eq!(t.sum_remaining(), 0);
    assert_eq!(t.contract_balance(), 0);
    assert_eq!(t.sum_remaining(), t.contract_balance());
}

#[test]
fn test_inv2_lock_then_refund_invariant_holds() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 4_000);

    let deadline = t.env.ledger().timestamp() + 100;
    t.client()
        .lock_funds(&depositor, &1u64, &4_000, &deadline);

    // Advance past deadline so refund is eligible.
    t.advance_time(200);

    t.client().refund(&1u64);

    assert_eq!(t.sum_remaining(), 0);
    assert_eq!(t.contract_balance(), 0);
    assert_eq!(t.sum_remaining(), t.contract_balance());
}

#[test]
fn test_inv2_lock_then_partial_refund_invariant_holds() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    let recipient = Address::generate(&t.env);
    t.mint(&depositor, 4_000);

    t.client()
        .lock_funds(&depositor, &1u64, &4_000, &t.future_deadline());
    t.client()
        .approve_refund(&1u64, &1_500, &recipient, &RefundMode::Partial);
    t.client().refund(&1u64);

    assert_eq!(t.sum_remaining(), 2_500);
    assert_eq!(t.contract_balance(), 2_500);
    assert!(t.check_invariants().healthy);
}

#[test]
fn test_inv2_anonymous_lock_and_refund_invariant_holds() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    let resolver = Address::generate(&t.env);
    let recipient = Address::generate(&t.env);
    let commitment = BytesN::from_array(&t.env, &[7u8; 32]);
    t.mint(&depositor, 2_000);
    t.client().set_anonymous_resolver(&Some(resolver));

    let deadline = t.env.ledger().timestamp() + 10;
    t.client()
        .lock_funds_anonymous(&depositor, &commitment, &1u64, &2_000, &deadline);

    assert_eq!(t.sum_remaining(), 2_000);
    assert_eq!(t.contract_balance(), 2_000);
    assert!(t.check_invariants().healthy);

    t.advance_time(20);
    t.client().refund_resolved(&1u64, &recipient);

    assert_eq!(t.sum_remaining(), 0);
    assert_eq!(t.contract_balance(), 0);
    assert!(t.check_invariants().healthy);
}

#[test]
fn test_inv2_partial_release_invariant_holds() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    let contributor = Address::generate(&t.env);
    t.mint(&depositor, 6_000);

    t.client()
        .lock_funds(&depositor, &1u64, &6_000, &t.future_deadline());
    t.client().partial_release(&1u64, &contributor, &2_000);

    assert_eq!(t.sum_remaining(), t.contract_balance());
    assert_eq!(t.contract_balance(), 4_000);
}

#[test]
fn test_inv2_multiple_partial_releases_invariant_holds() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    let contributor = Address::generate(&t.env);
    t.mint(&depositor, 9_000);

    t.client()
        .lock_funds(&depositor, &1u64, &9_000, &t.future_deadline());

    for _ in 0..3 {
        t.client().partial_release(&1u64, &contributor, &1_000);
        assert_eq!(t.sum_remaining(), t.contract_balance());
    }
}

#[test]
fn test_inv2_all_released_contract_empty() {
    let t = TestEnv::setup();

    for i in 1u64..=3 {
        let depositor = Address::generate(&t.env);
        let contributor = Address::generate(&t.env);
        t.mint(&depositor, 1_000);

        t.client()
            .lock_funds(&depositor, &i, &1_000, &t.future_deadline());
        t.client().release_funds(&i, &contributor);
    }

    assert_eq!(t.sum_remaining(), 0);
    assert_eq!(t.contract_balance(), 0);
}

#[test]
fn test_inv2_mixed_active_and_released_escrows() {
    let t = TestEnv::setup();
    let contributor = Address::generate(&t.env);

    // Lock three escrows.
    for i in 1u64..=3 {
        let depositor = Address::generate(&t.env);
        t.mint(&depositor, 1_000);
        t.client()
            .lock_funds(&depositor, &i, &1_000, &t.future_deadline());
    }

    // Release only the first.
    t.client().release_funds(&1u64, &contributor);

    // Sum of active (2 + 3) should match balance (2_000).
    assert_eq!(t.sum_remaining(), 2_000);
    assert_eq!(t.contract_balance(), 2_000);
    assert_eq!(t.sum_remaining(), t.contract_balance());
}

#[test]
fn test_inv2_batch_lock_invariant_holds() {
    use crate::LockFundsItem;

    let t = TestEnv::setup();
    let deadline = t.future_deadline();
    let mut items = Vec::new(&t.env);

    for i in 1u64..=5 {
        let depositor = Address::generate(&t.env);
        t.mint(&depositor, 500);
        items.push_back(LockFundsItem {
            bounty_id: i,
            depositor,
            amount: 500,
            deadline,
        });
    }

    t.client().batch_lock_funds(&items);

    assert_eq!(t.sum_remaining(), t.contract_balance());
    assert_eq!(t.contract_balance(), 2_500);
}

#[test]
fn test_inv2_batch_release_invariant_holds() {
    use crate::{LockFundsItem, ReleaseFundsItem};

    let t = TestEnv::setup();
    let deadline = t.future_deadline();
    let mut lock_items = Vec::new(&t.env);

    for i in 1u64..=3 {
        let depositor = Address::generate(&t.env);
        t.mint(&depositor, 1_000);
        lock_items.push_back(LockFundsItem {
            bounty_id: i,
            depositor,
            amount: 1_000,
            deadline,
        });
    }
    t.client().batch_lock_funds(&lock_items);

    for i in 1u64..=3 {
    }

    let contributor = Address::generate(&t.env);
    let mut release_items = Vec::new(&t.env);
    for i in 1u64..=3 {
        release_items.push_back(ReleaseFundsItem {
            bounty_id: i,
            contributor: contributor.clone(),
        });
    }
    t.client().batch_release_funds(&release_items);

    assert_eq!(t.sum_remaining(), 0);
    assert_eq!(t.contract_balance(), 0);
}

#[test]
fn test_inv2_tampered_balance_detected_by_invariant() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);

    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());

    // Manually write a corrupt escrow with inflated remaining_amount.
    t.disable_invariant_guard();
    let mut escrow = t.read_escrow(1);
    escrow.remaining_amount = 9_999; // doesn't match actual token balance
    t.tamper_escrow(1, &escrow);

    // INV-2 should now detect the mismatch.
    let report = t.check_invariants();
    assert!(!report.healthy);
    assert_ne!(report.sum_remaining, report.token_balance);
}

// ============================================================
// INV-4: Refund Consistency
// ============================================================

#[test]
fn test_inv4_no_refund_history_is_consistent() {
    let env = Env::default();
    let escrow = make_escrow(
        &env,
        Address::generate(&env),
        1_000,
        1_000,
        EscrowStatus::Locked,
        999,
        vec![&env],
    );
    assert!(check_refund_consistency(&escrow));
}

#[test]
fn test_inv4_refund_history_equals_consumed_passes() {
    let env = Env::default();
    let depositor = Address::generate(&env);
    let mut history = Vec::new(&env);
    history.push_back(record(&depositor, 300, RefundMode::Partial));
    let escrow = make_escrow(
        &env,
        depositor,
        1_000,
        700, // consumed = 300
        EscrowStatus::PartiallyRefunded,
        9_999_999,
        history,
    );
    assert!(check_refund_consistency(&escrow));
}

#[test]
fn test_inv4_refund_history_less_than_consumed_passes() {
    // Partial consumed via release (not refund), so history < consumed.
    let env = Env::default();
    let depositor = Address::generate(&env);
    let mut history = Vec::new(&env);
    history.push_back(record(&depositor, 100, RefundMode::Partial));
    let escrow = make_escrow(
        &env,
        depositor,
        1_000,
        500, // consumed = 500, refunded = 100 < 500
        EscrowStatus::PartiallyRefunded,
        9_999_999,
        history,
    );
    assert!(check_refund_consistency(&escrow));
}

#[test]
fn test_inv4_refund_history_exceeds_consumed_fails() {
    let env = Env::default();
    let depositor = Address::generate(&env);
    let mut history = Vec::new(&env);
    history.push_back(record(&depositor, 800, RefundMode::Full));
    let escrow = make_escrow(
        &env,
        depositor,
        1_000,
        700, // consumed = 300, but history says 800
        EscrowStatus::PartiallyRefunded,
        9_999_999,
        history,
    );
    assert!(!check_refund_consistency(&escrow));
}

#[test]
fn test_inv4_negative_refund_record_fails() {
    let env = Env::default();
    let depositor = Address::generate(&env);
    let mut history = Vec::new(&env);
    history.push_back(record(&depositor, -50, RefundMode::Partial));
    let escrow = make_escrow(
        &env,
        depositor,
        1_000,
        1_000,
        EscrowStatus::Locked,
        9_999_999,
        history,
    );
    assert!(!check_refund_consistency(&escrow));
}

#[test]
fn test_inv4_multiple_partial_refunds_consistent() {
    let env = Env::default();
    let depositor = Address::generate(&env);
    let mut history = Vec::new(&env);
    for _ in 0..3 {
        history.push_back(record(&depositor, 100, RefundMode::Partial));
    }
    // total refunded = 300, consumed = 400, remaining = 600
    let escrow = make_escrow(
        &env,
        depositor,
        1_000,
        600,
        EscrowStatus::PartiallyRefunded,
        9_999_999,
        history,
    );
    assert!(check_refund_consistency(&escrow));
}

#[test]
fn test_inv4_refund_after_deadline_consistent() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 2_000);

    let deadline = t.env.ledger().timestamp() + 50;
    t.client()
        .lock_funds(&depositor, &1u64, &2_000, &deadline);
    t.advance_time(100);
    t.client().refund(&1u64);

    let escrow = t.read_escrow(1);

    assert!(check_refund_consistency(&escrow));
    assert_eq!(escrow.refund_history.len(), 1);
    assert_eq!(escrow.refund_history.get(0).unwrap().amount, 2_000);
}

#[test]
fn test_inv4_anon_no_refund_history_consistent() {
    let env = Env::default();
    let anon = make_anon(
        &env,
        BytesN::from_array(&env, &[1u8; 32]),
        500,
        500,
        EscrowStatus::Locked,
        9_999_999,
        vec![&env],
    );
    assert!(check_anon_refund_consistency(&anon));
}

#[test]
fn test_inv4_anon_refund_exceeds_consumed_fails() {
    let env = Env::default();
    let addr = Address::generate(&env);
    let mut history = Vec::new(&env);
    history.push_back(record(&addr, 999, RefundMode::Full));
    let anon = make_anon(
        &env,
        BytesN::from_array(&env, &[1u8; 32]),
        500,
        400, // consumed = 100, history = 999
        EscrowStatus::PartiallyRefunded,
        9_999_999,
        history,
    );
    assert!(!check_anon_refund_consistency(&anon));
}

#[test]
fn test_inv4_report_flags_tampered_anonymous_refund_history() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    let recipient = Address::generate(&t.env);
    let commitment = BytesN::from_array(&t.env, &[3u8; 32]);
    t.mint(&depositor, 1_000);
    t.client()
        .lock_funds_anonymous(&depositor, &commitment, &1u64, &1_000, &t.future_deadline());

    t.disable_invariant_guard();
    let mut anon = t.read_anon_escrow(1);
    anon.remaining_amount = 900; // consumed = 100
    let mut history = Vec::new(&t.env);
    history.push_back(record(&recipient, 500, RefundMode::Partial));
    anon.refund_history = history;
    anon.status = EscrowStatus::PartiallyRefunded;
    t.tamper_anon_escrow(1, &anon);

    let report = t.check_invariants();
    assert!(!report.healthy);
    assert!(report.refund_inconsistencies > 0);
}

// ============================================================
// INV-5: Index Completeness
// ============================================================

#[test]
fn test_inv5_no_orphans_after_normal_flow() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);

    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());

    assert_eq!(t.orphan_count(), 0);
}

#[test]
fn test_inv5_no_orphans_multiple_escrows() {
    let t = TestEnv::setup();
    for i in 1u64..=5 {
        let depositor = Address::generate(&t.env);
        t.mint(&depositor, 500);
        t.client()
            .lock_funds(&depositor, &i, &500, &t.future_deadline());
    }
    assert_eq!(t.orphan_count(), 0);
}

#[test]
fn test_inv5_tampered_index_detects_orphan() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);

    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());

    // Manually inject a ghost entry into the index.
    t.append_index_entry(9_999u64); // no escrow record exists for this id

    assert_eq!(t.orphan_count(), 1);
}

#[test]
fn test_inv5_report_flags_orphan() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);
    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());

    t.append_index_entry(8_888u64);

    let report = t.check_invariants();
    assert!(!report.healthy);
    assert_eq!(report.orphaned_index_entries, 1);
}

// ============================================================
// check_all_invariants â€” full report
// ============================================================

#[test]
fn test_check_all_invariants_healthy_after_lock() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);

    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());

    let report = t.check_invariants();
    assert!(report.healthy);
    assert_eq!(report.per_escrow_failures, 0);
    assert_eq!(report.orphaned_index_entries, 0);
    assert_eq!(report.refund_inconsistencies, 0);
    assert_eq!(report.sum_remaining, report.token_balance);
}

#[test]
fn test_check_all_invariants_healthy_after_release() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    let contributor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);

    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());
    t.client().release_funds(&1u64, &contributor);

    let report = t.check_invariants();
    assert!(report.healthy);
    assert_eq!(report.sum_remaining, 0);
    assert_eq!(report.token_balance, 0);
}

#[test]
fn test_check_all_invariants_detects_tampered_remaining_amount() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);
    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());

    t.disable_invariant_guard();
    let mut escrow = t.read_escrow(1);
    escrow.remaining_amount += 1; // tamper with stored balance
    t.tamper_escrow(1, &escrow);

    let report = t.check_invariants();
    assert!(!report.healthy);
    assert_ne!(report.sum_remaining, report.token_balance);
    assert!(!report.violations.is_empty());
}

#[test]
fn test_check_all_invariants_reports_inv2_violation() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);
    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());

    t.disable_invariant_guard();
    let mut escrow = t.read_escrow(1);
    escrow.remaining_amount = 5_000; // inflate artificially
    t.tamper_escrow(1, &escrow);

    let report = t.check_invariants();
    assert!(!report.healthy);
    assert_ne!(report.sum_remaining, report.token_balance);
}

#[test]
fn test_check_all_invariants_reports_inv4_violation() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 1_000);
    t.client()
        .lock_funds(&depositor, &1u64, &1_000, &t.future_deadline());

    t.disable_invariant_guard();

    // Write an escrow with an inconsistent refund history.
    let mut history = Vec::new(&t.env);
    history.push_back(record(&depositor, 999, RefundMode::Full));
    let bad_escrow = make_escrow(
        &t.env,
        depositor,
        1_000,
        900, // consumed = 100, but history claims 999
        EscrowStatus::PartiallyRefunded,
        9_999_999,
        history,
    );
    t.tamper_escrow(1, &bad_escrow);

    let report = t.check_invariants();
    assert!(!report.healthy);
    assert!(report.refund_inconsistencies > 0);
}

// ============================================================
// Property-style tests
// ============================================================

#[test]
fn test_property_fund_conservation_after_mixed_operations() {
    let t = TestEnv::setup();
    let contributor = Address::generate(&t.env);

    // Lock five escrows.
    for i in 1u64..=5 {
        let depositor = Address::generate(&t.env);
        t.mint(&depositor, 1_000);
        t.client()
            .lock_funds(&depositor, &i, &1_000, &t.future_deadline());
    }

    // Release two.
    t.client().release_funds(&1u64, &contributor);
    t.client().release_funds(&2u64, &contributor);

    // Partial release one.
    t.client().partial_release(&3u64, &contributor, &400);

    // Refund one (deadline must pass first).
    let depositor6 = Address::generate(&t.env);
    t.mint(&depositor6, 1_000);
    let short_deadline = t.env.ledger().timestamp() + 10;
    t.client()
        .lock_funds(&depositor6, &6u64, &1_000, &short_deadline);
    t.advance_time(20);
    t.client().refund(&6u64);

    // After all operations, invariant must hold.
    assert_eq!(t.sum_remaining(), t.contract_balance());
    let report = t.check_invariants();
    assert!(report.healthy);
}

#[test]
fn test_property_no_fund_creation() {
    let t = TestEnv::setup();
    let initial = t.contract_balance();
    assert_eq!(initial, 0);

    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 3_000);
    t.client()
        .lock_funds(&depositor, &1u64, &3_000, &t.future_deadline());

    // Contract balance can only increase by the deposited amount.
    assert_eq!(t.contract_balance(), 3_000);
    assert!(t.contract_balance() <= 3_000);
}

#[test]
fn test_property_no_fund_destruction() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    let contributor = Address::generate(&t.env);
    t.mint(&depositor, 5_000);

    t.client()
        .lock_funds(&depositor, &1u64, &5_000, &t.future_deadline());

    let before_release = t.contract_balance();
    t.client().partial_release(&1u64, &contributor, &1_000);
    let after_release = t.contract_balance();

    // Balance must decrease by exactly the payout amount.
    assert_eq!(before_release - after_release, 1_000);
    assert_eq!(t.sum_remaining(), t.contract_balance());
}

#[test]
fn test_property_refund_history_bounded() {
    let t = TestEnv::setup();
    let depositor = Address::generate(&t.env);
    t.mint(&depositor, 3_000);

    let deadline = t.env.ledger().timestamp() + 10;
    t.client()
        .lock_funds(&depositor, &1u64, &3_000, &deadline);
    t.advance_time(20);
    t.client().refund(&1u64);

    let escrow = t.read_escrow(1);

    assert!(check_refund_consistency(&escrow));

    let total_refunded: i128 = escrow.refund_history.iter().map(|r| r.amount).sum();
    let consumed = escrow.amount - escrow.remaining_amount;
    assert!(total_refunded <= consumed);
}

#[test]
fn test_property_invariants_hold_after_every_lock_step() {
    let t = TestEnv::setup();

    for i in 1u64..=10 {
        let depositor = Address::generate(&t.env);
        t.mint(&depositor, 500);
        t.client()
            .lock_funds(&depositor, &i, &500, &t.future_deadline());

        // Assert INV-2 after each individual lock.
        assert_eq!(
            t.sum_remaining(),
            t.contract_balance(),
            "INV-2 failed after locking bounty {}",
            i
        );
    }
}
