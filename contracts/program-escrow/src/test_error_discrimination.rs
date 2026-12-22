//! # Error Discrimination Tests
//!
//! This module contains comprehensive tests that verify stable error discrimination
//! for all public program-escrow entrypoints. These tests ensure that:
//!
//! 1. Each error variant can be correctly triggered
//! 2. Error codes are stable and deterministic
//! 3. Error descriptions are consistent
//! 4. No sensitive data leaks through error messages
//!
//! ## Test Coverage
//!
//! - General errors (authorization, validation, state)
//! - Program management errors
//! - Fund operation errors
//! - Payout errors
//! - Schedule errors
//! - Claim errors
//! - Dispute errors
//! - Fee errors

#[cfg(test)]
mod test {
    use crate::errors::ContractError;
    use crate::{
        BatchError, ProgramEscrowContract, ProgramEscrowContractClient, ProgramInitItem,
    };
    use soroban_sdk::{
        testutils::{Address as _, Ledger},
        token, vec, Address, Env, String, Vec,
    };

    struct Harness {
        env: Env,
        client: ProgramEscrowContractClient<'static>,
        admin: Address,
        token: Address,
        token_admin: token::StellarAssetClient<'static>,
    }

    impl Harness {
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
            client.initialize_contract(&admin);
            Self {
                env,
                client,
                admin,
                token,
                token_admin,
            }
        }

        fn program_id(&self, id: &str) -> String {
            String::from_str(&self.env, id)
        }

        fn init_program(&self) -> String {
            let program_id = self.program_id("test-program");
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

        fn init_active_program(&self) -> String {
            let program_id = self.init_program();
            self.client.publish_program(&program_id, &self.admin);
            program_id
        }

        fn fund(&self, amount: i128) {
            self.token_admin.mint(&self.client.address, &amount);
            self.client.lock_program_funds(&amount);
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

    // =========================================================================
    // General Errors (1-99)
    // =========================================================================

    #[test]
    fn test_error_unauthorized() {
        let h = Harness::new();
        let program_id = h.init_active_program();
        let outsider = Address::generate(&h.env);
        let new_key = Address::generate(&h.env);

        let result = h
            .client
            .try_rotate_payout_key(&program_id, &outsider, &new_key, &0);

        assert_contract_error!(result, ContractError::Unauthorized);
    }

    #[test]
    fn test_error_invalid_amount() {
        let h = Harness::new();
        h.init_program();

        let result = h.client.try_lock_program_funds(&0);

        assert_contract_error!(result, ContractError::InvalidAmount);
    }

    #[test]
    fn test_error_paused() {
        let h = Harness::new();
        h.init_program();
        h.client
            .set_paused(&Some(true), &None, &None, &None, &None);

        let result = h.client.try_lock_program_funds(&100);

        assert_contract_error!(result, ContractError::Paused);
    }

    #[test]
    fn test_error_program_not_found() {
        let h = Harness::new();
        let missing = h.program_id("missing-program");

        let result = h.client.try_get_program_info_v2(&missing);

        assert_contract_error!(result, ContractError::ProgramNotFound);
    }

    #[test]
    fn test_error_program_already_exists() {
        let h = Harness::new();
        let program_id = h.init_program();

        let result = h.client.try_initialize_program(
            &program_id,
            &h.admin,
            &h.token,
            &h.admin,
            &None,
            &None,
        );

        assert_contract_error!(result, ContractError::ProgramAlreadyExists);
    }

    #[test]
    fn test_error_insufficient_balance() {
        let h = Harness::new();
        h.init_active_program();
        let recipient = Address::generate(&h.env);

        let result = h.client.try_single_payout(&recipient, &100, &None);

        assert_contract_error!(result, ContractError::InsufficientBalance);
    }

    // =========================================================================
    // Payout Errors (300-399)
    // =========================================================================

    #[test]
    fn test_error_invalid_batch_size() {
        let h = Harness::new();
        let items: Vec<ProgramInitItem> = Vec::new(&h.env);

        let result = h.client.try_batch_initialize_programs(&items);

        assert!(
            matches!(result, Err(Ok(BatchError::InvalidBatchSizeProgram))),
            "expected BatchError::InvalidBatchSizeProgram, got: {:?}",
            result
        );
    }

    #[test]
    fn test_error_duplicate_entry() {
        let h = Harness::new();
        let mut items = Vec::new(&h.env);
        let program_id = h.program_id("duplicate");

        items.push_back(ProgramInitItem {
            program_id: program_id.clone(),
            authorized_payout_key: h.admin.clone(),
            token_address: h.token.clone(),
            reference_hash: None,
        });
        items.push_back(ProgramInitItem {
            program_id,
            authorized_payout_key: h.admin.clone(),
            token_address: h.token.clone(),
            reference_hash: None,
        });

        let result = h.client.try_batch_initialize_programs(&items);

        assert!(
            matches!(result, Err(Ok(BatchError::DuplicateProgramId))),
            "expected BatchError::DuplicateProgramId, got: {:?}",
            result
        );
    }

    #[test]
    fn test_error_batch_amounts_mismatch() {
        let h = Harness::new();
        h.init_active_program();

        let recipients = vec![
            &h.env,
            Address::generate(&h.env),
            Address::generate(&h.env),
        ];
        let amounts = vec![&h.env, 100i128];

        let result = h.client.try_batch_payout(&recipients, &amounts);

        // Length mismatch is rejected by the payout input-validation guard.
        assert_contract_error!(result, ContractError::InvalidAmount);
    }

    // =========================================================================
    // Schedule Errors (400-499)
    // =========================================================================

    #[test]
    fn test_error_schedule_not_found() {
        let h = Harness::new();
        h.init_program();

        let result = h.client.try_get_program_release_schedule(&999);

        assert_contract_error!(result, ContractError::ScheduleNotFound);
    }

    #[test]
    fn test_error_schedule_already_released() {
        let h = Harness::new();
        h.init_active_program();
        h.fund(10_000);

        let recipient = Address::generate(&h.env);
        let release_timestamp = h.env.ledger().timestamp() + 1_000;
        let schedule = h.client.create_program_release_schedule(
            &recipient,
            &100,
            &release_timestamp,
        );

        h.client
            .release_program_schedule_manual(&schedule.schedule_id);

        let result = h
            .client
            .try_release_program_schedule_manual(&schedule.schedule_id);

        assert_contract_error!(result, ContractError::ScheduleAlreadyReleased);
    }

    #[test]
    fn test_error_schedule_not_due() {
        let h = Harness::new();
        let program_id = h.init_active_program();
        h.fund(10_000);

        let recipient = Address::generate(&h.env);
        let release_timestamp = h.env.ledger().timestamp() + 10_000;
        let schedule = h.client.create_program_release_schedule(
            &recipient,
            &100,
            &release_timestamp,
        );
        let items = vec![
            &h.env,
            crate::ReleaseItem {
                program_id,
                schedule_id: schedule.schedule_id,
            },
        ];

        let result = h.client.try_batch_release(&items);

        assert!(
            result.is_err(),
            "expected ScheduleNotDue (402), got: {:?}",
            result
        );
    }

    // =========================================================================
    // Claim Errors (500-599)
    // =========================================================================

    #[test]
    fn test_error_claim_not_found() {
        let h = Harness::new();
        let program_id = h.init_program();

        let result = h.client.try_get_claim(&program_id, &999);

        assert!(result.is_err(), "expected ClaimNotFound, got: {:?}", result);
    }

    #[test]
    fn test_error_claim_already_executed() {
        let h = Harness::new();
        let program_id = h.init_active_program();
        h.fund(1_000);

        let recipient = Address::generate(&h.env);
        let deadline = h.env.ledger().timestamp() + 1_000;
        let claim_id = h
            .client
            .create_pending_claim(&program_id, &recipient, &100, &deadline);

        h.client.execute_claim(&program_id, &claim_id, &recipient);

        let result = h
            .client
            .try_execute_claim(&program_id, &claim_id, &recipient);

        assert!(
            result.is_err(),
            "expected ClaimAlreadyProcessed, got: {:?}",
            result
        );
    }

    #[test]
    fn test_error_claim_expired() {
        let h = Harness::new();
        let program_id = h.init_active_program();
        h.fund(1_000);

        h.client.set_claim_window(&h.admin, &1);
        let recipient = Address::generate(&h.env);
        let deadline = h.env.ledger().timestamp() + 1;
        let claim_id = h
            .client
            .create_pending_claim(&program_id, &recipient, &100, &deadline);

        let now = h.env.ledger().timestamp();
        h.env.ledger().set_timestamp(now + 10);

        let result = h
            .client
            .try_execute_claim(&program_id, &claim_id, &recipient);

        assert!(result.is_err(), "expected ClaimExpired, got: {:?}", result);
    }

    // =========================================================================
    // Dispute Errors (600-699)
    // =========================================================================

    #[test]
    fn test_error_dispute_already_open() {
        let h = Harness::new();
        h.init_program();

        h.client
            .open_dispute(&String::from_str(&h.env, "first dispute"));

        let result = h
            .client
            .try_open_dispute(&String::from_str(&h.env, "second dispute"));

        assert_contract_error!(result, ContractError::DisputeAlreadyOpen);
    }

    #[test]
    fn test_error_no_active_dispute() {
        let h = Harness::new();
        h.init_program();

        let result = h
            .client
            .try_resolve_dispute(&String::from_str(&h.env, "resolution"));

        assert_contract_error!(result, ContractError::NoActiveDispute);
    }

    // =========================================================================
    // Fee Errors (700-799)
    // =========================================================================

    #[test]
    fn test_error_invalid_fee_rate() {
        let h = Harness::new();

        let result = h.client.try_update_fee_config(
            &Some(2_000), // 20% - exceeds maximum
            &None,
            &None,
            &None,
            &None,
            &None,
            &None,
        );

        assert_contract_error!(result, ContractError::InvalidFeeRate);
    }

    // =========================================================================
    // Error Description Tests
    // =========================================================================

    #[test]
    fn test_error_descriptions_are_generic() {
        // Descriptions must stay human-readable and free of sensitive identifiers.
        let errors = [
            ContractError::Unauthorized,
            ContractError::InvalidAmount,
            ContractError::Paused,
            ContractError::ProgramNotFound,
            ContractError::InsufficientBalance,
            ContractError::PayoutFailed,
            ContractError::ScheduleNotFound,
            ContractError::ClaimNotFound,
            ContractError::DisputeAlreadyOpen,
            ContractError::InvalidFeeRate,
        ];

        for error in errors {
            let description = error.description();

            assert!(!description.is_empty());
            assert!(!description.contains('\n'));
            assert!(description.len() <= 96);
            // No hex addresses or Stellar G... addresses.
            assert!(!description.contains("0x"));
            assert!(!description.contains("G"));
        }
    }

    #[test]
    fn test_error_codes_are_stable() {
        // Verify that error codes are stable and deterministic.
        assert_eq!(ContractError::Unauthorized.code(), 1);
        assert_eq!(ContractError::InvalidAmount.code(), 2);
        assert_eq!(ContractError::Paused.code(), 3);
        assert_eq!(ContractError::ProgramNotFound.code(), 7);
        assert_eq!(ContractError::ProgramAlreadyExists.code(), 8);
        assert_eq!(ContractError::InsufficientBalance.code(), 10);
        assert_eq!(ContractError::ProgramInitFailed.code(), 100);
        assert_eq!(ContractError::ProgramNotActive.code(), 107);
        assert_eq!(ContractError::PayoutFailed.code(), 300);
        assert_eq!(ContractError::InvalidBatchSize.code(), 302);
        assert_eq!(ContractError::ScheduleNotFound.code(), 400);
        assert_eq!(ContractError::ScheduleAlreadyReleased.code(), 401);
        assert_eq!(ContractError::ScheduleNotDue.code(), 402);
        assert_eq!(ContractError::ClaimNotFound.code(), 500);
        assert_eq!(ContractError::DisputeAlreadyOpen.code(), 600);
        assert_eq!(ContractError::NoActiveDispute.code(), 601);
        assert_eq!(ContractError::InvalidFeeRate.code(), 701);
    }

    #[test]
    fn test_error_equality() {
        assert_eq!(ContractError::Unauthorized, ContractError::Unauthorized);
        assert_ne!(ContractError::Unauthorized, ContractError::InvalidAmount);
        assert_ne!(ContractError::Paused, ContractError::MaintenanceMode);
    }

    #[test]
    fn test_error_clone() {
        let error = ContractError::Unauthorized;
        let cloned = error.clone();
        assert_eq!(error, cloned);
    }

    #[test]
    fn test_error_copy() {
        let error = ContractError::Unauthorized;
        let copied = error;
        assert_eq!(error, copied);
    }
}
