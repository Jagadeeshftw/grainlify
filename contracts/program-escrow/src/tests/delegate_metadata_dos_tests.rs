#![cfg(test)]

extern crate std;

use crate::{
    errors::ContractError, ProgramEscrowContract, ProgramEscrowContractClient, ProgramMetadata,
    ProgramMetadataField, DELEGATE_META_MAX_OPS_PER_WINDOW, DELEGATE_META_RATE_LIMIT_WINDOW,
    DELEGATE_PERMISSION_UPDATE_META, MAX_PROGRAM_METADATA_CUSTOM_FIELDS,
};
use soroban_sdk::{
    testutils::{Address as _, Ledger},
    Address, Env, Error, String, Vec,
};

fn setup_env<'a>(
    env: &'a Env,
) -> (ProgramEscrowContractClient<'a>, Address, Address, String) {
    env.mock_all_auths();

    let contract_id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(env, &contract_id);

    let admin = Address::generate(env);
    let token = Address::generate(env);

    client.initialize_contract(&admin);

    let program_id = String::from_str(env, "TEST_PROG");
    let payout_key = Address::generate(env);

    // Admin initializes the program
    client.init_program(&program_id, &payout_key, &token, &payout_key, &None, &None);

    // Publish the program so it moves from Draft to Active
    client.publish_program(&program_id, &payout_key);

    (client, admin, payout_key, program_id)
}

fn metadata_with_fields(env: &Env, count: u32) -> ProgramMetadata {
    let mut custom_fields = Vec::new(env);
    for _ in 0..count {
        custom_fields.push_back(ProgramMetadataField {
            key: String::from_str(env, "key"),
            value: String::from_str(env, "val"),
        });
    }
    ProgramMetadata {
        program_name: Some(String::from_str(env, "Test Name")),
        program_type: None,
        ecosystem: None,
        tags: Vec::new(env),
        start_date: None,
        end_date: None,
        custom_fields,
    }
}

#[test]
fn test_delegate_rate_limit_engages() {
    let env = Env::default();
    let (client, _admin, payout_key, program_id) = setup_env(&env);

    // Set up a delegate with metadata update permission
    let delegate = Address::generate(&env);
    client.set_program_delegate(
        &program_id,
        &payout_key,
        &delegate,
        &DELEGATE_PERMISSION_UPDATE_META,
    );

    let metadata = metadata_with_fields(&env, 0);

    // The rolling-window budget allows this many updates in one window.
    for _ in 0..DELEGATE_META_MAX_OPS_PER_WINDOW {
        client.update_program_metadata_by(&program_id, &delegate, &metadata);
    }

    // The next update in the same window fails with a typed error.
    let result = client.try_update_program_metadata_by(&program_id, &delegate, &metadata);
    let expected = Error::from_contract_error(ContractError::InvalidState as u32);
    assert!(
        matches!(result, Err(Ok(e)) if e == expected),
        "expected ContractError::InvalidState, got: {:?}",
        result
    );

    // Advance past the rolling window; updates are accepted again.
    env.ledger()
        .set_timestamp(env.ledger().timestamp() + DELEGATE_META_RATE_LIMIT_WINDOW + 1);

    client.update_program_metadata_by(&program_id, &delegate, &metadata);
}

#[test]
fn test_admin_bypasses_rate_limit() {
    let env = Env::default();
    let (client, admin, _payout_key, program_id) = setup_env(&env);

    // An admin is always allowed to update metadata regardless of window budget.
    let metadata = metadata_with_fields(&env, 0);

    for _ in 0..(DELEGATE_META_MAX_OPS_PER_WINDOW + 5) {
        client.update_program_metadata_by(&program_id, &admin, &metadata);
    }
}

#[test]
fn test_custom_fields_size_cap() {
    let env = Env::default();
    let (client, _admin, payout_key, program_id) = setup_env(&env);

    let delegate = Address::generate(&env);
    client.set_program_delegate(
        &program_id,
        &payout_key,
        &delegate,
        &DELEGATE_PERMISSION_UPDATE_META,
    );

    // One field above the documented maximum is rejected with a typed error.
    let metadata = metadata_with_fields(&env, MAX_PROGRAM_METADATA_CUSTOM_FIELDS + 1);

    let result = client.try_update_program_metadata_by(&program_id, &delegate, &metadata);
    let expected = Error::from_contract_error(ContractError::MetadataUpdateFailed as u32);
    assert!(
        matches!(result, Err(Ok(e)) if e == expected),
        "expected ContractError::MetadataUpdateFailed, got: {:?}",
        result
    );
}
