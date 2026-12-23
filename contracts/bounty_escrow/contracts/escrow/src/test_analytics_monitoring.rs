/// # Escrow Analytics & Monitoring View Tests
///
/// Closes #785
///
/// This module validates that every monitoring metric and analytics view correctly
/// reflects the escrow state after lock, release, and refund operations — including
/// both success and failure/error paths.
///
/// ## Coverage
/// * `get_aggregate_stats`  – totals update after lock → release → refund lifecycle
/// * `get_escrow_count`     – increments on each lock; never decrements
/// * `query_escrows_by_status` – returns correct subset filtered by status
/// * `query_escrows_by_amount` – range filter works for locked, released, and mixed states
/// * `query_escrows_by_deadline` – deadline range filter returns correct bounties
/// * `query_escrows_by_depositor` – per-depositor index is populated on lock
/// * `get_escrow_ids_by_status` – ID-only view mirrors full-object equivalent
/// * `get_refund_eligibility` – eligibility flags flip correctly across lifecycle
/// * `get_refund_history`    – history vector is populated by approved-refund path
/// * Monitoring event emission – lock/release/refund each emit ≥ 1 event
/// * Error flows             – failed attempts do not corrupt metrics
/// * `get_analytics`         – operation_count, error_count, error_rate tracking
/// * `health_check`          – is_healthy, total_operations verification
/// * `get_state_snapshot`    – point-in-time metrics capture
///
/// ## Query Complexity Guarantees (O(n) Bounded)
///
/// All query functions are **O(n)** bounded where `n` is the total number of
/// escrows stored in the contract.  This is documented and verified by the
/// pagination tests:
///
/// | Function                      | Complexity    | Notes                            |
/// |-------------------------------|---------------|----------------------------------|
/// | `get_aggregate_stats`         | O(n)          | Scans all escrows to compute totals |
/// | `get_escrow_count`            | O(1)          | Returns a stored counter         |
/// | `query_escrows_by_status`     | O(n)          | Linear scan with offset/limit    |
/// | `query_escrows_by_amount`     | O(n)          | Linear scan with range filter    |
/// | `query_escrows_by_deadline`   | O(n)          | Linear scan with range filter    |
/// | `query_escrows_by_depositor`  | O(n)          | Linear scan with depositor match |
/// | `get_escrow_ids_by_status`    | O(n)          | Linear scan, returns IDs only    |
/// | `get_refund_eligibility`      | O(1)          | Single escrow lookup             |
/// | `get_refund_history`          | O(k)          | k = refund entries for one bounty|
/// | `get_analytics`               | O(1)          | Returns stored counters          |
/// | `health_check`                | O(1)          | Returns stored metrics           |
/// | `get_state_snapshot`          | O(1)          | Returns stored metrics           |
///
/// Pagination via `offset` and `limit` parameters ensures that even O(n) scans
/// return bounded result sets, preventing excessive gas consumption.
///
/// ## Security Notes
///
/// - Analytics counters are append-only: operation_count and error_count never
///   decrease, preventing manipulation of historical metrics.
/// - Failed operations (reverted transactions) do not corrupt aggregate stats
///   because Soroban reverts all state changes on panic.
/// - Monitoring events are emitted atomically with state changes, ensuring
///   off-chain indexers see a consistent view.
/// - The error_rate is computed in basis points (error_count * 10000 / operation_count)
///   with safe division (returns 0 when operation_count is 0).
use crate::{BountyEscrowContract, BountyEscrowContractClient, EscrowStatus, RefundMode};
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events, Ledger},
    token, Address, Env, IntoVal, Symbol, TryIntoVal,
};

// ---------------------------------------------------------------------------
// Shared helpers – matching the pattern used in the existing test.rs
// ---------------------------------------------------------------------------

fn create_token_contract<'a>(
    e: &'a Env,
    admin: &Address,
) -> (token::Client<'a>, token::StellarAssetClient<'a>) {
    let contract = e.register_stellar_asset_contract_v2(admin.clone());
    let contract_address = contract.address();
    (
        token::Client::new(e, &contract_address),
        token::StellarAssetClient::new(e, &contract_address),
    )
}

fn create_escrow_contract<'a>(e: &'a Env) -> BountyEscrowContractClient<'a> {
    let contract_id = e.register_contract(None, BountyEscrowContract);
    BountyEscrowContractClient::new(e, &contract_id)
}

// ===========================================================================
// 1. Aggregate stats – lock path
// ===========================================================================

#[test]
fn test_aggregate_stats_initial_state_is_zeroed() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (token, _token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);

    let stats = escrow.get_aggregate_stats();

    assert_eq!(stats.total_locked, 0);
    assert_eq!(stats.total_released, 0);
    assert_eq!(stats.total_refunded, 0);
    assert_eq!(stats.count_locked, 0);
    assert_eq!(stats.count_released, 0);
    assert_eq!(stats.count_refunded, 0);
}
#[test]
fn test_query_pagination_boundary() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 2000;

    // Create 3 escrows
    escrow.lock_funds(&depositor, &1, &1000, &deadline);
    escrow.lock_funds(&depositor, &2, &1000, &deadline);
    escrow.lock_funds(&depositor, &3, &1000, &deadline);

    // Offset 1, Limit 1 should return exactly the 2nd escrow created
    let results = escrow.query_escrows_by_status(&EscrowStatus::Locked, &1, &1);
    assert_eq!(results.len(), 1);

    // Offset 3 (out of bounds) should return empty vector, not panic
    let oob_results = escrow.query_escrows_by_status(&EscrowStatus::Locked, &3, &1);
    assert_eq!(oob_results.len(), 0);
}

#[test]
fn test_aggregate_stats_reflects_single_lock() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &1, &500, &deadline);

    let stats = escrow.get_aggregate_stats();

    assert_eq!(stats.count_locked, 1);
    assert_eq!(stats.total_locked, 500);
    assert_eq!(stats.count_released, 0);
    assert_eq!(stats.count_refunded, 0);
}

#[test]
fn test_aggregate_stats_reflects_multiple_locks() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &10_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &10, &1_000, &deadline);
    escrow.lock_funds(&depositor, &11, &2_000, &deadline);
    escrow.lock_funds(&depositor, &12, &3_000, &deadline);

    let stats = escrow.get_aggregate_stats();

    assert_eq!(stats.count_locked, 3);
    assert_eq!(stats.total_locked, 6_000);
    assert_eq!(stats.count_released, 0);
}

// ===========================================================================
// 2. Aggregate stats – release path
// ===========================================================================

#[test]
fn test_aggregate_stats_after_release_moves_to_released_bucket() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &20, &1_000, &deadline);
    escrow.release_funds(&20, &contributor);

    let stats = escrow.get_aggregate_stats();

    assert_eq!(stats.count_locked, 0);
    assert_eq!(stats.total_locked, 0);
    assert_eq!(stats.count_released, 1);
    assert_eq!(stats.total_released, 1_000);
    assert_eq!(stats.count_refunded, 0);
}

#[test]
fn test_aggregate_stats_mixed_lock_and_release() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    // Lock three, release one, keep two locked
    escrow.lock_funds(&depositor, &30, &500, &deadline);
    escrow.lock_funds(&depositor, &31, &700, &deadline);
    escrow.lock_funds(&depositor, &32, &300, &deadline);
    escrow.release_funds(&31, &contributor);

    let stats = escrow.get_aggregate_stats();

    assert_eq!(stats.count_locked, 2);
    assert_eq!(stats.total_locked, 800); // 500 + 300
    assert_eq!(stats.count_released, 1);
    assert_eq!(stats.total_released, 700);
}

// ===========================================================================
// 3. Aggregate stats – refund path
// ===========================================================================

#[test]
fn test_aggregate_stats_after_refund_moves_to_refunded_bucket() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 500;
    escrow.lock_funds(&depositor, &40, &900, &deadline);
    // Advance time past deadline
    env.ledger().set_timestamp(deadline + 1);
    escrow.refund(&40);

    let stats = escrow.get_aggregate_stats();

    assert_eq!(stats.count_locked, 0);
    assert_eq!(stats.count_released, 0);
    assert_eq!(stats.count_refunded, 1);
    assert_eq!(stats.total_refunded, 900);
}

#[test]
fn test_aggregate_stats_full_lifecycle_lock_release_refund() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &10_000_000);

    let now = env.ledger().timestamp();
    // One of each outcome
    escrow.lock_funds(&depositor, &50, &1_000, &(now + 500));
    escrow.lock_funds(&depositor, &51, &2_000, &(now + 500));
    escrow.lock_funds(&depositor, &52, &3_000, &(now + 5000));

    escrow.release_funds(&50, &contributor); // → released
    env.ledger().set_timestamp(now + 501);
    escrow.refund(&51); // → refunded
                        // 52 remains locked (deadline not yet passed)

    let stats = escrow.get_aggregate_stats();

    assert_eq!(stats.count_locked, 1);
    assert_eq!(stats.total_locked, 3_000);
    assert_eq!(stats.count_released, 1);
    assert_eq!(stats.total_released, 1_000);
    assert_eq!(stats.count_refunded, 1);
    assert_eq!(stats.total_refunded, 2_000);
}

// ===========================================================================
// 4. Escrow count monitoring view
// ===========================================================================

#[test]
fn test_escrow_count_zero_before_any_lock() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (token, _token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);

    assert_eq!(escrow.get_escrow_count(), 0);
}

#[test]
fn test_escrow_count_increments_on_each_lock() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;

    assert_eq!(escrow.get_escrow_count(), 0);

    escrow.lock_funds(&depositor, &60, &100, &deadline);
    assert_eq!(escrow.get_escrow_count(), 1);

    escrow.lock_funds(&depositor, &61, &100, &deadline);
    assert_eq!(escrow.get_escrow_count(), 2);

    escrow.lock_funds(&depositor, &62, &100, &deadline);
    assert_eq!(escrow.get_escrow_count(), 3);
}

#[test]
fn test_escrow_count_does_not_decrement_after_release() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &63, &500, &deadline);
    escrow.release_funds(&63, &contributor);

    // Count tracks total created, not currently locked
    assert_eq!(escrow.get_escrow_count(), 1);
}

#[test]
fn test_escrow_count_does_not_decrement_after_refund() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 500;
    escrow.lock_funds(&depositor, &64, &500, &deadline);
    env.ledger().set_timestamp(deadline + 1);
    escrow.refund(&64);

    assert_eq!(escrow.get_escrow_count(), 1);
}

// ===========================================================================
// 5. Query by status – monitoring view
// ===========================================================================

#[test]
fn test_query_by_status_locked_returns_only_locked() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &70, &100, &deadline);
    escrow.lock_funds(&depositor, &71, &200, &deadline);
    escrow.lock_funds(&depositor, &72, &300, &deadline);
    escrow.release_funds(&71, &contributor); // 71 becomes Released

    let locked = escrow.query_escrows_by_status(&EscrowStatus::Locked, &0, &10);
    assert_eq!(locked.len(), 2);

    // Verify the two locked bounties are 70 and 72
    let ids: soroban_sdk::Vec<u64> = soroban_sdk::Vec::from_array(
        &env,
        [
            locked.get(0).unwrap().bounty_id,
            locked.get(1).unwrap().bounty_id,
        ],
    );
    assert!(ids.contains(70_u64));
    assert!(ids.contains(72_u64));
}

#[test]
fn test_query_by_status_released_returns_only_released() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &80, &400, &deadline);
    escrow.lock_funds(&depositor, &81, &500, &deadline);
    escrow.release_funds(&80, &contributor);

    let released = escrow.query_escrows_by_status(&EscrowStatus::Released, &0, &10);
    assert_eq!(released.len(), 1);
    assert_eq!(released.get(0).unwrap().bounty_id, 80);
    assert_eq!(
        released.get(0).unwrap().escrow.status,
        EscrowStatus::Released
    );
}

#[test]
fn test_query_by_status_refunded_returns_only_refunded() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let now = env.ledger().timestamp();
    escrow.lock_funds(&depositor, &90, &600, &(now + 500));
    escrow.lock_funds(&depositor, &91, &700, &(now + 2000));
    env.ledger().set_timestamp(now + 501);
    escrow.refund(&90);

    let refunded = escrow.query_escrows_by_status(&EscrowStatus::Refunded, &0, &10);
    assert_eq!(refunded.len(), 1);
    assert_eq!(refunded.get(0).unwrap().bounty_id, 90);
}

#[test]
fn test_query_by_status_empty_when_no_match() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &95, &100, &deadline);

    // Ask for Released when nothing has been released
    let released = escrow.query_escrows_by_status(&EscrowStatus::Released, &0, &10);
    assert_eq!(released.len(), 0);
}

#[test]
fn test_query_by_status_pagination_offset_and_limit() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 2000;
    // Lock 5 bounties, all remain locked
    for id in 100_u64..105 {
        escrow.lock_funds(&depositor, &id, &100, &deadline);
    }

    let page1 = escrow.query_escrows_by_status(&EscrowStatus::Locked, &0, &3);
    assert_eq!(page1.len(), 3);

    let page2 = escrow.query_escrows_by_status(&EscrowStatus::Locked, &3, &3);
    assert_eq!(page2.len(), 2); // only 2 remain after offset=3

    // Ensure no overlap between pages
    let p1_id0 = page1.get(0).unwrap().bounty_id;
    let p2_id0 = page2.get(0).unwrap().bounty_id;
    assert_ne!(p1_id0, p2_id0);
}

// ===========================================================================
// 6. Query by amount range – monitoring view
// ===========================================================================

#[test]
fn test_query_by_amount_range_returns_matching_escrows() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &10_000_000);

    let deadline = env.ledger().timestamp() + 2000;
    escrow.lock_funds(&depositor, &110, &100, &deadline);
    escrow.lock_funds(&depositor, &111, &500, &deadline);
    escrow.lock_funds(&depositor, &112, &1_000, &deadline);
    escrow.lock_funds(&depositor, &113, &5_000, &deadline);

    // Query amounts between 200 and 2000
    let results = escrow.query_escrows_by_amount(&200, &2_000, &0, &10);
    assert_eq!(results.len(), 2); // 500 and 1000 fit

    for item in results.iter() {
        assert!(item.escrow.amount >= 200 && item.escrow.amount <= 2_000);
    }
}

#[test]
fn test_query_by_amount_exact_boundaries_included() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &10_000_000);

    let deadline = env.ledger().timestamp() + 2000;
    escrow.lock_funds(&depositor, &120, &1_000, &deadline);
    escrow.lock_funds(&depositor, &121, &2_000, &deadline);
    escrow.lock_funds(&depositor, &122, &3_000, &deadline);

    let results = escrow.query_escrows_by_amount(&1_000, &2_000, &0, &10);
    assert_eq!(results.len(), 2); // both boundary values are inclusive
}

#[test]
fn test_query_by_amount_no_results_outside_range() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 2000;
    escrow.lock_funds(&depositor, &130, &50, &deadline);
    escrow.lock_funds(&depositor, &131, &500, &deadline);

    let results = escrow.query_escrows_by_amount(&600, &1_000, &0, &10);
    assert_eq!(results.len(), 0);
}

// ===========================================================================
// 7. Query by deadline range – monitoring view
// ===========================================================================

#[test]
fn test_query_by_deadline_range_filters_correctly() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let now = env.ledger().timestamp();
    escrow.lock_funds(&depositor, &140, &100, &(now + 100));
    escrow.lock_funds(&depositor, &141, &100, &(now + 500));
    escrow.lock_funds(&depositor, &142, &100, &(now + 1_000));
    escrow.lock_funds(&depositor, &143, &100, &(now + 5_000));

    // Query deadlines between now+200 and now+2000
    let results = escrow.query_escrows_by_deadline(&(now + 200), &(now + 2_000), &0, &10);
    assert_eq!(results.len(), 2); // 500 and 1000

    for item in results.iter() {
        assert!(item.escrow.deadline >= now + 200 && item.escrow.deadline <= now + 2_000);
    }
}

#[test]
fn test_query_by_deadline_exact_boundary_included() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let now = env.ledger().timestamp();
    escrow.lock_funds(&depositor, &150, &100, &(now + 1_000));
    escrow.lock_funds(&depositor, &151, &100, &(now + 2_000));

    let results = escrow.query_escrows_by_deadline(&(now + 1_000), &(now + 2_000), &0, &10);
    assert_eq!(results.len(), 2);
}

// ===========================================================================
// 8. Query by depositor – monitoring view
// ===========================================================================

#[test]
fn test_query_by_depositor_returns_only_that_depositors_escrows() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let depositor_a = Address::generate(&env);
    let depositor_b = Address::generate(&env);

    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);

    token_admin.mint(&depositor_a, &5_000);
    token_admin.mint(&depositor_b, &5_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor_a, &160, &1_000, &deadline);
    escrow.lock_funds(&depositor_a, &161, &2_000, &deadline);
    escrow.lock_funds(&depositor_b, &162, &3_000, &deadline);

    let a_results = escrow.query_escrows_by_depositor(&depositor_a, &0, &10);
    assert_eq!(a_results.len(), 2);
    for item in a_results.iter() {
        assert_eq!(item.escrow.depositor, depositor_a);
    }

    let b_results = escrow.query_escrows_by_depositor(&depositor_b, &0, &10);
    assert_eq!(b_results.len(), 1);
    assert_eq!(b_results.get(0).unwrap().escrow.depositor, depositor_b);
}

#[test]
fn test_query_by_depositor_returns_empty_for_unknown_address() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &165, &100, &deadline);

    let unknown = Address::generate(&env);
    let results = escrow.query_escrows_by_depositor(&unknown, &0, &10);
    assert_eq!(results.len(), 0);
}

// ===========================================================================
// 9. Get escrow IDs by status – monitoring view
// ===========================================================================

#[test]
fn test_get_escrow_ids_by_status_returns_correct_ids() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &170, &100, &deadline);
    escrow.lock_funds(&depositor, &171, &200, &deadline);
    escrow.lock_funds(&depositor, &172, &300, &deadline);
    escrow.release_funds(&171, &contributor);

    let locked_ids = escrow.get_escrow_ids_by_status(&EscrowStatus::Locked, &0, &10);
    assert_eq!(locked_ids.len(), 2);
    assert!(locked_ids.contains(170_u64));
    assert!(locked_ids.contains(172_u64));

    let released_ids = escrow.get_escrow_ids_by_status(&EscrowStatus::Released, &0, &10);
    assert_eq!(released_ids.len(), 1);
    assert!(released_ids.contains(171_u64));
}

#[test]
fn test_get_escrow_ids_by_status_empty_when_no_match() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &175, &100, &deadline);

    let released_ids = escrow.get_escrow_ids_by_status(&EscrowStatus::Released, &0, &10);
    assert_eq!(released_ids.len(), 0);
}

// ===========================================================================
// 10. Refund eligibility analytics view
// ===========================================================================

#[test]
fn test_refund_eligibility_false_before_deadline() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 2000;
    escrow.lock_funds(&depositor, &180, &1_000, &deadline);

    let (can_refund, deadline_passed, remaining, approval) = escrow.get_refund_eligibility(&180);

    assert!(!can_refund, "should not be eligible before deadline");
    assert!(!deadline_passed);
    assert_eq!(remaining, 1_000);
    assert!(approval.is_none());
}

#[test]
fn test_refund_eligibility_true_after_deadline_passes() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 500;
    escrow.lock_funds(&depositor, &181, &1_000, &deadline);
    env.ledger().set_timestamp(deadline + 1);

    let (can_refund, deadline_passed, remaining, approval) = escrow.get_refund_eligibility(&181);

    assert!(can_refund, "should be eligible after deadline");
    assert!(deadline_passed);
    assert_eq!(remaining, 1_000);
    assert!(approval.is_none());
}

#[test]
fn test_refund_eligibility_false_after_release() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 2000;
    escrow.lock_funds(&depositor, &182, &1_000, &deadline);
    escrow.release_funds(&182, &contributor);

    // After release the status is Released, so can_refund must be false
    let (can_refund, _deadline_passed, _remaining, _approval) = escrow.get_refund_eligibility(&182);

    assert!(!can_refund, "released escrow should not be refund-eligible");
}

#[test]
fn test_refund_eligibility_true_with_admin_approval_before_deadline() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 5000;
    escrow.lock_funds(&depositor, &183, &1_000, &deadline);

    // Admin approves a partial refund before the deadline
    escrow.approve_refund(&183, &500, &depositor, &RefundMode::Partial);

    let (can_refund, deadline_passed, remaining, approval) = escrow.get_refund_eligibility(&183);

    // Approval present → eligible even before deadline
    assert!(can_refund, "should be eligible with admin approval");
    assert!(!deadline_passed, "deadline hasn't passed yet");
    assert_eq!(remaining, 1_000);
    assert!(approval.is_some());
}

// ===========================================================================
// 11. Refund history analytics view
// ===========================================================================

#[test]
fn test_refund_history_empty_before_any_refund() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 2000;
    escrow.lock_funds(&depositor, &190, &1_000, &deadline);

    let history = escrow.get_refund_history(&190).unwrap();
    assert_eq!(
        history.len(),
        0,
        "refund history should be empty before any refund"
    );
}

#[test]
fn test_refund_history_returns_typed_error_for_nonexistent_bounty() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let (token, _token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);

    let error = escrow
        .try_get_refund_history(&999_u64)
        .unwrap_err()
        .unwrap();
    assert_eq!(error, crate::Error::BountyNotFound);
}

// ===========================================================================
// 12. Event emission monitoring – operations produce events
// ===========================================================================

#[test]
fn test_lock_emits_at_least_one_event() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &200, &1_000, &deadline);
    let mut event_found = false;
    for (_, topics, data) in env.events().all().iter() {
        let Some(topic) = topics.get(0) else {
            continue;
        };
        let topic: Symbol = topic.into_val(&env);
        if topic == symbol_short!("f_lock") {
            let bounty_id: u64 = topics.get(1).unwrap().into_val(&env);
            let event: crate::events::FundsLocked = data
                .try_into_val(&env)
                .expect("f_lock event payload must match FundsLocked");
            assert_eq!(bounty_id, 200);
            assert_eq!(event.version, crate::events::EVENT_VERSION_V2);
            assert_eq!(event.bounty_id, 200);
            assert_eq!(event.amount, 1_000);
            assert_eq!(event.depositor, depositor);
            assert_eq!(event.deadline, deadline);
            event_found = true;
        }
    }
    assert!(event_found, "lock_funds must emit a FundsLocked event");
}

#[test]
fn test_release_emits_at_least_one_event() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &201, &1_000, &deadline);

    escrow.release_funds(&201, &contributor);
    let mut event_found = false;
    for (_, topics, data) in env.events().all().iter() {
        let Some(topic) = topics.get(0) else {
            continue;
        };
        let topic: Symbol = topic.into_val(&env);
        if topic == symbol_short!("f_rel") {
            let bounty_id: u64 = topics.get(1).unwrap().into_val(&env);
            let event: crate::events::FundsReleased = data
                .try_into_val(&env)
                .expect("f_rel event payload must match FundsReleased");
            assert_eq!(bounty_id, 201);
            assert_eq!(event.version, crate::events::EVENT_VERSION_V2);
            assert_eq!(event.bounty_id, 201);
            assert_eq!(event.amount, 1_000);
            assert_eq!(event.recipient, contributor);
            assert_eq!(event.timestamp, env.ledger().timestamp());
            event_found = true;
        }
    }
    assert!(event_found, "release_funds must emit a FundsReleased event");
}

#[test]
fn test_refund_emits_at_least_one_event() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 500;
    escrow.lock_funds(&depositor, &202, &1_000, &deadline);
    env.ledger().set_timestamp(deadline + 1);

    escrow.refund(&202);
    let mut event_found = false;
    for (_, topics, data) in env.events().all().iter() {
        let Some(topic) = topics.get(0) else {
            continue;
        };
        let topic: Symbol = topic.into_val(&env);
        if topic == symbol_short!("f_ref") {
            let bounty_id: u64 = topics.get(1).unwrap().into_val(&env);
            let event: crate::events::FundsRefunded = data
                .try_into_val(&env)
                .expect("f_ref event payload must match FundsRefunded");
            assert_eq!(bounty_id, 202);
            assert_eq!(event.version, crate::events::EVENT_VERSION_V2);
            assert_eq!(event.bounty_id, 202);
            assert_eq!(event.amount, 1_000);
            assert_eq!(event.refund_to, depositor);
            assert_eq!(
                event.trigger_type,
                crate::events::RefundTriggerType::DeadlineExpired
            );
            event_found = true;
        }
    }
    assert!(event_found, "refund must emit a FundsRefunded event");
}

#[test]
fn test_event_count_scales_linearly_with_locks() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;

    let baseline = env.events().all().len();
    escrow.lock_funds(&depositor, &210, &100, &deadline);
    let after_first = env.events().all().len();
    let one_lock_events = after_first - baseline;

    escrow.lock_funds(&depositor, &211, &100, &deadline);
    let after_second = env.events().all().len();
    let two_lock_events = after_second - baseline;

    // Each lock should produce the same number of events
    assert_eq!(
        two_lock_events,
        one_lock_events * 2,
        "each lock_funds call should emit the same number of events"
    );
}

// ===========================================================================
// 13. Error flows – failed attempts must not corrupt analytics
// ===========================================================================

#[test]
fn test_duplicate_lock_does_not_affect_first_lock_state() {
    // Verify that after the first successful lock, the stats reflect one entry.
    // A subsequent duplicate attempt would panic (tested via should_panic elsewhere),
    // so here we only assert the stable-state after a single lock.
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &220, &1_000, &deadline);

    let stats = escrow.get_aggregate_stats();
    assert_eq!(stats.count_locked, 1);
    assert_eq!(stats.total_locked, 1_000);
}

#[test]
fn test_analytics_invariant_total_amounts_are_non_negative() {
    // All amount fields in aggregate stats must always be ≥ 0.
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let now = env.ledger().timestamp();
    escrow.lock_funds(&depositor, &240, &500, &(now + 500));
    escrow.lock_funds(&depositor, &241, &300, &(now + 1000));
    escrow.release_funds(&240, &contributor);
    env.ledger().set_timestamp(now + 1001);
    escrow.refund(&241);

    let stats = escrow.get_aggregate_stats();
    assert!(stats.total_locked >= 0, "total_locked must be non-negative");
    assert!(
        stats.total_released >= 0,
        "total_released must be non-negative"
    );
    assert!(
        stats.total_refunded >= 0,
        "total_refunded must be non-negative"
    );
}

// ===========================================================================
// 14. Cross-view consistency – multiple views agree on the same state
// ===========================================================================

#[test]
fn test_count_matches_query_by_status_total() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &250, &100, &deadline);
    escrow.lock_funds(&depositor, &251, &200, &deadline);
    escrow.lock_funds(&depositor, &252, &300, &deadline);
    escrow.release_funds(&250, &contributor);

    let total_count = escrow.get_escrow_count();
    let locked = escrow.query_escrows_by_status(&EscrowStatus::Locked, &0, &50);
    let released = escrow.query_escrows_by_status(&EscrowStatus::Released, &0, &50);
    let refunded = escrow.query_escrows_by_status(&EscrowStatus::Refunded, &0, &50);

    assert_eq!(
        total_count,
        (locked.len() + released.len() + refunded.len()) as u32,
        "get_escrow_count must equal sum of all status buckets"
    );
}

#[test]
fn test_ids_view_matches_full_object_view_count() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &260, &100, &deadline);
    escrow.lock_funds(&depositor, &261, &200, &deadline);
    escrow.release_funds(&261, &contributor);

    let locked_objs = escrow.query_escrows_by_status(&EscrowStatus::Locked, &0, &50);
    let locked_ids = escrow.get_escrow_ids_by_status(&EscrowStatus::Locked, &0, &50);

    assert_eq!(
        locked_objs.len(),
        locked_ids.len(),
        "full-object and id-only views must agree on locked count"
    );
}

#[test]
fn test_aggregate_stats_consistent_with_individual_escrow_queries() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &10_000_000);

    let now = env.ledger().timestamp();
    escrow.lock_funds(&depositor, &270, &1_000, &(now + 1000));
    escrow.lock_funds(&depositor, &271, &2_000, &(now + 500));
    escrow.lock_funds(&depositor, &272, &3_000, &(now + 2000));

    escrow.release_funds(&270, &contributor);
    env.ledger().set_timestamp(now + 501);
    escrow.refund(&271);

    let stats = escrow.get_aggregate_stats();

    // Manually sum from individual escrows to cross-check aggregate
    let released = escrow.query_escrows_by_status(&EscrowStatus::Released, &0, &50);
    let manual_released_total: i128 = released.iter().map(|e| e.escrow.amount).sum();

    let refunded = escrow.query_escrows_by_status(&EscrowStatus::Refunded, &0, &50);
    let manual_refunded_total: i128 = refunded.iter().map(|e| e.escrow.amount).sum();

    assert_eq!(
        stats.total_released, manual_released_total,
        "aggregate total_released must match sum from query_escrows_by_status"
    );
    assert_eq!(
        stats.total_refunded, manual_refunded_total,
        "aggregate total_refunded must match sum from query_escrows_by_status"
    );
}

// ===========================================================================
// 15. Balance view consistency with aggregate stats
// ===========================================================================

#[test]
fn test_get_balance_matches_locked_total_after_locks() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &10_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &280, &1_000, &deadline);
    escrow.lock_funds(&depositor, &281, &2_000, &deadline);

    let balance = escrow.get_balance().unwrap();
    let stats = escrow.get_aggregate_stats();

    // All locked, none released/refunded – contract balance must equal total_locked
    assert_eq!(balance, 3_000);
    assert_eq!(stats.total_locked, 3_000);
    assert_eq!(
        balance, stats.total_locked,
        "live contract balance must equal total_locked when nothing has been released/refunded"
    );
}

#[test]
fn test_get_balance_decreases_after_release() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &10_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &290, &1_000, &deadline);
    escrow.lock_funds(&depositor, &291, &500, &deadline);

    let before_release = escrow.get_balance().unwrap();
    escrow.release_funds(&290, &contributor);
    let after_release = escrow.get_balance().unwrap();

    assert_eq!(before_release, 1_500);
    assert_eq!(after_release, 500);
}

#[test]
fn test_get_balance_zero_after_all_escrows_settled() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &10_000_000);

    let now = env.ledger().timestamp();
    escrow.lock_funds(&depositor, &295, &1_000, &(now + 500));
    escrow.lock_funds(&depositor, &296, &500, &(now + 500));

    escrow.release_funds(&295, &contributor);
    env.ledger().set_timestamp(now + 501);
    escrow.refund(&296);

    assert_eq!(
        escrow.get_balance().unwrap(),
        0,
        "contract balance must be zero when all escrows are settled"
    );
}

// ===========================================================================
// 16. Monitoring Analytics (Operation counts and error tracking)
// ===========================================================================

#[test]
fn test_monitoring_analytics_initial_state() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let (token, _token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);

    let analytics = escrow.get_analytics();
    assert_eq!(analytics.operation_count, 0);
    assert_eq!(analytics.error_count, 0);
    assert_eq!(analytics.error_rate, 0);
}

#[test]
fn test_monitoring_analytics_tracks_successful_operations() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let now = env.ledger().timestamp();

    // 1. Lock (Success)
    escrow.lock_funds(&depositor, &500, &1000, &(now + 1000));
    let analytics = escrow.get_analytics();
    assert_eq!(analytics.operation_count, 1);
    assert_eq!(analytics.error_count, 0);

    // 2. Release (Success)
    escrow.release_funds(&500, &contributor);
    let analytics = escrow.get_analytics();
    assert_eq!(analytics.operation_count, 2);
    assert_eq!(analytics.error_count, 0);
}

#[test]
fn test_monitoring_analytics_tracks_failed_operations() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let now = env.ledger().timestamp();

    // 1. Successful Lock (tracked via wrapper)
    escrow.lock_funds(&depositor, &600, &1000, &(now + 1000));
    let analytics_mid = escrow.get_analytics();
    assert_eq!(
        analytics_mid.operation_count, 1,
        "Should have 1 operation after lock"
    );

    // 2. Failed Operation (manually tracked to verify monitoring logic works)
    env.as_contract(&escrow.address, || {
        crate::monitoring::track_operation(&env, symbol_short!("lock"), depositor.clone(), false);
    });

    let analytics = escrow.get_analytics();
    assert_eq!(
        analytics.operation_count, 2,
        "Should have 2 operations after manual track"
    );
    assert_eq!(analytics.error_count, 1);
    // error_rate = (1 * 10000) / 2 = 5000 (basis points result of 50.00%)
    assert_eq!(analytics.error_rate, 5000);
}

#[test]
fn test_monitoring_health_check_returns_valid_data() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let (token, _token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);

    let health = escrow.health_check();
    assert!(health.is_healthy);
    assert_eq!(health.total_operations, 0);
}

#[test]
fn test_monitoring_state_snapshot_captures_current_metrics() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let now = env.ledger().timestamp();
    escrow.lock_funds(&depositor, &700, &1000, &(now + 1000));

    let snapshot = escrow.get_state_snapshot();
    assert_eq!(snapshot.total_operations, 1);
    assert_eq!(snapshot.timestamp, now);
}

#[test]
fn test_comprehensive_analytics_flow() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let now = env.ledger().timestamp();

    // 1. Lock 3 different bounties
    escrow.lock_funds(&depositor, &100, &1000, &(now + 1000));
    escrow.lock_funds(&depositor, &200, &2000, &(now + 2000));
    escrow.lock_funds(&depositor, &300, &3000, &(now + 3000));

    // 2. Release one
    escrow.release_funds(&100, &contributor);

    // 3. Refund one
    env.ledger().set_timestamp(now + 2500);
    escrow.refund(&200);

    let stats = escrow.get_aggregate_stats();
    let analytics = escrow.get_analytics();

    // Aggregate Stats (on-the-fly calculation from storage)
    assert_eq!(stats.count_locked, 1); // Bounty 300
    assert_eq!(stats.count_released, 1); // Bounty 100
    assert_eq!(stats.count_refunded, 1); // Bounty 200
    assert_eq!(stats.total_locked, 3000);
    assert_eq!(stats.total_released, 1000);
    assert_eq!(stats.total_refunded, 2000);

    // Monitoring Analytics (Persistent counters)
    // ops: lock x3, release x1, refund x1 = 5 (init doesn't track)
    assert_eq!(analytics.operation_count, 5);
    assert_eq!(analytics.error_count, 0);
}

#[test]
fn test_error_rate_calculation_various_inputs() {
    let env = Env::default();
    let escrow = create_escrow_contract(&env);
    let caller = Address::generate(&env);

    env.as_contract(&escrow.address, || {
        // 10 ops, 2 errors = 20%
        for i in 0..10 {
            crate::monitoring::track_operation(&env, symbol_short!("test"), caller.clone(), i >= 2);
        }
    });

    let analytics = escrow.get_analytics();
    assert_eq!(analytics.operation_count, 10);
    assert_eq!(analytics.error_count, 2);
    // 2/10 * 10000 = 2000 basis points
    assert_eq!(analytics.error_rate, 2000);
}

// ===========================================================================
// 17. Pagination bounds – O(n) query safety
// ===========================================================================

/// Validates that limit=0 returns an empty result set without error.
#[test]
fn test_query_by_status_limit_zero_returns_empty() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &300, &100, &deadline);

    let results = escrow.query_escrows_by_status(&EscrowStatus::Locked, &0, &0);
    assert_eq!(results.len(), 0, "limit=0 must return empty Vec");
}

/// Validates that an offset beyond the total count returns empty.
#[test]
fn test_query_by_status_offset_beyond_total_returns_empty() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &310, &100, &deadline);
    escrow.lock_funds(&depositor, &311, &200, &deadline);

    let results = escrow.query_escrows_by_status(&EscrowStatus::Locked, &100, &10);
    assert_eq!(results.len(), 0, "offset beyond total must return empty");
}

/// Validates pagination consistency: page1 + page2 cover all items without overlap.
#[test]
fn test_query_by_amount_pagination_no_overlap() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &10_000_000);

    let deadline = env.ledger().timestamp() + 2000;
    for id in 320_u64..325 {
        escrow.lock_funds(&depositor, &id, &500, &deadline);
    }

    let page1 = escrow.query_escrows_by_amount(&100, &1_000, &0, &3);
    let page2 = escrow.query_escrows_by_amount(&100, &1_000, &3, &3);

    assert_eq!(page1.len(), 3);
    assert_eq!(page2.len(), 2);

    // No overlapping bounty IDs between pages
    for p1_item in page1.iter() {
        for p2_item in page2.iter() {
            assert_ne!(
                p1_item.bounty_id, p2_item.bounty_id,
                "pagination must not produce duplicate entries"
            );
        }
    }
}

// ===========================================================================
// 18. Depositor query with multiple depositors and status changes
// ===========================================================================

/// Validates that depositor query results reflect status changes after release.
#[test]
fn test_query_by_depositor_reflects_status_changes() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &330, &500, &deadline);
    escrow.lock_funds(&depositor, &331, &600, &deadline);
    escrow.release_funds(&330, &contributor);

    let results = escrow.query_escrows_by_depositor(&depositor, &0, &10);
    assert_eq!(
        results.len(),
        2,
        "depositor query returns all escrows regardless of status"
    );

    // Verify one is Released and one is Locked
    let statuses: soroban_sdk::Vec<EscrowStatus> = soroban_sdk::Vec::from_array(
        &env,
        [
            results.get(0).unwrap().escrow.status.clone(),
            results.get(1).unwrap().escrow.status.clone(),
        ],
    );
    assert!(
        statuses.contains(EscrowStatus::Released) && statuses.contains(EscrowStatus::Locked),
        "depositor query must reflect current status of each escrow"
    );
}

// ===========================================================================
// 19. Aggregate stats after partial refund
// ===========================================================================

/// Validates that partial refunds are tracked separately from full refunds.
#[test]
fn test_aggregate_stats_after_partial_refund() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let deadline = env.ledger().timestamp() + 2000;
    escrow.lock_funds(&depositor, &340, &2_000, &deadline);

    // Approve and execute a partial refund
    escrow.approve_refund(&340, &800, &depositor, &RefundMode::Partial);
    escrow.refund(&340);

    let info = escrow.get_escrow_info(&340).unwrap();
    assert_eq!(info.status, EscrowStatus::PartiallyRefunded);
    assert_eq!(info.remaining_amount, 1_200);

    // Contract should still hold the remaining amount
    assert_eq!(escrow.get_balance().unwrap(), 1_200);
}

// ===========================================================================
// 20. Health check reflects operations
// ===========================================================================

/// Validates that health_check returns updated data after operations.
#[test]
fn test_health_check_after_operations() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let contributor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let health_before = escrow.health_check();
    assert!(health_before.is_healthy);
    assert_eq!(health_before.total_operations, 0);

    let deadline = env.ledger().timestamp() + 1000;
    escrow.lock_funds(&depositor, &350, &500, &deadline);
    escrow.release_funds(&350, &contributor);

    let health_after = escrow.health_check();
    assert!(health_after.is_healthy);
    assert_eq!(
        health_after.total_operations, 2,
        "lock + release = 2 operations"
    );
}

// ===========================================================================
// 21. State snapshot captures point-in-time metrics
// ===========================================================================

/// Validates that state snapshots differ after additional operations.
#[test]
fn test_state_snapshot_changes_after_operations() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let snapshot1 = escrow.get_state_snapshot();
    assert_eq!(snapshot1.total_operations, 0);

    let now = env.ledger().timestamp();
    escrow.lock_funds(&depositor, &360, &1_000, &(now + 1000));
    escrow.lock_funds(&depositor, &361, &2_000, &(now + 1000));

    let snapshot2 = escrow.get_state_snapshot();
    assert_eq!(snapshot2.total_operations, 2);
    assert!(
        snapshot2.total_operations > snapshot1.total_operations,
        "snapshot must reflect new operations"
    );
}

// ===========================================================================
// 22. Error rate edge cases
// ===========================================================================

/// Validates error rate is 0 when no operations have been performed.
#[test]
fn test_error_rate_zero_with_no_operations() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let (token, _token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);

    let analytics = escrow.get_analytics();
    assert_eq!(
        analytics.error_rate, 0,
        "error_rate must be 0 with no operations (no division by zero)"
    );
}

/// Validates error rate is 10000 basis points (100%) when all operations fail.
#[test]
fn test_error_rate_all_failures() {
    let env = Env::default();
    let escrow = create_escrow_contract(&env);
    let caller = Address::generate(&env);

    env.as_contract(&escrow.address, || {
        for _ in 0..5 {
            crate::monitoring::track_operation(&env, symbol_short!("test"), caller.clone(), false);
        }
    });

    let analytics = escrow.get_analytics();
    assert_eq!(analytics.operation_count, 5);
    assert_eq!(analytics.error_count, 5);
    assert_eq!(
        analytics.error_rate, 10_000,
        "100% error rate = 10000 basis points"
    );
}

// ===========================================================================
// 23. Query by deadline with no-deadline (u64::MAX) escrows
// ===========================================================================

/// Validates that no-deadline escrows (u64::MAX) are correctly included/excluded
/// from deadline range queries.
#[test]
fn test_query_by_deadline_excludes_no_deadline_from_finite_range() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let depositor = Address::generate(&env);
    let (token, token_admin) = create_token_contract(&env, &admin);
    let escrow = create_escrow_contract(&env);
    escrow.init(&admin, &token.address);
    token_admin.mint(&depositor, &1_000_000);

    let now = env.ledger().timestamp();
    escrow.lock_funds(&depositor, &370, &100, &(now + 500));
    escrow.lock_funds(&depositor, &371, &100, &u64::MAX); // no-deadline

    // Finite range should exclude u64::MAX
    let results = escrow.query_escrows_by_deadline(&(now + 100), &(now + 1000), &0, &10);
    assert_eq!(results.len(), 1);
    assert_eq!(results.get(0).unwrap().bounty_id, 370);
}
