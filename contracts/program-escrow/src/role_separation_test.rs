//! Test module for role separation and controller rotation functionality

use super::*;
use crate::test_support::setup_program;
use soroban_sdk::{
    testutils::{Address as _, Events, Ledger, MockAuth, MockAuthInvoke},
    Address, Env, IntoVal,
};

/// Set up a contract with a contract admin that is different from the
/// program's controller (`authorized_payout_key`).
fn setup_distinct_admin_and_controller(
    env: &Env,
) -> (ProgramEscrowContractClient<'static>, Address, Address, Address) {
    env.mock_all_auths();

    let contract_id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(env, &contract_id);

    let contract_admin = Address::generate(env);
    let controller = Address::generate(env);
    let token_admin = Address::generate(env);
    let sac = env.register_stellar_asset_contract_v2(token_admin);
    let token_id = sac.address();

    let program_id = String::from_str(env, "role-sep-program");
    client.initialize_contract(&contract_admin);
    client.init_program(
        &program_id,
        &controller,
        &token_id,
        &controller,
        &None,
        &None,
    );
    client.publish_program(&program_id, &controller);

    (client, contract_admin, controller, token_id)
}

#[test]
fn test_role_management_schema_initialization() {
    let env = Env::default();
    let contract_id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);

    // Initialize contract - should set up role management schema
    client.initialize_contract(&admin);

    // Verify schema version is set
    let schema_version = client.get_role_mgmt_schema_ver();
    assert_eq!(schema_version, 1);
}

#[test]
fn test_admin_proposal_basic() {
    let env = Env::default();
    env.mock_all_auths();

    let contract_id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let new_admin = Address::generate(&env);

    // Initialize contract
    client.initialize_contract(&admin);

    // Test admin proposal
    client.propose_admin(&new_admin);

    // Verify events were emitted
    let events = env.events().all();
    assert!(events.len() >= 2); // init + propose
}

#[test]
fn test_controller_proposal_basic() {
    let env = Env::default();
    env.mock_all_auths();

    let contract_id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let token_admin = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(token_admin.clone());
    let token_id = sac.address();
    let program_id = String::from_str(&env, "test-program");
    let new_controller = Address::generate(&env);

    // Initialize program
    client.init_program(&program_id, &admin, &token_id, &admin, &None, &None);

    // Test controller proposal
    client.propose_controller(&program_id, &admin, &new_controller);

    // Verify events were emitted
    let events = env.events().all();
    assert!(events.len() >= 3); // init + publish + propose
}

#[test]
fn test_controller_rotation_accept_and_cancel() {
    let env = Env::default();
    let (client, controller, _token, _token_admin) = setup_program(&env, 0);
    let program_id = String::from_str(&env, "hack-2026");

    // Propose and accept a controller rotation.
    let new_controller = Address::generate(&env);
    env.ledger().with_mut(|li| li.timestamp = 1_000_000);
    client.propose_controller(&program_id, &controller, &new_controller);
    env.ledger()
        .with_mut(|li| li.timestamp = 1_000_000 + ROTATION_TIMELOCK_DELAY);
    client.accept_controller(&program_id);
    assert_eq!(
        client.get_program_info().authorized_payout_key,
        new_controller
    );

    // Propose another rotation and cancel it; the controller must not change.
    let cancelled_controller = Address::generate(&env);
    client.propose_controller(&program_id, &new_controller, &cancelled_controller);
    client.cancel_controller_rotation(&program_id, &new_controller);
    assert_eq!(
        client.get_program_info().authorized_payout_key,
        new_controller
    );
}

/// The contract admin cannot authorize a payout in place of the program's
/// controller. `single_payout` (without an explicit caller) requires the
/// controller's authorization.
#[test]
#[should_panic(expected = "Error(Auth, InvalidAction)")]
fn test_admin_cannot_act_as_controller() {
    let env = Env::default();
    let (client, contract_admin, _controller, _token_id) =
        setup_distinct_admin_and_controller(&env);

    let recipient = Address::generate(&env);
    let amount = 100i128;

    env.mock_auths(&[MockAuth {
        address: &contract_admin,
        invoke: &MockAuthInvoke {
            contract: &client.address,
            fn_name: "single_payout",
            args: (recipient.clone(), amount, Option::<String>::None).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    client.single_payout(&recipient, &amount, &None);
}

/// The program controller cannot act as the contract admin. Only the contract
/// admin may change the global rate-limit configuration.
#[test]
#[should_panic(expected = "Error(Auth, InvalidAction)")]
fn test_controller_cannot_act_as_admin() {
    let env = Env::default();
    let (client, _contract_admin, controller, _token_id) =
        setup_distinct_admin_and_controller(&env);

    env.mock_auths(&[MockAuth {
        address: &controller,
        invoke: &MockAuthInvoke {
            contract: &client.address,
            fn_name: "update_rate_limit_config",
            args: (3600u64, 10u32, 30u64).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    client.update_rate_limit_config(&3600, &10, &30);
}

/// Only the proposed controller can accept a pending controller rotation; the
/// contract admin cannot accept it on the controller's behalf.
#[test]
#[should_panic(expected = "Error(Auth, InvalidAction)")]
fn test_admin_cannot_accept_controller_rotation() {
    let env = Env::default();
    let (client, contract_admin, controller, _token_id) =
        setup_distinct_admin_and_controller(&env);
    let program_id = String::from_str(&env, "role-sep-program");
    let new_controller = Address::generate(&env);

    client.propose_controller(&program_id, &controller, &new_controller);

    env.mock_auths(&[MockAuth {
        address: &contract_admin,
        invoke: &MockAuthInvoke {
            contract: &client.address,
            fn_name: "accept_controller",
            args: (program_id.clone(),).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    client.accept_controller(&program_id);
}
