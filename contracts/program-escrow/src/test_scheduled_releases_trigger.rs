#![cfg(test)]

//! # Scheduled Releases Trigger Tests — Program Escrow
//!
//! Covers `trigger_program_releases` and its epoch-snapshot variant:
//! - deterministic ascending `schedule_id` ordering
//! - due vs. not-yet-due schedules
//! - insufficient-balance skip semantics
//! - epoch snapshot freezing and unknown-epoch errors
//! - fallback to live schedules when `epoch_id` is `None`
//! - release trigger schema version

use crate::test_support::setup_program;
use super::*;
use soroban_sdk::{
    testutils::{Address as _, Events, Ledger},
    vec, Address, Env, Error, String, Symbol, TryFromVal,
};

fn has_event_topic(env: &Env, topic: &str) -> bool {
    let expected = Symbol::new(env, topic);
    env.events().all().iter().any(|(_, topics, _)| {
        let t: soroban_sdk::Vec<soroban_sdk::Val> = topics;
        if t.is_empty() {
            return false;
        }
        Symbol::try_from_val(env, &t.get(0).unwrap())
            .map(|s| s == expected)
            .unwrap_or(false)
    })
}

#[test]
fn test_trigger_releases_due_schedules() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (client, _admin, token, _token_sac) = setup_program(&env, 1_000);

    let r1 = Address::generate(&env);
    let r2 = Address::generate(&env);
    let s1 = client.create_program_release_schedule(&r1, &300, &900);
    let s2 = client.create_program_release_schedule(&r2, &200, &1_000);
    assert_eq!(s1.schedule_id, 1);
    assert_eq!(s2.schedule_id, 2);

    let released = client.trigger_program_releases(&None);
    assert_eq!(released, 2);

    let schedules = client.get_release_schedules();
    assert_eq!(schedules.len(), 2);
    for s in schedules.iter() {
        assert!(s.released);
        assert_eq!(s.released_at, Some(1_000));
        assert_eq!(s.released_by, Some(client.address.clone()));
    }
    assert_eq!(token.balance(&r1), 300);
    assert_eq!(token.balance(&r2), 200);
    assert!(has_event_topic(&env, "SchTrig"));
    assert!(has_event_topic(&env, "SchRel"));
}

#[test]
fn test_trigger_releases_deterministic_ascending_order() {
    let env = Env::default();
    env.ledger().set_timestamp(10_000);
    let (client, _admin, token, _token_sac) = setup_program(&env, 1_000);

    let a = Address::generate(&env);
    let b = Address::generate(&env);
    let c = Address::generate(&env);
    // Create out of timestamp order; ids are 1, 2, 3.
    client.create_program_release_schedule(&a, &100, &9_000);
    client.create_program_release_schedule(&b, &200, &8_000);
    client.create_program_release_schedule(&c, &300, &7_000);

    let released = client.trigger_program_releases(&None);
    assert_eq!(released, 3);

    let schedules = client.get_release_schedules();
    assert_eq!(schedules.get(0).unwrap().schedule_id, 1);
    assert_eq!(schedules.get(1).unwrap().schedule_id, 2);
    assert_eq!(schedules.get(2).unwrap().schedule_id, 3);
    assert_eq!(token.balance(&a), 100);
    assert_eq!(token.balance(&b), 200);
    assert_eq!(token.balance(&c), 300);
}

#[test]
fn test_trigger_releases_none_due_returns_zero() {
    let env = Env::default();
    env.ledger().set_timestamp(100);
    let (client, _admin, token, _token_sac) = setup_program(&env, 1_000);

    let r = Address::generate(&env);
    client.create_program_release_schedule(&r, &400, &500);

    let released = client.trigger_program_releases(&None);
    assert_eq!(released, 0);
    assert!(!client.get_release_schedules().get(0).unwrap().released);
    assert_eq!(token.balance(&r), 0);
    assert!(has_event_topic(&env, "SchTrig"));
}

#[test]
fn test_trigger_releases_skips_insufficient_balance() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (client, _admin, token, _token_sac) = setup_program(&env, 1_000);

    let r1 = Address::generate(&env);
    let r2 = Address::generate(&env);
    let r3 = Address::generate(&env);
    client.create_program_release_schedule(&r1, &500, &500);
    client.create_program_release_schedule(&r2, &600, &500);
    client.create_program_release_schedule(&r3, &400, &500);

    let released = client.trigger_program_releases(&None);
    assert_eq!(released, 2);

    let schedules = client.get_release_schedules();
    assert!(schedules.get(0).unwrap().released); // 500 paid
    assert!(!schedules.get(1).unwrap().released); // 600 skipped
    assert!(schedules.get(2).unwrap().released); // 400 paid

    assert_eq!(token.balance(&r1), 500);
    assert_eq!(token.balance(&r2), 0);
    assert_eq!(token.balance(&r3), 400);
    assert_eq!(client.get_program_info().remaining_balance, 100);
}

#[test]
fn test_trigger_releases_epoch_snapshot() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (client, _admin, token, _token_sac) = setup_program(&env, 1_000);

    let r = Address::generate(&env);
    client.create_program_release_schedule(&r, &250, &500);

    let epoch_id = client.create_epoch_snapshot();
    assert_eq!(epoch_id, 1);

    let released = client.trigger_program_releases(&Some(epoch_id));
    assert_eq!(released, 1);
    assert_eq!(token.balance(&r), 250);

    // Re-running against the same snapshot releases nothing: live schedule is done.
    assert_eq!(client.trigger_program_releases(&Some(epoch_id)), 0);
}

#[test]
fn test_trigger_releases_unknown_epoch_fails() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (client, _admin, _token, _token_sac) = setup_program(&env, 1_000);

    let r = Address::generate(&env);
    client.create_program_release_schedule(&r, &250, &500);

    let res = client.try_trigger_program_releases(&Some(999));
    assert!(
        matches!(res, Err(Ok(e)) if e == Error::from_contract_error(ContractError::EntryNotFound as u32)),
        "expected EntryNotFound, got: {res:?}"
    );
}

#[test]
fn test_trigger_releases_falls_back_to_live_schedules() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (client, _admin, token, _token_sac) = setup_program(&env, 1_000);

    let r = Address::generate(&env);
    client.create_program_release_schedule(&r, &350, &500);

    let released = client.trigger_program_releases(&None);
    assert_eq!(released, 1);
    assert_eq!(token.balance(&r), 350);
    assert_eq!(client.get_program_info().remaining_balance, 650);
}

#[test]
fn test_trigger_releases_schema_version() {
    let env = Env::default();
    let (client, _admin, _token, _token_sac) = setup_program(&env, 100);

    assert_eq!(client.get_trigger_schema_version(), 1);
}

#[test]
fn test_trigger_releases_rejects_invalid_amount() {
    let env = Env::default();
    let (client, _admin, _token, _token_sac) = setup_program(&env, 100);
    let r = Address::generate(&env);

    let res = client.try_create_program_release_schedule(&r, &0, &500);
    assert!(
        matches!(res, Err(Ok(e)) if e == Error::from_contract_error(ContractError::InvalidAmount as u32)),
        "expected InvalidAmount, got: {res:?}"
    );
}

#[test]
fn test_trigger_releases_summary_event_fields() {
    let env = Env::default();
    env.ledger().set_timestamp(1_000);
    let (client, _admin, _token, _token_sac) = setup_program(&env, 1_000);

    let r1 = Address::generate(&env);
    let r2 = Address::generate(&env);
    client.create_program_release_schedule(&r1, &100, &500);
    client.create_program_release_schedule(&r2, &100, &5_000); // not due

    client.trigger_program_releases(&None);

    let found = env.events().all().iter().any(|(_, topics, data)| {
        let t: soroban_sdk::Vec<soroban_sdk::Val> = topics;
        if t.is_empty() {
            return false;
        }
        let is_summary = Symbol::try_from_val(&env, &t.get(0).unwrap())
            .map(|s| s == Symbol::new(&env, "SchTrig"))
            .unwrap_or(false);
        if !is_summary {
            return false;
        }
        let ev = ScheduleTriggerSummaryEvent::try_from_val(&env, &data).unwrap();
        ev.version == EVENT_VERSION_V2
            && ev.released_count == 1
            && ev.skipped_count == 0
            && ev.triggered_at == 1_000
    });
    assert!(found, "SchTrig summary event missing or has wrong fields");
}
