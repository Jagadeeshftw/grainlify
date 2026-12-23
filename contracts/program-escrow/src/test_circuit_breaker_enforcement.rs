//! Integration tests asserting the correct precedence order when multiple
//! protection guards are active simultaneously.
//!
//! Precedence (highest → lowest):
//!   Pause / maintenance mode → Read-only mode → Circuit breaker
//!
//! See `docs/program-escrow/CIRCUIT_BREAKER_ENFORCEMENT.md` for full details.

#![cfg(test)]

use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Ledger},
    vec, Address, Env, String,
};

use crate::{
    errors::ContractError,
    error_recovery::{self, CircuitState},
    ProgramEscrowContract, ProgramEscrowContractClient,
};

macro_rules! assert_contract_error {
    ($result:expr, $expected:expr) => {
        match $result {
            Err(Ok(err)) => assert_eq!(
                err.get_code(),
                $expected as u32,
                "unexpected contract error code"
            ),
            other => panic!("expected {:?}, got {:?}", $expected, other),
        }
    };
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

struct TestSetup {
    env: Env,
    client: ProgramEscrowContractClient<'static>,
    admin: Address,
    payout_key: Address,
    recipient: Address,
    token: Address,
}

fn setup() -> TestSetup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_000);

    let contract_id = env.register_contract(None, ProgramEscrowContract);
    // SAFETY: the client reference borrows from env which lives in the struct.
    let client: ProgramEscrowContractClient<'static> =
        unsafe { core::mem::transmute(ProgramEscrowContractClient::new(&env, &contract_id)) };

    let admin = Address::generate(&env);
    let payout_key = Address::generate(&env);
    let recipient = Address::generate(&env);
    let token = Address::generate(&env);

    // Bootstrap contract
    client.initialize_contract(&admin);

    // Register the circuit breaker admin (same as contract admin for simplicity).
    // Must happen before `init_program`, which seeds the payout key as the
    // circuit admin when none is registered yet.
    client.set_circuit_admin(&admin, &None);

    let program_id = String::from_str(&env, "test-program");
    client.init_program(
        &program_id,
        &payout_key,
        &token,
        &admin,
        &None,
        &None,
    );
    client.publish_program(&program_id, &admin);

    TestSetup {
        env,
        client,
        admin,
        payout_key,
        recipient,
        token,
    }
}

/// Force the circuit breaker into Open state through the administrative API.
fn open_circuit(client: &ProgramEscrowContractClient<'static>, admin: &Address) {
    client.configure_circuit_breaker(admin, &1, &1, &10, &300);
    client.emergency_open_circuit(admin);
    assert_eq!(circuit_state(client), CircuitState::Open);
}

/// Assert the circuit is in Closed state.
fn assert_circuit_closed(client: &ProgramEscrowContractClient<'static>) {
    assert_eq!(
        circuit_state(client),
        CircuitState::Closed,
        "Expected circuit to be Closed"
    );
}

fn circuit_state(client: &ProgramEscrowContractClient<'static>) -> CircuitState {
    client.get_circuit_breaker_status().state
}

/// Force the circuit breaker into Open state with a custom recovery window.
/// This allows tests to advance ledger time and validate Open→HalfOpen behavior.
fn open_circuit_with_recovery_window(
    client: &ProgramEscrowContractClient<'static>,
    admin: &Address,
    recovery_window: u64,
) {
    client.configure_circuit_breaker(admin, &1, &1, &10, &recovery_window);
    client.emergency_open_circuit(admin);
    assert_eq!(circuit_state(client), CircuitState::Open);
}

/// When the Open circuit has timed out, a probe operation should advance
/// the breaker into HalfOpen instead of rejecting immediately.
#[test]
fn test_open_circuit_transitions_to_halfopen_after_timeout() {
    let TestSetup {
        env, client, admin, ..
    } = setup();

    open_circuit_with_recovery_window(&client, &admin, 100);
    env.ledger().set_timestamp(env.ledger().timestamp() + 101);

    assert_eq!(
        env.as_contract(&client.address, || error_recovery::check_and_allow(&env)),
        Ok(())
    );
    assert_eq!(circuit_state(&client), CircuitState::HalfOpen);
}

/// A successful probe while in HalfOpen should close the circuit.
#[test]
fn test_halfopen_probe_success_closes_circuit() {
    let TestSetup {
        env, client, admin, ..
    } = setup();

    open_circuit_with_recovery_window(&client, &admin, 100);
    env.ledger().set_timestamp(env.ledger().timestamp() + 101);
    assert_eq!(
        env.as_contract(&client.address, || error_recovery::check_and_allow(&env)),
        Ok(())
    );
    assert_eq!(circuit_state(&client), CircuitState::HalfOpen);

    env.as_contract(&client.address, || error_recovery::record_success(&env));
    assert_eq!(circuit_state(&client), CircuitState::Closed);
}

/// A failed probe in HalfOpen should reopen the circuit and reset the open timer.
#[test]
fn test_halfopen_probe_failure_reopens_circuit_and_resets_timer() {
    let TestSetup {
        env, client, admin, ..
    } = setup();

    open_circuit_with_recovery_window(&client, &admin, 100);
    env.ledger().set_timestamp(env.ledger().timestamp() + 101);
    assert_eq!(
        env.as_contract(&client.address, || error_recovery::check_and_allow(&env)),
        Ok(())
    );
    assert_eq!(circuit_state(&client), CircuitState::HalfOpen);

    let status_before = client.get_circuit_breaker_status();
    let opened_at_before = status_before.opened_at;

    env.ledger().set_timestamp(env.ledger().timestamp() + 1);
    env.as_contract(&client.address, || {
        error_recovery::record_failure(
            &env,
            String::from_str(&env, "test-program"),
            symbol_short!("probe"),
            1001,
            None,
        )
    });

    let status_after = client.get_circuit_breaker_status();
    assert_eq!(status_after.state, CircuitState::Open);
    assert!(
        status_after.opened_at > opened_at_before,
        "OpenedAt should reset on failed probe"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests: Pause wins over circuit breaker
// ─────────────────────────────────────────────────────────────────────────────

/// When release is paused AND the circuit is open, the pause error message
/// must be returned (pause takes precedence).
#[test]
fn test_pause_wins_over_open_circuit_single_payout() {
    let TestSetup {
        env,
        client,
        admin,
        payout_key,
        recipient,
        token: _,
    } = setup();

    // Open the circuit breaker
    open_circuit(&client, &admin);

    // Also pause release operations
    client.set_paused(&Some(false), &Some(true), &Some(false), &None, &None);

    // Attempt a single payout — should fail with Paused, NOT CircuitBreakerOpen
    assert_contract_error!(
        client.try_single_payout_by(&payout_key, &recipient, &100i128, &None),
        ContractError::Paused
    );
}

/// Same as above but for batch_payout.
#[test]
fn test_pause_wins_over_open_circuit_batch_payout() {
    let TestSetup {
        env,
        client,
        admin,
        payout_key,
        recipient,
        token: _,
    } = setup();

    open_circuit(&client, &admin);
    client.set_paused(&Some(false), &Some(true), &Some(false), &None, &None);

    let recipients = vec![&env, recipient];
    let amounts = vec![&env, 100i128];
    assert_contract_error!(
        client.try_batch_payout_by(&payout_key, &recipients, &amounts),
        ContractError::Paused
    );
}

/// When lock is paused AND the circuit is open, lock operations must return
/// Paused.
#[test]
fn test_pause_wins_over_open_circuit_lock() {
    let TestSetup {
        env,
        client,
        admin,
        payout_key: _,
        recipient: _,
        token: _,
    } = setup();

    open_circuit(&client, &admin);
    client.set_paused(&Some(true), &Some(false), &Some(false), &None, &None);

    assert_contract_error!(
        client.try_lock_program_funds(&1000i128),
        ContractError::Paused
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests: All three layers simultaneously — pause wins
// ─────────────────────────────────────────────────────────────────────────────

/// With pause, read-only, AND circuit breaker all active, the pause error
/// must surface first.
#[test]
fn test_all_three_active_pause_wins_single_payout() {
    let TestSetup {
        env,
        client,
        admin,
        payout_key,
        recipient,
        token: _,
    } = setup();

    // Activate all three layers
    open_circuit(&client, &admin);
    client.set_read_only_mode(&true, &None);
    client.set_paused(&Some(false), &Some(true), &Some(false), &None, &None);

    // Pause must win
    assert_contract_error!(
        client.try_single_payout_by(&payout_key, &recipient, &100i128, &None),
        ContractError::Paused
    );
}

/// With pause, read-only, AND circuit breaker all active, the pause error
/// must surface for batch_payout.
#[test]
fn test_all_three_active_pause_wins_batch_payout() {
    let TestSetup {
        env,
        client,
        admin,
        payout_key,
        recipient,
        token: _,
    } = setup();

    open_circuit(&client, &admin);
    client.set_read_only_mode(&true, &None);
    client.set_paused(&Some(false), &Some(true), &Some(false), &None, &None);

    let recipients = vec![&env, recipient];
    let amounts = vec![&env, 100i128];
    assert_contract_error!(
        client.try_batch_payout_by(&payout_key, &recipients, &amounts),
        ContractError::Paused
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests: Circuit breaker fires only when pause is inactive
// ─────────────────────────────────────────────────────────────────────────────

/// When the circuit is open but pause is NOT active, the circuit breaker
/// error must surface.
#[test]
fn test_circuit_open_fires_when_pause_inactive_single_payout() {
    let TestSetup {
        env,
        client,
        admin,
        payout_key,
        recipient,
        ..
    } = setup();

    open_circuit(&client, &admin);
    // Explicitly confirm pause is off
    client.set_paused(&Some(false), &Some(false), &Some(false), &None, &None);

    assert_contract_error!(
        client.try_single_payout_by(&payout_key, &recipient, &100i128, &None),
        ContractError::CircuitBreakerOpen
    );
}

/// Same for batch_payout.
#[test]
fn test_circuit_open_fires_when_pause_inactive_batch_payout() {
    let TestSetup {
        env,
        client,
        admin,
        payout_key,
        recipient,
        ..
    } = setup();

    open_circuit(&client, &admin);
    client.set_paused(&Some(false), &Some(false), &Some(false), &None, &None);

    let recipients = vec![&env, recipient];
    let amounts = vec![&env, 100i128];
    assert_contract_error!(
        client.try_batch_payout_by(&payout_key, &recipients, &amounts),
        ContractError::CircuitBreakerOpen
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests: Unpausing reveals the circuit breaker
// ─────────────────────────────────────────────────────────────────────────────

/// After unpausing, if the circuit is still open, the circuit breaker error
/// must be returned (not a pause error).
#[test]
fn test_unpause_reveals_open_circuit() {
    let TestSetup {
        env,
        client,
        admin,
        payout_key,
        recipient,
        ..
    } = setup();

    // Start: both active
    open_circuit(&client, &admin);
    client.set_paused(&Some(false), &Some(true), &Some(false), &None, &None);

    // Unpause, circuit stays open
    client.set_paused(&Some(false), &Some(false), &Some(false), &None, &None);

    assert_contract_error!(
        client.try_single_payout_by(&payout_key, &recipient, &100i128, &None),
        ContractError::CircuitBreakerOpen
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests: Resetting the circuit breaker
// ─────────────────────────────────────────────────────────────────────────────

/// After the circuit is reset (Open → HalfOpen → Closed) and pause is not
/// active, operations should be allowed (assuming sufficient balance).
/// Here we only verify the circuit reaches Closed state after reset.
#[test]
fn test_circuit_reset_closes_after_open() {
    let TestSetup {
        env, client, admin, ..
    } = setup();

    open_circuit(&client, &admin);
    assert_eq!(circuit_state(&client), CircuitState::Open);

    // Step 1: reset moves Open → HalfOpen
    client.reset_circuit_breaker(&admin);
    assert_eq!(circuit_state(&client), CircuitState::HalfOpen);

    // Step 2: another reset moves HalfOpen → Closed
    client.reset_circuit_breaker(&admin);
    assert_circuit_closed(&client);
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests: Maintenance mode (treated as lock pause)
// ─────────────────────────────────────────────────────────────────────────────

/// Maintenance mode blocks lock operations with its own error message,
/// independently of the circuit breaker state.
#[test]
fn test_maintenance_mode_wins_over_open_circuit_on_lock() {
    let TestSetup {
        env, client, admin, ..
    } = setup();

    open_circuit(&client, &admin);
    client.set_maintenance_mode(&true);

    assert_contract_error!(
        client.try_lock_program_funds(&1000i128),
        ContractError::Paused
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests: Pause state is independent per operation type
// ─────────────────────────────────────────────────────────────────────────────

/// Pausing only release does NOT block lock operations (even with open circuit).
/// We can't easily test a successful lock here (no token mock), but we can
/// confirm the circuit error, not a pause error, surfaces.
#[test]
fn test_release_pause_does_not_block_lock_when_circuit_open() {
    // NOTE: lock_program_funds does NOT check the circuit breaker in its
    // current implementation, so this test verifies orthogonality differently:
    // we confirm that pausing *release* doesn't bleed into payout operations
    // beyond what's expected. Here we verify payout sees the circuit, not pause.
    let TestSetup {
        env,
        client,
        admin,
        payout_key,
        recipient,
        ..
    } = setup();

    open_circuit(&client, &admin);
    // Only lock is paused — release is not
    client.set_paused(&Some(true), &Some(false), &Some(false), &None, &None);

    // Payout should fail with circuit error (release not paused)
    assert_contract_error!(
        client.try_single_payout_by(&payout_key, &recipient, &100i128, &None),
        ContractError::CircuitBreakerOpen
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests: Closed circuit + no pause = no protection-layer interference
// ─────────────────────────────────────────────────────────────────────────────

/// With no protection layers active, an operation reaches business-logic
/// validation (here it will fail with "Program not initialized" or balance
/// error, NOT a protection-layer error). This confirms the layers are
/// transparent when inactive.
#[test]
fn test_no_protection_layers_active_reaches_business_logic() {
    let TestSetup {
        env,
        client,
        payout_key,
        recipient,
        ..
    } = setup();

    // Ensure all protection layers are inactive
    assert_circuit_closed(&client);
    client.set_paused(&Some(false), &Some(false), &Some(false), &None, &None);

    // No funds locked → should reach balance check
    assert_contract_error!(
        client.try_single_payout_by(&payout_key, &recipient, &1i128, &None),
        ContractError::InsufficientBalance
    );
}
