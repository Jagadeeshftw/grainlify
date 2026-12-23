#![cfg(test)]

use crate::errors::ContractError;
use crate::{
    ProgramEscrowContract, ProgramEscrowContractClient, ProgramPublishedEvent, ProgramStatus,
};
use soroban_sdk::{
    testutils::{Address as _, Events, Ledger},
    token, vec, Address, Env, IntoVal, String, Symbol, TryIntoVal,
};

fn create_token_contract<'a>(env: &Env, admin: &Address) -> token::Client<'a> {
    let token_contract = env.register_stellar_asset_contract_v2(admin.clone());
    let token_address = token_contract.address();
    token::Client::new(env, &token_address)
}

fn setup_test_env<'a>(
    env: &Env,
) -> (
    ProgramEscrowContractClient<'a>,
    Address,
    Address,
    token::Client<'a>,
    String,
) {
    let contract_id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(env, &contract_id);
    let admin = Address::generate(env);
    let payout_key = Address::generate(env);
    let token_admin = Address::generate(env);
    let token_client = create_token_contract(env, &token_admin);
    let program_id = String::from_str(env, "test-prog");

    env.mock_all_auths();

    // Initialize the contract first
    client.initialize_contract(&admin);

    client.init_program(
        &program_id,
        &payout_key,
        &token_client.address,
        &admin,
        &None,
        &None,
    );

    (client, admin, payout_key, token_client, program_id)
}

#[test]
fn test_program_starts_in_draft_status() {
    let env = Env::default();
    let (client, _admin, _payout_key, _token, _program_id) = setup_test_env(&env);

    let program_data = client.get_program_info();
    assert_eq!(program_data.status, ProgramStatus::Draft);
}

#[test]
#[should_panic]
fn test_lock_fails_in_draft_status() {
    let env = Env::default();
    let (client, _admin, _payout_key, _token, _program_id) = setup_test_env(&env);

    let depositor = Address::generate(&env);

    // Attempt to lock funds while the program is still a Draft.
    let result = client.try_lock_program_funds_from(&1000, &depositor);
    match result {
        Err(Ok(error)) => assert_eq!(error.get_code(), ContractError::ProgramNotActive as u32),
        _ => panic!("expected ContractError::ProgramNotActive"),
    }
}

#[test]
#[should_panic]
fn test_single_payout_fails_in_draft_status() {
    let env = Env::default();
    let (client, _admin, _payout_key, _token, _program_id) = setup_test_env(&env);

    let recipient = Address::generate(&env);
    let result = client.try_single_payout(&recipient, &100, &None);
    match result {
        Err(Ok(error)) => assert_eq!(error.get_code(), ContractError::ProgramNotActive as u32),
        _ => panic!("expected ContractError::ProgramNotActive"),
    }
}

#[test]
#[should_panic]
fn test_batch_payout_fails_in_draft_status() {
    let env = Env::default();
    let (client, _admin, _payout_key, _token, _program_id) = setup_test_env(&env);

    let recipient = Address::generate(&env);
    let result = client.try_batch_payout(&vec![&env, recipient], &vec![&env, 100]);
    match result {
        Err(Ok(error)) => assert_eq!(error.get_code(), ContractError::ProgramNotActive as u32),
        _ => panic!("expected ContractError::ProgramNotActive"),
    }
}

#[test]
#[should_panic]
fn test_create_schedule_fails_in_draft_status() {
    let env = Env::default();
    let (client, _admin, _payout_key, _token, _program_id) = setup_test_env(&env);

    let recipient = Address::generate(&env);
    let result = client.try_create_program_release_schedule(&recipient, &100, &1000);
    match result {
        Err(Ok(error)) => assert_eq!(error.get_code(), ContractError::ProgramNotActive as u32),
        _ => panic!("expected ContractError::ProgramNotActive"),
    }
}

#[test]
fn test_publish_program_success() {
    let env = Env::default();
    let (client, admin, _payout_key, _token, program_id) = setup_test_env(&env);

    env.ledger().with_mut(|li| {
        li.timestamp = 12345;
    });

    client.publish_program(&program_id, &admin);

    let program_data = client.get_program_info();
    assert_eq!(program_data.status, ProgramStatus::Active);

    // Verify event
    let events = env.events().all();
    let emitted = events.iter().last().unwrap();
    let topics = emitted.1;
    let topic_0: Symbol = topics.get(0).unwrap().into_val(&env);
    assert_eq!(topic_0, Symbol::new(&env, "PrgPub"));

    let data: ProgramPublishedEvent = emitted.2.try_into_val(&env).unwrap();
    assert_eq!(data.program_id, program_id);
    assert_eq!(data.publisher, admin);
    assert_eq!(data.timestamp, 12345);
    assert_eq!(data.version, 2);
}

#[test]
#[should_panic]
fn test_publish_already_active_fails() {
    let env = Env::default();
    let (client, admin, _payout_key, _token, program_id) = setup_test_env(&env);

    client.publish_program(&program_id, &admin);
    client.publish_program(&program_id, &admin); // Should panic
    let result = client.try_publish_program(&program_id, &admin);
    match result {
        Err(Ok(error)) => assert_eq!(error.get_code(), ContractError::InvalidState as u32),
        _ => panic!("expected ContractError::InvalidState"),
    }
}

#[test]
fn test_operations_succeed_after_publish() {
    let env = Env::default();
    let (client, admin, _payout_key, token, program_id) = setup_test_env(&env);

    client.publish_program(&program_id, &admin);

    let depositor = Address::generate(&env);
    let token_admin_client = soroban_sdk::token::StellarAssetClient::new(&env, &token.address);
    token_admin_client.mint(&depositor, &5000);

    // Approve the contract to spend depositor's tokens
    token.approve(&depositor, &client.address, &5000, &99999);

    // Now lock should work
    client.lock_program_funds_from(&5000, &depositor);

    let program_data = client.get_program_info();
    assert_eq!(program_data.remaining_balance, 5000);

    // Payout should work
    let recipient = Address::generate(&env);
    client.single_payout(&recipient, &1000, &None);
    assert_eq!(token.balance(&recipient), 1000);
}
