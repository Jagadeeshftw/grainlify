#![cfg(test)]

/// Draft-state gate tests for bounty escrow.
///
/// Escrows in `Draft` must not release/refund until published by admin.
/// This module uses storage-injected Draft escrows so it does not depend on
/// lock-path semantics (out of scope for this issue).
extern crate std;

use crate::{
    BountyEscrowContract, BountyEscrowContractClient, DataKey, Error, Escrow, EscrowStatus,
};
use soroban_sdk::{
    testutils::{Address as _, Events, Ledger},
    token, vec, Address, Env, IntoVal, Symbol, TryIntoVal,
};

struct TestSetup<'a> {
    env: Env,
    admin: Address,
    depositor: Address,
    token: token::Client<'a>,
    token_admin: token::StellarAssetClient<'a>,
    escrow: BountyEscrowContractClient<'a>,
}

impl<'a> TestSetup<'a> {
    fn new() -> Self {
        let env = Env::default();
        env.mock_all_auths();

        let admin = Address::generate(&env);
        let depositor = Address::generate(&env);

        let token_admin = Address::generate(&env);
        let sac = env.register_stellar_asset_contract_v2(token_admin.clone());
        let token = token::Client::new(&env, &sac.address());
        let token_admin_client = token::StellarAssetClient::new(&env, &sac.address());
        let escrow = BountyEscrowContractClient::new(
            &env,
            &env.register_contract(None, BountyEscrowContract),
        );

        escrow.init(&admin, &token.address);
        token_admin_client.mint(&depositor, &10_000);

        Self {
            env,
            admin,
            depositor,
            token,
            token_admin: token_admin_client,
            escrow,
        }
    }

    fn inject_draft(&self, bounty_id: u64, amount: i128, deadline: u64) {
        let env = &self.env;
        let escrow_addr = self.escrow.address.clone();
        let depositor = self.depositor.clone();
        // Fund contract so publish/release/refund invariants see matching balance.
        self.token_admin.mint(&escrow_addr, &amount);
        env.as_contract(&escrow_addr, || {
            let draft = Escrow {
                depositor,
                amount,
                remaining_amount: amount,
                status: EscrowStatus::Draft,
                deadline,
                refund_history: vec![env],
                archived: false,
                archived_at: None,
            };
            env.storage()
                .persistent()
                .set(&DataKey::Escrow(bounty_id), &draft);

            let mut idx: soroban_sdk::Vec<u64> = env
                .storage()
                .persistent()
                .get(&DataKey::EscrowIndex)
                .unwrap_or(soroban_sdk::Vec::new(env));
            idx.push_back(bounty_id);
            env.storage().persistent().set(&DataKey::EscrowIndex, &idx);
        });
    }
}

#[test]
fn test_draft_escrow_release_is_blocked_until_publish() {
    let s = TestSetup::new();
    let bounty_id = 1u64;
    let amount = 1_000i128;
    let deadline = s.env.ledger().timestamp() + 1000;
    let contributor = Address::generate(&s.env);

    s.inject_draft(bounty_id, amount, deadline);
    assert_eq!(
        s.escrow.get_escrow_info(&bounty_id).status,
        EscrowStatus::Draft
    );

    let res = s.escrow.try_release_funds(&bounty_id, &contributor);
    assert_eq!(res, Err(Ok(Error::FundsNotLocked)));

    let info = s.escrow.get_escrow_info(&bounty_id);
    assert_eq!(info.status, EscrowStatus::Draft);
    assert_eq!(s.token.balance(&contributor), 0);
}

#[test]
fn test_draft_escrow_refund_is_blocked_until_publish() {
    let s = TestSetup::new();
    let bounty_id = 2u64;
    let amount = 1_000i128;
    let deadline = s.env.ledger().timestamp() + 1000;

    s.inject_draft(bounty_id, amount, deadline);
    s.env.ledger().set_timestamp(deadline + 1);

    let res = s.escrow.try_refund(&bounty_id);
    assert_eq!(res, Err(Ok(Error::FundsNotLocked)));

    let info = s.escrow.get_escrow_info(&bounty_id);
    assert_eq!(info.status, EscrowStatus::Draft);
    assert_eq!(s.token.balance(&s.depositor), 10_000);
}

#[test]
fn test_publish_transitions_draft_to_locked() {
    let s = TestSetup::new();
    let bounty_id = 3u64;
    let amount = 1_000i128;
    let deadline = s.env.ledger().timestamp() + 1000;

    s.inject_draft(bounty_id, amount, deadline);
    assert_eq!(
        s.escrow.get_escrow_info(&bounty_id).status,
        EscrowStatus::Draft
    );

    s.escrow.publish(&bounty_id);

    let info = s.escrow.get_escrow_info(&bounty_id);
    assert_eq!(info.status, EscrowStatus::Locked);

    let emitted = s.env.events().all().iter().last().unwrap();
    let topics = emitted.1;
    let topic_0: Symbol = topics.get(0).unwrap().into_val(&s.env);
    let topic_1: u64 = topics.get(1).unwrap().into_val(&s.env);
    assert_eq!(topic_0, Symbol::new(&s.env, "pub"));
    assert_eq!(topic_1, bounty_id);

    let data: crate::events::EscrowPublished = emitted.2.try_into_val(&s.env).unwrap();
    assert_eq!(data.version, crate::events::EVENT_VERSION_V2);
    assert_eq!(data.bounty_id, bounty_id);
    assert_eq!(data.published_by, s.admin);
}

#[test]
fn test_release_succeeds_after_publish() {
    let s = TestSetup::new();
    let bounty_id = 4u64;
    let amount = 1_000i128;
    let deadline = s.env.ledger().timestamp() + 1000;
    let contributor = Address::generate(&s.env);

    s.inject_draft(bounty_id, amount, deadline);
    s.escrow.publish(&bounty_id);
    s.escrow.release_funds(&bounty_id, &contributor);

    let info = s.escrow.get_escrow_info(&bounty_id);
    assert_eq!(info.status, EscrowStatus::Released);
    assert_eq!(s.token.balance(&contributor), amount);
}

#[test]
fn test_refund_succeeds_after_publish() {
    let s = TestSetup::new();
    let bounty_id = 5u64;
    let amount = 1_000i128;
    let deadline = s.env.ledger().timestamp() + 1000;

    s.inject_draft(bounty_id, amount, deadline);
    s.escrow.publish(&bounty_id);
    s.env.ledger().set_timestamp(deadline + 1);
    s.escrow.refund(&bounty_id);

    let info = s.escrow.get_escrow_info(&bounty_id);
    assert_eq!(info.status, EscrowStatus::Refunded);
    assert_eq!(s.token.balance(&s.depositor), 11_000);
}

#[test]
fn test_double_publish_fails_with_typed_error() {
    let s = TestSetup::new();
    let bounty_id = 6u64;
    let amount = 1_000i128;
    let deadline = s.env.ledger().timestamp() + 1000;

    s.inject_draft(bounty_id, amount, deadline);
    s.escrow.publish(&bounty_id);

    let res = s.escrow.try_publish(&bounty_id);
    assert_eq!(res, Err(Ok(Error::FundsNotLocked)));

    let info = s.escrow.get_escrow_info(&bounty_id);
    assert_eq!(info.status, EscrowStatus::Locked);
}

#[test]
fn test_publish_fails_for_nonexistent_bounty() {
    let s = TestSetup::new();
    let res = s.escrow.try_publish(&999u64);
    assert_eq!(res, Err(Ok(Error::BountyNotFound)));
}

#[test]
fn test_publish_unauthorized_does_not_mutate_state() {
    let s = TestSetup::new();
    let bounty_id = 7u64;
    let amount = 1_000i128;
    let deadline = s.env.ledger().timestamp() + 1000;

    s.inject_draft(bounty_id, amount, deadline);

    // No auths provided: admin publish must fail and leave escrow in Draft.
    s.env.set_auths(&[]);
    let res = s.escrow.try_publish(&bounty_id);
    assert!(res.is_err());

    let info = s.escrow.get_escrow_info(&bounty_id);
    assert_eq!(info.status, EscrowStatus::Draft);
}
