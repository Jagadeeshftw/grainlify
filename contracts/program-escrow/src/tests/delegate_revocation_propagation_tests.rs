#![cfg(test)]

extern crate std;

use crate::{
    ProgramDelegateInfo, ProgramEscrowContract, ProgramEscrowContractClient,
    DELEGATE_PERMISSION_RELEASE,
};
use soroban_sdk::{
    testutils::Address as _, token, vec, Address, Env, String, Vec,
};

pub struct Ctx<'a> {
    pub env: Env,
    pub client: ProgramEscrowContractClient<'a>,
    pub token_id: Address,
    pub admin: Address,
    pub payout_key: Address,
    pub delegate: Address,
}

pub fn setup<'a>(env: &'a Env) -> Ctx<'a> {
    env.mock_all_auths();

    let admin = Address::generate(env);
    let token_admin = Address::generate(env);
    let token_id = env
        .register_stellar_asset_contract_v2(token_admin.clone())
        .address();

    let contract_id = env.register_contract(None, ProgramEscrowContract);
    let client = ProgramEscrowContractClient::new(env, &contract_id);
    client.initialize_contract(&admin);

    let payout_key = Address::generate(env);
    let delegate = Address::generate(env);

    let prog_id = String::from_str(env, "PROG-REVOKE");

    token::StellarAssetClient::new(env, &token_id).mint(&payout_key, &1000);

    client.init_program(
        &prog_id,
        &payout_key,
        &token_id,
        &payout_key,
        &Some(1000),
        &None,
    );
    client.publish_program(&prog_id, &payout_key);

    Ctx {
        env: env.clone(),
        client,
        token_id,
        admin,
        payout_key,
        delegate,
    }
}

#[test]
fn test_emergency_revoke_propagates_immediately() {
    let env = Env::default();
    let ctx = setup(&env);
    let prog_id = String::from_str(&ctx.env, "PROG-REVOKE");

    // Set delegate with payout (release) permission.
    ctx.client.set_program_delegate(
        &prog_id,
        &ctx.payout_key,
        &ctx.delegate,
        &DELEGATE_PERMISSION_RELEASE,
    );

    // Ensure delegate is present in query.
    let delegates = ctx.client.query_all_delegates(&prog_id);
    assert_eq!(delegates.len(), 1);
    assert_eq!(delegates.get(0).unwrap().delegate.unwrap(), ctx.delegate);

    // The delegate can pay before revocation.
    let first_recipient = Address::generate(&ctx.env);
    ctx.client.single_payout_by(
        &ctx.delegate,
        &first_recipient,
        &100,
        &None,
    );

    // Emergency revoke.
    ctx.client.emergency_revoke_delegate(&prog_id, &ctx.delegate);

    // Same-ledger check: delegate is immediately absent from queries.
    let delegates_after = ctx.client.query_all_delegates(&prog_id);
    assert_eq!(
        delegates_after.len(),
        0,
        "Delegate must be immediately absent from queries"
    );

    // The revoked delegate's next single payout fails in the same ledger.
    let recipient = Address::generate(&ctx.env);
    let res = ctx.client.try_single_payout_by(
        &ctx.delegate,
        &recipient,
        &100,
        &None,
    );
    assert!(
        res.is_err(),
        "In-flight payout must fail after revocation"
    );

    // The revoked delegate's next batch payout also fails in the same ledger.
    let recipients = vec![&ctx.env, recipient];
    let amounts = vec![&ctx.env, 100_i128];
    let res2 = ctx
        .client
        .try_batch_payout_by(&ctx.delegate, &recipients, &amounts);
    assert!(
        res2.is_err(),
        "In-flight batch payout must fail after revocation"
    );
}

pub mod test_facade {
    use crate::{ProgramDelegateInfo, ProgramEscrowContractClient};
    use soroban_sdk::{contract, contractimpl, Address, Env, String, Vec};

    #[contract]
    pub struct TestFacade;

    #[contractimpl]
    impl TestFacade {
        pub fn query_all_delegates(
            env: Env,
            program_contract: Address,
            program_id: String,
        ) -> Vec<ProgramDelegateInfo> {
            let client = ProgramEscrowContractClient::new(&env, &program_contract);
            client.query_all_delegates(&program_id)
        }
    }
}

use test_facade::{TestFacade, TestFacadeClient};

#[test]
fn test_emergency_revoke_propagates_to_facade_atomically() {
    let env = Env::default();
    let ctx = setup(&env);
    let prog_id = String::from_str(&ctx.env, "PROG-REVOKE");

    // Deploy facade.
    let facade_id = ctx.env.register_contract(None, TestFacade);
    let facade_client = TestFacadeClient::new(&ctx.env, &facade_id);

    // Set delegate.
    ctx.client.set_program_delegate(
        &prog_id,
        &ctx.payout_key,
        &ctx.delegate,
        &DELEGATE_PERMISSION_RELEASE,
    );

    // Check facade query.
    let delegates_before = facade_client.query_all_delegates(&ctx.client.address, &prog_id);
    assert_eq!(delegates_before.len(), 1);

    // Revoke.
    ctx.client.emergency_revoke_delegate(&prog_id, &ctx.delegate);

    // Facade must immediately see an empty list.
    let delegates_after = facade_client.query_all_delegates(&ctx.client.address, &prog_id);
    assert_eq!(
        delegates_after.len(),
        0,
        "Facade must reflect revocation immediately"
    );
}
