#![cfg(test)]
use crate::ProgramEscrowContract;
use crate::ProgramEscrowContractClient;
use soroban_sdk::{testutils::Address as _, Address, Env, String};

fn setup_allowance_env<'a>(
    env: &Env,
) -> (
    ProgramEscrowContractClient<'a>,
    Address,
    Address,
    soroban_sdk::token::Client<'a>,
    soroban_sdk::token::StellarAssetClient<'a>,
    Address,
) {
    env.mock_all_auths();

    let admin = Address::generate(env);
    let token_admin = Address::generate(env);

    #[allow(deprecated)]
    let token_address = env.register_stellar_asset_contract(token_admin.clone());

    let token_admin_client = soroban_sdk::token::StellarAssetClient::new(env, &token_address);
    let token_client = soroban_sdk::token::Client::new(env, &token_address);

    let contract_id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(&env, &contract_id);

    let program_id = String::from_str(&env, "prog_allowance");
    let creator = Address::generate(&env);
    let depositor = Address::generate(&env);

    client.initialize_program(
        &program_id,
        &admin,
        &token_address,
        &creator,
        &None,
        &None,
    );
    client.publish_program(&program_id, &admin);
    let client = ProgramEscrowContractClient::new(env, &contract_id);

    let program_id = String::from_str(env, "prog_allowance");
    let creator = Address::generate(env);
    let depositor = Address::generate(env);

    client.initialize_program(&program_id, &admin, &token_address, &creator, &None, &None);
    client.publish_program(&program_id, &admin);

    (
        client,
        admin,
        depositor,
        token_client,
        token_admin_client,
        token_address,
    )
}

#[test]
fn test_lock_program_funds_from_allowance() {
    let env = Env::default();
    let (client, _admin, depositor, token_client, token_admin_client, _token_address) =
        setup_allowance_env(&env);

    token_admin_client.mint(&depositor, &100_000);

    // Approve the contract to spend the depositor's tokens.
    // 200_u32 is the expiration ledger.
    token_client.approve(&depositor, &client.address, &50_000, &200_u32);

    let data = client.lock_program_funds_from(&50_000, &depositor);

    assert_eq!(data.total_funds, 50_000);
    assert_eq!(data.remaining_balance, 50_000);
    assert_eq!(token_client.balance(&client.address), 50_000);
    assert_eq!(token_client.balance(&depositor), 50_000);
}

#[test]
fn test_lock_program_funds_from_allowance_exceeded_returns_typed_error() {
    let env = Env::default();
    let (client, _admin, depositor, token_client, token_admin_client, _token_address) =
        setup_allowance_env(&env);

    token_admin_client.mint(&depositor, &100_000);
    token_client.approve(&depositor, &client.address, &10_000, &200_u32);

    let result = client.try_lock_program_funds_from(&50_000, &depositor);
    match result {
        Err(Ok(error)) => assert_eq!(
            error.get_code(),
            crate::errors::ContractError::TokenTransferFailed as u32,
            "allowance-exceeded transfer_from must return ContractError::TokenTransferFailed"
        ),
        _ => panic!("expected ContractError::TokenTransferFailed"),
    }

    let info = client.get_program_info();
    assert_eq!(info.total_funds, 0);
    assert_eq!(info.remaining_balance, 0);
    assert_eq!(token_client.balance(&depositor), 100_000);
    assert_eq!(token_client.balance(&client.address), 0);
}

#[test]
fn test_lock_program_funds_from_paused_returns_typed_error() {
    let env = Env::default();
    let (client, _admin, depositor, token_client, token_admin_client, _token_address) =
        setup_allowance_env(&env);

    token_admin_client.mint(&depositor, &100_000);
    token_client.approve(&depositor, &client.address, &50_000, &200_u32);
    client.set_paused(&Some(true), &None, &None, &None, &None);

    let result = client.try_lock_program_funds_from(&50_000, &depositor);
    match result {
        Err(Ok(error)) => assert_eq!(
            error.get_code(),
            crate::errors::ContractError::Paused as u32,
            "lock while paused must return ContractError::Paused"
        ),
        _ => panic!("expected ContractError::Paused"),
    }

    let info = client.get_program_info();
    assert_eq!(info.total_funds, 0);
    assert_eq!(info.remaining_balance, 0);
    assert_eq!(token_client.balance(&client.address), 0);
}
