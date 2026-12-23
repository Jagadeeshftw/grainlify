//! Tests for deterministic error ordering and prioritization.
//!
//! ## Validation Precedence (enforced order)
//!
//! 1. Reentrancy guard (entrypoints that hold one)
//! 2. Contract / program initialized
//!    - Typed `ContractError::ProgramInitFailed` (100) on escrow/admin entrypoints
//!    - Claim helpers still trap with the legacy `"Program not initialized"` panic
//! 3. Program lifecycle: Draft programs must be published (`ProgramNotActive`, 107)
//! 4. Read-only mode (`InvalidState`, 14) on entrypoints that check it first
//! 5. Paused / maintenance (`Paused`, 3; `BatchError::FundsPaused` on batch entrypoints)
//! 6. Open dispute (`DisputeAlreadyOpen`, 600) on payout entrypoints
//! 7. Circuit breaker (`CircuitBreakerOpen`, 8xx) on payout entrypoints
//! 8. Authorization (`Unauthorized`, 1, or a host auth trap)
//! 9. Input validation (`InvalidAmount`, 2; `InvalidBatchSize`, 302; batch errors)
//! 10. Business logic (spend limits, insufficient balance, fees)
//!
//! When multiple error conditions apply simultaneously, the contract must always
//! return the highest-priority error, making behavior predictable across versions.
//! Entrypoint-specific ordering is documented in `ERROR_CODES.md`.

#![cfg(test)]

use crate::errors::ContractError;
use crate::{
    BatchError, LockItem, ProgramEscrowContract, ProgramEscrowContractClient, ReleaseItem,
};
use soroban_sdk::{
    testutils::Address as _,
    token, vec, Address, Env, String,
};

struct TestCtx {
    env: Env,
    client: ProgramEscrowContractClient<'static>,
    admin: Address,
    token: Address,
    token_admin: token::StellarAssetClient<'static>,
}

impl TestCtx {
    fn new() -> Self {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, ProgramEscrowContract);
        let client = ProgramEscrowContractClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let token_admin_addr = Address::generate(&env);
        let sac = env.register_stellar_asset_contract_v2(token_admin_addr);
        let token = sac.address();
        let token_admin = token::StellarAssetClient::new(&env, &token);
        Self {
            env,
            client,
            admin,
            token,
            token_admin,
        }
    }

    fn init_contract(&self) {
        self.client.initialize_contract(&self.admin);
    }

    fn setup_draft(&self) -> String {
        self.init_contract();
        let program_id = String::from_str(&self.env, "test-program");
        self.client.initialize_program(
            &program_id,
            &self.admin,
            &self.token,
            &self.admin,
            &None,
            &None,
        );
        program_id
    }

    fn setup_active(&self) -> String {
        let program_id = self.setup_draft();
        self.client.publish_program(&program_id, &self.admin);
        program_id
    }

    fn fund(&self, amount: i128) {
        self.token_admin.mint(&self.client.address, &amount);
        self.client.lock_program_funds(&amount);
    }

    fn open_circuit(&self) {
        self.client
            .configure_circuit_breaker(&self.admin, &1, &1, &10, &0);
        self.client.emergency_open_circuit(&self.admin);
    }
}

macro_rules! assert_contract_error {
    ($result:expr, $expected:expr) => {{
        let result = $result;
        assert!(
            matches!(&result, Err(Ok(err)) if err.get_code() == $expected as u32),
            "expected {:?} (code {}), got: {:?}",
            $expected,
            $expected as u32,
            result
        );
    }};
}

// ── lock_program_funds ────────────────────────────────────────────────────────

/// Guard 2 beats guard 5: uninitialized wins over an invalid amount.
#[test]
fn test_lock_not_initialized_beats_invalid_amount() {
    let ctx = TestCtx::new();
    let result = ctx.client.try_lock_program_funds(&0);
    assert_contract_error!(result, ContractError::ProgramInitFailed);
}

/// Guard 2 beats guard 5 (operational state): no PROGRAM_DATA wins over pause.
#[test]
fn test_lock_not_initialized_beats_paused() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    ctx.client
        .set_paused(&Some(true), &None, &None, &None, &None);
    let result = ctx.client.try_lock_program_funds(&100);
    assert_contract_error!(result, ContractError::ProgramInitFailed);
}

/// Guard 5 (operational state) beats guard 9 (input): paused wins over amount=0.
#[test]
fn test_lock_paused_beats_invalid_amount() {
    let ctx = TestCtx::new();
    ctx.setup_draft();
    ctx.client
        .set_paused(&Some(true), &None, &None, &None, &None);
    let result = ctx.client.try_lock_program_funds(&0);
    assert_contract_error!(result, ContractError::Paused);
}

/// Maintenance mode is folded into the lock-pause guard and beats invalid input.
#[test]
fn test_lock_maintenance_beats_invalid_amount() {
    let ctx = TestCtx::new();
    ctx.setup_draft();
    ctx.client.set_maintenance_mode(&true);
    let result = ctx.client.try_lock_program_funds(&0);
    assert_contract_error!(result, ContractError::Paused);
}

/// Guard 9 (amount validation) fires after all higher-priority checks pass.
#[test]
fn test_lock_invalid_amount_after_all_higher_checks_pass() {
    let ctx = TestCtx::new();
    ctx.setup_draft();
    let result = ctx.client.try_lock_program_funds(&0);
    assert_contract_error!(result, ContractError::InvalidAmount);
}

// ── lock_program_funds_v2 ─────────────────────────────────────────────────────

/// Guard 4 (read-only) beats guard 9 (amount validation).
#[test]
fn test_lock_v2_read_only_beats_invalid_amount() {
    let ctx = TestCtx::new();
    let program_id = ctx.setup_active();
    ctx.client.set_read_only_mode(&true, &None);
    let result = ctx.client.try_lock_program_funds_v2(&program_id, &0);
    assert_contract_error!(result, ContractError::InvalidState);
}

/// Guard 9 (amount validation) beats guard 2b (program lookup by id).
#[test]
fn test_lock_v2_invalid_amount_beats_missing_program() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    let missing = String::from_str(&ctx.env, "missing");
    let result = ctx.client.try_lock_program_funds_v2(&missing, &0);
    assert_contract_error!(result, ContractError::InvalidAmount);
}

// ── batch_payout ──────────────────────────────────────────────────────────────

/// Guard 2 beats guard 5: uninitialized wins over paused.
#[test]
fn test_batch_payout_not_initialized_beats_paused() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_batch_payout(&vec![&ctx.env, recipient], &vec![&ctx.env, 0i128]);
    assert_contract_error!(result, ContractError::ProgramInitFailed);
}

/// Guard 2 beats guard 9: uninitialized wins over empty batch.
#[test]
fn test_batch_payout_not_initialized_beats_empty_batch() {
    let ctx = TestCtx::new();
    let result = ctx
        .client
        .try_batch_payout(&vec![&ctx.env], &vec![&ctx.env]);
    assert_contract_error!(result, ContractError::ProgramInitFailed);
}

/// Guard 3 (lifecycle) beats guard 5: Draft wins over paused.
#[test]
fn test_batch_payout_draft_beats_paused() {
    let ctx = TestCtx::new();
    ctx.setup_draft();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_batch_payout(&vec![&ctx.env, recipient], &vec![&ctx.env, 100i128]);
    assert_contract_error!(result, ContractError::ProgramNotActive);
}

/// Guard 5 beats guard 9: paused wins over invalid zero amount.
#[test]
fn test_batch_payout_paused_beats_invalid_input() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_batch_payout(&vec![&ctx.env, recipient], &vec![&ctx.env, 0i128]);
    assert_contract_error!(result, ContractError::Paused);
}

/// Guard 5 beats guard 8: paused wins over unauthorized caller.
#[test]
fn test_batch_payout_paused_beats_unauthorized() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let outsider = Address::generate(&ctx.env);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_batch_payout_by(&outsider, &vec![&ctx.env, recipient], &vec![&ctx.env, 100i128]);
    assert_contract_error!(result, ContractError::Paused);
}

/// Guard 9 (empty batch) fires after all higher-priority checks pass.
#[test]
fn test_batch_payout_empty_batch_after_higher_checks_pass() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    let result = ctx
        .client
        .try_batch_payout(&vec![&ctx.env], &vec![&ctx.env]);
    assert_contract_error!(result, ContractError::InvalidBatchSize);
}

/// Guard 9 (length mismatch) fires after higher-priority checks pass.
#[test]
fn test_batch_payout_length_mismatch_after_higher_checks_pass() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    let recipients = vec![
        &ctx.env,
        Address::generate(&ctx.env),
        Address::generate(&ctx.env),
    ];
    let amounts = vec![&ctx.env, 500i128];
    let result = ctx.client.try_batch_payout(&recipients, &amounts);
    assert_contract_error!(result, ContractError::InvalidAmount);
}

/// Guard 10 (insufficient balance) fires after all higher-priority checks pass.
#[test]
fn test_batch_payout_insufficient_balance_after_higher_checks_pass() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.fund(1_000);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_batch_payout(&vec![&ctx.env, recipient], &vec![&ctx.env, 999_999i128]);
    assert_contract_error!(result, ContractError::InsufficientBalance);
}

// ── single_payout ─────────────────────────────────────────────────────────────

/// Guard 2 beats guard 5: uninitialized wins over paused.
#[test]
fn test_single_payout_not_initialized_beats_paused() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_single_payout(&recipient, &100, &None);
    assert_contract_error!(result, ContractError::ProgramInitFailed);
}

/// Guard 2 beats guard 9: uninitialized wins over invalid amount.
#[test]
fn test_single_payout_not_initialized_beats_invalid_amount() {
    let ctx = TestCtx::new();
    let recipient = Address::generate(&ctx.env);
    let result = ctx.client.try_single_payout(&recipient, &0, &None);
    assert_contract_error!(result, ContractError::ProgramInitFailed);
}

/// Guard 3 (lifecycle) beats guard 5: Draft wins over paused.
#[test]
fn test_single_payout_draft_beats_paused() {
    let ctx = TestCtx::new();
    ctx.setup_draft();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_single_payout(&recipient, &100, &None);
    assert_contract_error!(result, ContractError::ProgramNotActive);
}

/// Guard 5 beats guard 9: paused wins over invalid amount.
#[test]
fn test_single_payout_paused_beats_invalid_amount() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let recipient = Address::generate(&ctx.env);
    let result = ctx.client.try_single_payout(&recipient, &0, &None);
    assert_contract_error!(result, ContractError::Paused);
}

/// Guard 5 beats guard 8: paused wins over unauthorized caller.
#[test]
fn test_single_payout_paused_beats_unauthorized() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let outsider = Address::generate(&ctx.env);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_single_payout_by(&outsider, &recipient, &100, &None);
    assert_contract_error!(result, ContractError::Paused);
}

/// Guard 6 beats guard 8/9: open dispute wins over unauthorized + zero amount.
#[test]
fn test_single_payout_dispute_beats_unauthorized_and_invalid_amount() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.client
        .open_dispute(&String::from_str(&ctx.env, "hold"));
    let outsider = Address::generate(&ctx.env);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_single_payout_by(&outsider, &recipient, &0, &None);
    assert_contract_error!(result, ContractError::DisputeAlreadyOpen);
}

/// Guard 5 beats guard 6: paused wins over open dispute.
#[test]
fn test_single_payout_paused_beats_dispute() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.client
        .open_dispute(&String::from_str(&ctx.env, "hold"));
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_single_payout(&recipient, &100, &None);
    assert_contract_error!(result, ContractError::Paused);
}

/// Guard 5 beats guard 7: paused wins over an open circuit breaker.
#[test]
fn test_single_payout_paused_beats_circuit_breaker() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.open_circuit();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_single_payout(&recipient, &100, &None);
    assert_contract_error!(result, ContractError::Paused);
}

/// Guard 7 beats guard 8: open circuit wins over unauthorized caller.
#[test]
fn test_single_payout_circuit_breaker_beats_unauthorized() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.open_circuit();
    let outsider = Address::generate(&ctx.env);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_single_payout_by(&outsider, &recipient, &0, &None);
    assert_contract_error!(result, ContractError::CircuitBreakerOpen);
}

/// Guard 8 beats guard 9: unauthorized wins over invalid amount.
#[test]
fn test_single_payout_unauthorized_beats_invalid_amount() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    let outsider = Address::generate(&ctx.env);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_single_payout_by(&outsider, &recipient, &0, &None);
    assert_contract_error!(result, ContractError::Unauthorized);
}

/// Guard 9 (invalid amount) fires after all higher-priority checks pass.
#[test]
fn test_single_payout_invalid_amount_after_higher_checks_pass() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    let recipient = Address::generate(&ctx.env);
    let result = ctx.client.try_single_payout(&recipient, &0, &None);
    assert_contract_error!(result, ContractError::InvalidAmount);
}

/// Guard 10 (insufficient balance) fires after all higher-priority checks pass.
#[test]
fn test_single_payout_insufficient_balance_after_higher_checks_pass() {
    let ctx = TestCtx::new();
    ctx.setup_active();
    ctx.fund(500);
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_single_payout(&recipient, &999_999, &None);
    assert_contract_error!(result, ContractError::InsufficientBalance);
}

// ── batch_lock / batch_release ────────────────────────────────────────────────

/// Guard 5 beats guard 9: paused wins over empty batch in batch_lock.
#[test]
fn test_batch_lock_paused_beats_empty_batch() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    ctx.client
        .set_paused(&Some(true), &None, &None, &None, &None);
    let items: soroban_sdk::Vec<LockItem> = soroban_sdk::Vec::new(&ctx.env);
    let result = ctx.client.try_batch_lock(&items);
    assert!(
        matches!(result, Err(Ok(BatchError::FundsPaused))),
        "expected BatchError::FundsPaused, got: {:?}",
        result
    );
}

/// Guard 5 beats guard 9: paused wins over empty batch in batch_release.
#[test]
fn test_batch_release_paused_beats_empty_batch() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let items: soroban_sdk::Vec<ReleaseItem> = soroban_sdk::Vec::new(&ctx.env);
    let result = ctx.client.try_batch_release(&items);
    assert!(
        matches!(result, Err(Ok(BatchError::FundsPaused))),
        "expected BatchError::FundsPaused, got: {:?}",
        result
    );
}

// ── schedules ─────────────────────────────────────────────────────────────────

/// Guard 3 (lifecycle) beats guard 9: Draft wins over invalid amount.
#[test]
fn test_create_schedule_draft_beats_invalid_amount() {
    let ctx = TestCtx::new();
    ctx.setup_draft();
    let recipient = Address::generate(&ctx.env);
    let result = ctx.client.try_create_program_release_schedule(
        &recipient,
        &0,
        &(ctx.env.ledger().timestamp() + 1_000),
    );
    assert_contract_error!(result, ContractError::ProgramNotActive);
}

/// Guard 3 (lifecycle) beats guard 10: Draft wins over missing schedule.
#[test]
fn test_release_manual_draft_beats_schedule_not_found() {
    let ctx = TestCtx::new();
    ctx.setup_draft();
    let result = ctx
        .client
        .try_release_program_schedule_manual(&999);
    assert_contract_error!(result, ContractError::ProgramNotActive);
}

// ── claims ────────────────────────────────────────────────────────────────────

/// Guard 5 (release paused) beats claim initialization and input validation.
#[test]
fn test_create_pending_claim_paused_beats_init_and_input() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let missing = String::from_str(&ctx.env, "missing");
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_create_pending_claim(&missing, &recipient, &0, &0);
    assert_contract_error!(result, ContractError::Paused);
}

/// Guard 5 (release paused) beats claim lookup.
#[test]
fn test_execute_claim_paused_beats_claim_not_found() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    ctx.client
        .set_paused(&None, &Some(true), &None, &None, &None);
    let missing = String::from_str(&ctx.env, "missing");
    let recipient = Address::generate(&ctx.env);
    let result = ctx
        .client
        .try_execute_claim(&missing, &999, &recipient);
    assert_contract_error!(result, ContractError::Paused);
}

/// Guard 5 (refund paused) beats claim authorization and lookup.
#[test]
fn test_cancel_claim_paused_beats_claim_not_found() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    ctx.client
        .set_paused(&None, &None, &Some(true), &None, &None);
    let missing = String::from_str(&ctx.env, "missing");
    let result = ctx
        .client
        .try_cancel_claim(&missing, &999, &ctx.admin);
    assert_contract_error!(result, ContractError::Paused);
}

// ── admin / configuration ─────────────────────────────────────────────────────

/// Guard 2 beats guard 9: uninitialized wins over invalid fee rate.
#[test]
fn test_update_fee_config_uninitialized_beats_invalid_fee_rate() {
    let ctx = TestCtx::new();
    let result = ctx.client.try_update_fee_config(
        &Some(2_000),
        &None,
        &None,
        &None,
        &None,
        &None,
        &None,
    );
    assert_contract_error!(result, ContractError::ProgramInitFailed);
}

/// Guard 2 beats guard 9: duplicate program wins over token allowlist rejection.
#[test]
fn test_initialize_program_duplicate_beats_token_not_allowed() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    ctx.client.add_allowed_token(&ctx.token);
    let program_id = String::from_str(&ctx.env, "allowed-program");
    ctx.client.initialize_program(
        &program_id,
        &ctx.admin,
        &ctx.token,
        &ctx.admin,
        &None,
        &None,
    );
    let disallowed = Address::generate(&ctx.env);
    let result = ctx.client.try_initialize_program(
        &program_id,
        &ctx.admin,
        &disallowed,
        &ctx.admin,
        &None,
        &None,
    );
    assert_contract_error!(result, ContractError::ProgramAlreadyExists);
}

/// Guard 2b beats guard 8: missing program wins over unauthorized caller.
#[test]
fn test_publish_program_missing_beats_unauthorized() {
    let ctx = TestCtx::new();
    ctx.init_contract();
    let missing = String::from_str(&ctx.env, "missing");
    let outsider = Address::generate(&ctx.env);
    let result = ctx.client.try_publish_program(&missing, &outsider);
    assert_contract_error!(result, ContractError::ProgramNotFound);
}

/// Guard 2 beats guard 6: uninitialized wins over no active dispute.
#[test]
fn test_resolve_dispute_uninitialized_beats_no_active_dispute() {
    let ctx = TestCtx::new();
    let result = ctx
        .client
        .try_resolve_dispute(&String::from_str(&ctx.env, "notes"));
    assert_contract_error!(result, ContractError::ProgramInitFailed);
}

/// Guard 2 beats guard 9: uninitialized admin wins over pause validation.
#[test]
fn test_set_paused_uninitialized_beats_validation() {
    let ctx = TestCtx::new();
    let result = ctx
        .client
        .try_set_paused(&Some(true), &None, &None, &None, &None);
    assert_contract_error!(result, ContractError::ProgramInitFailed);
}
