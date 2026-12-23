// ============================================================================
// Batch failure-semantics contract tests (issue #1877).
// ============================================================================
//
// The other two batch failure suites (`test_batch_failure_mode.rs` and
// `test_batch_failure_modes.rs`) enumerate *which* error a malformed batch
// produces. This module pins the part those suites take for granted: the
// **contract** between `docs/batch-failure-semantics.md` and the code, for
// every batch entry point on this contract.
//
// ## The documented model
//
// All five batch entry points are **all-or-nothing**:
//
// | Entry point               | Shape                        | Atomic | Size cap |
// |---------------------------|------------------------------|--------|----------|
// | `batch_lock_funds`        | AoS, `Vec<LockFundsItem>`    | yes    | 1..=20   |
// | `batch_lock`              | alias of `batch_lock_funds`  | yes    | 1..=20   |
// | `batch_lock_funds_soa`    | SoA, 4 parallel arrays       | yes    | 1..=20   |
// | `batch_release_funds`     | AoS, `Vec<ReleaseFundsItem>` | yes    | 1..=20   |
// | `batch_release_funds_soa` | SoA, 2 parallel arrays       | yes    | 1..=20   |
//
// `MAX_BATCH_SIZE` is 20 and is additionally adjustable at runtime down to that
// ceiling via `set_batch_size_caps(lock_cap, release_cap)`; each call reads the
// effective cap through `get_max_batch_size` (lock) and the crate-internal
// `admin::get_max_release_batch_size` (release), while callers can inspect both
// together via `get_batch_size_caps`.
//
// ## What this suite covers
//
// 1. **Position matrix (first, middle, last)** across all five entry points,
//    asserting token balances, escrow records, `EscrowIndex`, `DepositorIndex`,
//    and `StatusIndex` are byte-for-byte unchanged after both pre-flight
//    validation errors and mid-execution transfer failures.
// 2. **Runtime cap lowering** via `set_batch_size_caps` for both lock and
//    release entry points (6 rejected with `InvalidBatchSize`, 5 accepted,
//    independent lock vs release caps, and `0` / `MAX_BATCH_SIZE + 1` guards).
// 3. **Return-value and whole-batch retry semantics** pinned directly to
//    `docs/batch-failure-semantics.md`.

#![cfg(test)]

use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events},
    token, vec, Address, Env, IntoVal, Symbol, Vec,
};

use crate::{
    BatchSizeCaps, BountyEscrowContract, BountyEscrowContractClient, DataKey, Error, Escrow,
    EscrowStatus, LockFundsItem, ParticipantFilterMode, ReleaseFundsItem,
};

/// Maximum batch size enforced by `lib.rs` and documented in
/// `docs/batch-failure-semantics.md`.
const MAX_BATCH: u32 = 20;
/// Per-bounty lock amount.
const AMOUNT: i128 = 500;
/// Deadline offset, one hour ahead.
const DEADLINE_OFFSET: u64 = 3_600;
/// Pre-seeded sentinel bounty ID used to prove existing records and indexes
/// survive a failed batch untouched.
const SENTINEL_BOUNTY_ID: u64 = 900;

// ---------------------------------------------------------------------------
// Parameterization enums
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum FailPosition {
    First,
    Middle,
    Last,
}

impl FailPosition {
    const ALL: [Self; 3] = [Self::First, Self::Middle, Self::Last];

    fn index(self) -> usize {
        match self {
            Self::First => 0,
            Self::Middle => 1,
            Self::Last => 2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Middle => "middle",
            Self::Last => "last",
        }
    }
}

#[derive(Clone, Copy, Debug)]
#[allow(clippy::enum_variant_names)]
enum LockEntrypoint {
    BatchLockFunds,
    BatchLock,
    BatchLockFundsSoa,
}

impl LockEntrypoint {
    const ALL: [Self; 3] = [
        Self::BatchLockFunds,
        Self::BatchLock,
        Self::BatchLockFundsSoa,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::BatchLockFunds => "batch_lock_funds",
            Self::BatchLock => "batch_lock",
            Self::BatchLockFundsSoa => "batch_lock_funds_soa",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ReleaseEntrypoint {
    BatchReleaseFunds,
    BatchReleaseFundsSoa,
}

impl ReleaseEntrypoint {
    const ALL: [Self; 2] = [Self::BatchReleaseFunds, Self::BatchReleaseFundsSoa];

    fn label(self) -> &'static str {
        match self {
            Self::BatchReleaseFunds => "batch_release_funds",
            Self::BatchReleaseFundsSoa => "batch_release_funds_soa",
        }
    }
}

// ---------------------------------------------------------------------------
// Harness & state snapshot assertions
// ---------------------------------------------------------------------------

struct Ctx<'a> {
    env: Env,
    client: BountyEscrowContractClient<'a>,
    contract_id: Address,
    token_id: Address,
}

fn setup() -> Ctx<'static> {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let token_admin = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(token_admin);
    let token_id = sac.address();

    let contract_id = env.register_contract(None, BountyEscrowContract);
    let client = BountyEscrowContractClient::new(&env, &contract_id);
    client.init(&admin, &token_id);

    Ctx {
        env,
        client,
        contract_id,
        token_id,
    }
}

fn mint(ctx: &Ctx, recipient: &Address, amount: i128) {
    token::StellarAssetClient::new(&ctx.env, &ctx.token_id).mint(recipient, &amount);
}

fn balance_of(ctx: &Ctx, address: &Address) -> i128 {
    token::Client::new(&ctx.env, &ctx.token_id).balance(address)
}

fn lock_item(ctx: &Ctx, bounty_id: u64, depositor: &Address, amount: i128) -> LockFundsItem {
    LockFundsItem {
        bounty_id,
        depositor: depositor.clone(),
        amount,
        deadline: ctx.env.ledger().timestamp() + DEADLINE_OFFSET,
    }
}

/// A depositor funded for `count` full-size locks, so a mid-batch token
/// shortfall never masks the condition under test.
fn funded_depositor(ctx: &Ctx, count: u32) -> Address {
    let depositor = Address::generate(&ctx.env);
    mint(ctx, &depositor, AMOUNT * count as i128 * 2);
    depositor
}

/// Seed one sentinel escrow so contract balance, `EscrowIndex`,
/// `DepositorIndex`, and `StatusIndex(Locked)` are all non-empty prior to a
/// failing batch call.
fn seed_sentinel(ctx: &Ctx) -> Address {
    let sentinel_depositor = funded_depositor(ctx, 1);
    let deadline = ctx.env.ledger().timestamp() + DEADLINE_OFFSET;
    ctx.client
        .lock_funds(&sentinel_depositor, &SENTINEL_BOUNTY_ID, &AMOUNT, &deadline);
    sentinel_depositor
}

fn raw_escrow_index(ctx: &Ctx) -> Vec<u64> {
    ctx.env.as_contract(&ctx.contract_id, || {
        ctx.env
            .storage()
            .persistent()
            .get(&DataKey::EscrowIndex)
            .unwrap_or_else(|| Vec::new(&ctx.env))
    })
}

fn raw_depositor_index(ctx: &Ctx, depositor: &Address) -> Vec<u64> {
    ctx.env.as_contract(&ctx.contract_id, || {
        ctx.env
            .storage()
            .persistent()
            .get(&DataKey::DepositorIndex(depositor.clone()))
            .unwrap_or_else(|| Vec::new(&ctx.env))
    })
}

fn raw_escrow(ctx: &Ctx, bounty_id: u64) -> Option<Escrow> {
    ctx.env.as_contract(&ctx.contract_id, || {
        ctx.env
            .storage()
            .persistent()
            .get(&DataKey::Escrow(bounty_id))
    })
}

fn assert_reentrancy_guard_idle(ctx: &Ctx) {
    ctx.env.as_contract(&ctx.contract_id, || {
        assert!(
            !crate::reentrancy_guard::is_active(&ctx.env),
            "reentrancy guard must not remain locked after a call finishes"
        );
    });
}

fn assert_invariants_healthy(ctx: &Ctx) {
    let report = ctx.client.verify_state(&None);
    assert!(
        report.healthy && report.complete,
        "contract invariants must remain healthy: {:?}",
        report.violations
    );
}

struct StateSnapshot {
    contract_balance: i128,
    account_balances: Vec<(Address, i128)>,
    escrow_count: u32,
    escrow_index: Vec<u64>,
    depositor_indexes: Vec<(Address, Vec<u64>)>,
    locked_status_ids: Vec<u64>,
    released_status_ids: Vec<u64>,
    refunded_status_ids: Vec<u64>,
    escrows: Vec<(u64, Option<Escrow>)>,
}

fn capture_state(
    ctx: &Ctx,
    accounts: &[Address],
    depositors: &[Address],
    bounty_ids: &[u64],
) -> StateSnapshot {
    let mut account_balances = Vec::new(&ctx.env);
    for addr in accounts {
        account_balances.push_back((addr.clone(), balance_of(ctx, addr)));
    }

    let mut depositor_indexes = Vec::new(&ctx.env);
    for dep in depositors {
        depositor_indexes.push_back((dep.clone(), raw_depositor_index(ctx, dep)));
    }

    let mut escrows = Vec::new(&ctx.env);
    for &id in bounty_ids {
        escrows.push_back((id, raw_escrow(ctx, id)));
    }

    StateSnapshot {
        contract_balance: ctx.client.get_balance(),
        account_balances,
        escrow_count: ctx.client.get_escrow_count(),
        escrow_index: raw_escrow_index(ctx),
        depositor_indexes,
        locked_status_ids: ctx
            .client
            .get_escrow_ids_by_status(&EscrowStatus::Locked, &0, &50),
        released_status_ids: ctx
            .client
            .get_escrow_ids_by_status(&EscrowStatus::Released, &0, &50),
        refunded_status_ids: ctx
            .client
            .get_escrow_ids_by_status(&EscrowStatus::Refunded, &0, &50),
        escrows,
    }
}

fn assert_state_unchanged(
    ctx: &Ctx,
    before: &StateSnapshot,
    accounts: &[Address],
    depositors: &[Address],
    bounty_ids: &[u64],
    context: &str,
) {
    let after = capture_state(ctx, accounts, depositors, bounty_ids);
    assert_eq!(
        after.contract_balance, before.contract_balance,
        "{context}: contract token balance changed after failed batch"
    );
    assert_eq!(
        balance_of(ctx, &ctx.contract_id),
        before.contract_balance,
        "{context}: direct SAC contract balance diverged after failed batch"
    );
    assert_eq!(
        after.account_balances, before.account_balances,
        "{context}: participant token balances changed after failed batch"
    );
    assert_eq!(
        after.escrow_count, before.escrow_count,
        "{context}: global escrow count changed after failed batch"
    );
    assert_eq!(
        after.escrow_index, before.escrow_index,
        "{context}: EscrowIndex changed after failed batch"
    );
    assert_eq!(
        after.depositor_indexes, before.depositor_indexes,
        "{context}: DepositorIndex changed after failed batch"
    );
    assert_eq!(
        after.locked_status_ids, before.locked_status_ids,
        "{context}: StatusIndex(Locked) changed after failed batch"
    );
    assert_eq!(
        after.released_status_ids, before.released_status_ids,
        "{context}: StatusIndex(Released) changed after failed batch"
    );
    assert_eq!(
        after.refunded_status_ids, before.refunded_status_ids,
        "{context}: StatusIndex(Refunded) changed after failed batch"
    );
    assert_eq!(
        after.escrows, before.escrows,
        "{context}: escrow records changed after failed batch"
    );
    assert_reentrancy_guard_idle(ctx);
    assert_invariants_healthy(ctx);
}

fn invoke_lock(
    ctx: &Ctx,
    entrypoint: LockEntrypoint,
    items: &Vec<LockFundsItem>,
) -> Result<Result<u32, soroban_sdk::ConversionError>, Result<Error, soroban_sdk::InvokeError>> {
    match entrypoint {
        LockEntrypoint::BatchLockFunds => ctx.client.try_batch_lock_funds(items),
        LockEntrypoint::BatchLock => ctx.client.try_batch_lock(items),
        LockEntrypoint::BatchLockFundsSoa => {
            let mut bounty_ids = Vec::new(&ctx.env);
            let mut depositors = Vec::new(&ctx.env);
            let mut amounts = Vec::new(&ctx.env);
            let mut deadlines = Vec::new(&ctx.env);
            for item in items.iter() {
                bounty_ids.push_back(item.bounty_id);
                depositors.push_back(item.depositor);
                amounts.push_back(item.amount);
                deadlines.push_back(item.deadline);
            }
            ctx.client
                .try_batch_lock_funds_soa(&bounty_ids, &depositors, &amounts, &deadlines)
        }
    }
}

fn invoke_release(
    ctx: &Ctx,
    entrypoint: ReleaseEntrypoint,
    items: &Vec<ReleaseFundsItem>,
) -> Result<Result<u32, soroban_sdk::ConversionError>, Result<Error, soroban_sdk::InvokeError>> {
    match entrypoint {
        ReleaseEntrypoint::BatchReleaseFunds => ctx.client.try_batch_release_funds(items),
        ReleaseEntrypoint::BatchReleaseFundsSoa => {
            let mut bounty_ids = Vec::new(&ctx.env);
            let mut contributors = Vec::new(&ctx.env);
            for item in items.iter() {
                bounty_ids.push_back(item.bounty_id);
                contributors.push_back(item.contributor);
            }
            ctx.client
                .try_batch_release_funds_soa(&bounty_ids, &contributors)
        }
    }
}

fn assert_settled(ctx: &Ctx, bounty_id: u64) {
    assert!(
        ctx.client.try_get_escrow(&bounty_id).is_ok(),
        "bounty {} should be settled, but no escrow record exists",
        bounty_id
    );
}

fn assert_not_settled(ctx: &Ctx, bounty_id: u64) {
    assert!(
        ctx.client.try_get_escrow(&bounty_id).is_err(),
        "bounty {} should NOT be settled, but an escrow record exists",
        bounty_id
    );
}

fn assert_count_is_all_items(submitted: usize, settled: u32, entry_point: &str) {
    assert_eq!(
        settled as usize, submitted,
        "{} returned {} for a {}-item batch; an all-or-nothing batch must report \
         either every element settled or none",
        entry_point, settled, submitted
    );
}

fn batch_lock_event_symbols(ctx: &Ctx) -> Vec<Symbol> {
    let mut events = Vec::new(&ctx.env);
    for event in ctx.env.events().all().iter() {
        if event.0 != ctx.contract_id {
            continue;
        }
        let topics = event.1;
        if topics.is_empty() {
            continue;
        }
        let topic: Symbol = topics.get(0).unwrap().into_val(&ctx.env);
        if topic == symbol_short!("f_lock") || topic == symbol_short!("b_lock") {
            events.push_back(topic);
        }
    }
    events
}

// ===========================================================================
// 1. Happy-path settlement across all five entry points
// ===========================================================================

/// Every entry point settles every element of a fully valid batch, updates all
/// balances and indexes consistently, and reports `Ok(items.len())`.
#[test]
fn fully_successful_batch_settles_every_element_on_every_entry_point() {
    let ids: [u64; 3] = [11, 12, 13];

    for entrypoint in LockEntrypoint::ALL {
        let ctx = setup();
        let depositor = funded_depositor(&ctx, ids.len() as u32);
        let items = vec![
            &ctx.env,
            lock_item(&ctx, ids[0], &depositor, AMOUNT),
            lock_item(&ctx, ids[1], &depositor, AMOUNT),
            lock_item(&ctx, ids[2], &depositor, AMOUNT),
        ];

        let settled = invoke_lock(&ctx, entrypoint, &items).unwrap().unwrap();
        assert_count_is_all_items(ids.len(), settled, entrypoint.label());
        assert_eq!(ctx.client.get_balance(), AMOUNT * 3);
        assert_eq!(ctx.client.get_escrow_count(), 3);
        assert_eq!(raw_depositor_index(&ctx, &depositor).len(), 3);
        assert_eq!(
            ctx.client
                .get_escrow_ids_by_status(&EscrowStatus::Locked, &0, &50)
                .len(),
            3
        );
        for id in ids {
            assert_settled(&ctx, id);
        }
        assert_invariants_healthy(&ctx);
    }

    for entrypoint in ReleaseEntrypoint::ALL {
        let ctx = setup();
        let depositor = funded_depositor(&ctx, ids.len() as u32);
        let lock_items = vec![
            &ctx.env,
            lock_item(&ctx, ids[0], &depositor, AMOUNT),
            lock_item(&ctx, ids[1], &depositor, AMOUNT),
            lock_item(&ctx, ids[2], &depositor, AMOUNT),
        ];
        ctx.client.batch_lock_funds(&lock_items);

        let contributor = Address::generate(&ctx.env);
        let release_items = vec![
            &ctx.env,
            ReleaseFundsItem {
                bounty_id: ids[0],
                contributor: contributor.clone(),
            },
            ReleaseFundsItem {
                bounty_id: ids[1],
                contributor: contributor.clone(),
            },
            ReleaseFundsItem {
                bounty_id: ids[2],
                contributor: contributor.clone(),
            },
        ];

        let settled = invoke_release(&ctx, entrypoint, &release_items)
            .unwrap()
            .unwrap();
        assert_count_is_all_items(ids.len(), settled, entrypoint.label());
        assert_eq!(balance_of(&ctx, &contributor), AMOUNT * 3);
        assert_eq!(ctx.client.get_balance(), 0);
        assert_eq!(
            ctx.client
                .get_escrow_ids_by_status(&EscrowStatus::Locked, &0, &50)
                .len(),
            0
        );
        assert_eq!(
            ctx.client
                .get_escrow_ids_by_status(&EscrowStatus::Released, &0, &50)
                .len(),
            3
        );
        assert_invariants_healthy(&ctx);
    }
}

/// Retrying the same SoA lock returns `BountyExists`: no second transfer or
/// lock event is produced, and the first call's state remains unchanged.
#[test]
fn batch_lock_funds_soa_rejects_retry_without_reapplying_effects() {
    let ctx = setup();
    let depositor = funded_depositor(&ctx, 1);
    let bounty_ids = vec![&ctx.env, 41u64];
    let depositors = vec![&ctx.env, depositor.clone()];
    let amounts = vec![&ctx.env, AMOUNT];
    let deadlines = vec![&ctx.env, ctx.env.ledger().timestamp() + DEADLINE_OFFSET];

    assert_eq!(
        ctx.client
            .batch_lock_funds_soa(&bounty_ids, &depositors, &amounts, &deadlines),
        1
    );
    assert_eq!(balance_of(&ctx, &depositor), AMOUNT);
    assert_eq!(balance_of(&ctx, &ctx.contract_id), AMOUNT);
    let expected_events = vec![&ctx.env, symbol_short!("f_lock"), symbol_short!("b_lock")];
    assert_eq!(batch_lock_event_symbols(&ctx), expected_events);

    let accounts = [depositor.clone()];
    let tracked_depositors = [depositor.clone()];
    let tracked_ids = [41u64];
    let before = capture_state(&ctx, &accounts, &tracked_depositors, &tracked_ids);

    assert_eq!(
        ctx.client
            .try_batch_lock_funds_soa(&bounty_ids, &depositors, &amounts, &deadlines)
            .unwrap_err()
            .unwrap(),
        Error::BountyExists
    );
    assert_state_unchanged(
        &ctx,
        &before,
        &accounts,
        &tracked_depositors,
        &tracked_ids,
        "batch_lock_funds_soa retry",
    );
    assert_eq!(batch_lock_event_symbols(&ctx), expected_events);
}

// ===========================================================================
// 2. Failing-item position matrix (first, middle, last) — ALL FIVE entry points
// ===========================================================================

/// For every lock entry point and every failing-item position (first, middle,
/// last), an invalid amount rejects the entire batch and leaves balances,
/// escrow records, and all indexes unchanged.
#[test]
fn lock_entrypoints_reject_invalid_amount_at_every_position_without_partial_state() {
    for entrypoint in LockEntrypoint::ALL {
        for pos in FailPosition::ALL {
            let ctx = setup();
            let sentinel_depositor = seed_sentinel(&ctx);
            let dep0 = funded_depositor(&ctx, 1);
            let dep1 = funded_depositor(&ctx, 1);
            let dep2 = funded_depositor(&ctx, 1);
            let deps = [dep0.clone(), dep1.clone(), dep2.clone()];
            let ids = [10u64, 20, 30];

            let mut items = Vec::new(&ctx.env);
            for i in 0..3 {
                let amount = if i == pos.index() { 0 } else { AMOUNT };
                items.push_back(lock_item(&ctx, ids[i], &deps[i], amount));
            }

            let accounts = [
                sentinel_depositor.clone(),
                dep0.clone(),
                dep1.clone(),
                dep2.clone(),
            ];
            let tracked_depositors = [sentinel_depositor, dep0, dep1, dep2];
            let tracked_ids = [SENTINEL_BOUNTY_ID, ids[0], ids[1], ids[2]];
            let before = capture_state(&ctx, &accounts, &tracked_depositors, &tracked_ids);

            let err = invoke_lock(&ctx, entrypoint, &items).unwrap_err().unwrap();
            assert_eq!(
                err,
                Error::InvalidAmount,
                "{} (pos={}): expected InvalidAmount",
                entrypoint.label(),
                pos.label()
            );

            assert_state_unchanged(
                &ctx,
                &before,
                &accounts,
                &tracked_depositors,
                &tracked_ids,
                entrypoint.label(),
            );
        }
    }
}

/// For every lock entry point and every failing-item position (first, middle,
/// last), colliding with an existing bounty aborts the batch with
/// `BountyExists` and preserves balances, existing records, and indexes.
#[test]
fn lock_entrypoints_reject_existing_bounty_at_every_position_without_partial_state() {
    for entrypoint in LockEntrypoint::ALL {
        for pos in FailPosition::ALL {
            let ctx = setup();
            let sentinel_depositor = seed_sentinel(&ctx);
            let dep0 = funded_depositor(&ctx, 1);
            let dep1 = funded_depositor(&ctx, 1);
            let dep2 = funded_depositor(&ctx, 1);
            let deps = [dep0.clone(), dep1.clone(), dep2.clone()];
            let fresh_ids = [101u64, 102, 103];

            let mut items = Vec::new(&ctx.env);
            for i in 0..3 {
                let bounty_id = if i == pos.index() {
                    SENTINEL_BOUNTY_ID
                } else {
                    fresh_ids[i]
                };
                items.push_back(lock_item(&ctx, bounty_id, &deps[i], AMOUNT));
            }

            let accounts = [
                sentinel_depositor.clone(),
                dep0.clone(),
                dep1.clone(),
                dep2.clone(),
            ];
            let tracked_depositors = [sentinel_depositor, dep0, dep1, dep2];
            let tracked_ids = [SENTINEL_BOUNTY_ID, fresh_ids[0], fresh_ids[1], fresh_ids[2]];
            let before = capture_state(&ctx, &accounts, &tracked_depositors, &tracked_ids);

            let err = invoke_lock(&ctx, entrypoint, &items).unwrap_err().unwrap();
            assert_eq!(
                err,
                Error::BountyExists,
                "{} (pos={}): expected BountyExists",
                entrypoint.label(),
                pos.label()
            );

            assert_state_unchanged(
                &ctx,
                &before,
                &accounts,
                &tracked_depositors,
                &tracked_ids,
                entrypoint.label(),
            );
        }
    }
}

/// For every lock entry point and every failing-item position (first, middle,
/// last), a blocklisted depositor aborts the batch with `ParticipantBlocked`
/// and leaves balances, records, indexes, and the reentrancy guard clean.
#[test]
fn lock_entrypoints_reject_blocked_depositor_at_every_position_without_partial_state() {
    for entrypoint in LockEntrypoint::ALL {
        for pos in FailPosition::ALL {
            let ctx = setup();
            let sentinel_depositor = seed_sentinel(&ctx);
            let dep0 = funded_depositor(&ctx, 1);
            let dep1 = funded_depositor(&ctx, 1);
            let dep2 = funded_depositor(&ctx, 1);
            let deps = [dep0.clone(), dep1.clone(), dep2.clone()];
            let ids = [201u64, 202, 203];

            ctx.client
                .set_filter_mode(&ParticipantFilterMode::BlocklistOnly);
            ctx.client.set_blocklist(&deps[pos.index()], &true);

            let mut items = Vec::new(&ctx.env);
            for i in 0..3 {
                items.push_back(lock_item(&ctx, ids[i], &deps[i], AMOUNT));
            }

            let accounts = [
                sentinel_depositor.clone(),
                dep0.clone(),
                dep1.clone(),
                dep2.clone(),
            ];
            let tracked_depositors = [sentinel_depositor, dep0, dep1, dep2];
            let tracked_ids = [SENTINEL_BOUNTY_ID, ids[0], ids[1], ids[2]];
            let before = capture_state(&ctx, &accounts, &tracked_depositors, &tracked_ids);

            let err = invoke_lock(&ctx, entrypoint, &items).unwrap_err().unwrap();
            assert_eq!(
                err,
                Error::ParticipantBlocked,
                "{} (pos={}): expected ParticipantBlocked",
                entrypoint.label(),
                pos.label()
            );

            assert_state_unchanged(
                &ctx,
                &before,
                &accounts,
                &tracked_depositors,
                &tracked_ids,
                entrypoint.label(),
            );
        }
    }
}

/// For every lock entry point and every failing-item position (first, middle,
/// last), when all items pass validation and the Effects pass writes every
/// escrow and index entry before a token transfer fails mid-batch due to
/// insufficient balance, Soroban rolls back all prior transfers, escrow
/// records, and index mutations atomically.
#[test]
fn lock_entrypoints_roll_back_mid_execution_transfer_failure_at_every_position() {
    for entrypoint in LockEntrypoint::ALL {
        for pos in FailPosition::ALL {
            let ctx = setup();
            let sentinel_depositor = seed_sentinel(&ctx);
            let dep0 = Address::generate(&ctx.env);
            let dep1 = Address::generate(&ctx.env);
            let dep2 = Address::generate(&ctx.env);
            let deps = [dep0.clone(), dep1.clone(), dep2.clone()];
            // Ascending bounty IDs preserve item order after internal sorting,
            // so `Middle` and `Last` execute real token transfers for earlier
            // siblings before trapping on `pos`.
            let ids = [301u64, 302, 303];

            for (i, dep) in deps.iter().enumerate() {
                let funded = if i == pos.index() {
                    AMOUNT - 1
                } else {
                    AMOUNT * 2
                };
                mint(&ctx, dep, funded);
            }

            let mut items = Vec::new(&ctx.env);
            for i in 0..3 {
                items.push_back(lock_item(&ctx, ids[i], &deps[i], AMOUNT));
            }

            let accounts = [
                sentinel_depositor.clone(),
                dep0.clone(),
                dep1.clone(),
                dep2.clone(),
            ];
            let tracked_depositors = [sentinel_depositor, dep0, dep1, dep2];
            let tracked_ids = [SENTINEL_BOUNTY_ID, ids[0], ids[1], ids[2]];
            let before = capture_state(&ctx, &accounts, &tracked_depositors, &tracked_ids);

            let res = invoke_lock(&ctx, entrypoint, &items);
            assert!(
                matches!(res, Err(Err(_))),
                "{} (pos={}): expected host trap on insufficient token balance, got {:?}",
                entrypoint.label(),
                pos.label(),
                res
            );

            assert_state_unchanged(
                &ctx,
                &before,
                &accounts,
                &tracked_depositors,
                &tracked_ids,
                entrypoint.label(),
            );
        }
    }
}

/// For every release entry point and every failing-item position (first,
/// middle, last), a missing bounty aborts with `BountyNotFound` and leaves
/// token balances, escrow records, and all indexes unchanged.
#[test]
fn release_entrypoints_reject_missing_bounty_at_every_position_without_partial_state() {
    for entrypoint in ReleaseEntrypoint::ALL {
        for pos in FailPosition::ALL {
            let ctx = setup();
            let sentinel_depositor = seed_sentinel(&ctx);
            let depositor = funded_depositor(&ctx, 3);
            let ids = [401u64, 402, 403];
            let missing_id = 999u64;

            let mut seed_items = Vec::new(&ctx.env);
            for (i, &id) in ids.iter().enumerate() {
                if i != pos.index() {
                    seed_items.push_back(lock_item(&ctx, id, &depositor, AMOUNT));
                }
            }
            ctx.client.batch_lock_funds(&seed_items);

            let contrib0 = Address::generate(&ctx.env);
            let contrib1 = Address::generate(&ctx.env);
            let contrib2 = Address::generate(&ctx.env);
            let contribs = [contrib0.clone(), contrib1.clone(), contrib2.clone()];

            let mut release_items = Vec::new(&ctx.env);
            for i in 0..3 {
                let bounty_id = if i == pos.index() { missing_id } else { ids[i] };
                release_items.push_back(ReleaseFundsItem {
                    bounty_id,
                    contributor: contribs[i].clone(),
                });
            }

            let accounts = [
                sentinel_depositor.clone(),
                depositor.clone(),
                contrib0,
                contrib1,
                contrib2,
            ];
            let tracked_depositors = [sentinel_depositor, depositor];
            let tracked_ids = [SENTINEL_BOUNTY_ID, ids[0], ids[1], ids[2], missing_id];
            let before = capture_state(&ctx, &accounts, &tracked_depositors, &tracked_ids);

            let err = invoke_release(&ctx, entrypoint, &release_items)
                .unwrap_err()
                .unwrap();
            assert_eq!(
                err,
                Error::BountyNotFound,
                "{} (pos={}): expected BountyNotFound",
                entrypoint.label(),
                pos.label()
            );

            assert_state_unchanged(
                &ctx,
                &before,
                &accounts,
                &tracked_depositors,
                &tracked_ids,
                entrypoint.label(),
            );
        }
    }
}

/// For every release entry point and every failing-item position (first,
/// middle, last), an already-released escrow aborts with `FundsNotLocked` and
/// leaves balances, records, and status indexes unchanged.
#[test]
fn release_entrypoints_reject_non_locked_bounty_at_every_position_without_partial_state() {
    for entrypoint in ReleaseEntrypoint::ALL {
        for pos in FailPosition::ALL {
            let ctx = setup();
            let sentinel_depositor = seed_sentinel(&ctx);
            let depositor = funded_depositor(&ctx, 3);
            let ids = [501u64, 502, 503];

            let lock_items = vec![
                &ctx.env,
                lock_item(&ctx, ids[0], &depositor, AMOUNT),
                lock_item(&ctx, ids[1], &depositor, AMOUNT),
                lock_item(&ctx, ids[2], &depositor, AMOUNT),
            ];
            ctx.client.batch_lock_funds(&lock_items);

            // Transition the target position to Released beforehand so
            // `StatusIndex(Released)` is also non-empty before the batch call.
            let prior_recipient = Address::generate(&ctx.env);
            ctx.client
                .release_funds(&ids[pos.index()], &prior_recipient);

            let contrib0 = Address::generate(&ctx.env);
            let contrib1 = Address::generate(&ctx.env);
            let contrib2 = Address::generate(&ctx.env);
            let contribs = [contrib0.clone(), contrib1.clone(), contrib2.clone()];

            let mut release_items = Vec::new(&ctx.env);
            for i in 0..3 {
                release_items.push_back(ReleaseFundsItem {
                    bounty_id: ids[i],
                    contributor: contribs[i].clone(),
                });
            }

            let accounts = [
                sentinel_depositor.clone(),
                depositor.clone(),
                prior_recipient,
                contrib0,
                contrib1,
                contrib2,
            ];
            let tracked_depositors = [sentinel_depositor, depositor];
            let tracked_ids = [SENTINEL_BOUNTY_ID, ids[0], ids[1], ids[2]];
            let before = capture_state(&ctx, &accounts, &tracked_depositors, &tracked_ids);

            let err = invoke_release(&ctx, entrypoint, &release_items)
                .unwrap_err()
                .unwrap();
            assert_eq!(
                err,
                Error::FundsNotLocked,
                "{} (pos={}): expected FundsNotLocked",
                entrypoint.label(),
                pos.label()
            );

            assert_state_unchanged(
                &ctx,
                &before,
                &accounts,
                &tracked_depositors,
                &tracked_ids,
                entrypoint.label(),
            );
        }
    }
}

/// For every release entry point and every failing-item position (first,
/// middle, last), a frozen escrow aborts with `EscrowFrozen` and leaves
/// balances, records, indexes, and the reentrancy guard clean.
#[test]
fn release_entrypoints_reject_frozen_escrow_at_every_position_without_partial_state() {
    for entrypoint in ReleaseEntrypoint::ALL {
        for pos in FailPosition::ALL {
            let ctx = setup();
            let sentinel_depositor = seed_sentinel(&ctx);
            let depositor = funded_depositor(&ctx, 3);
            let ids = [601u64, 602, 603];

            let lock_items = vec![
                &ctx.env,
                lock_item(&ctx, ids[0], &depositor, AMOUNT),
                lock_item(&ctx, ids[1], &depositor, AMOUNT),
                lock_item(&ctx, ids[2], &depositor, AMOUNT),
            ];
            ctx.client.batch_lock_funds(&lock_items);
            ctx.client.freeze_escrow(&ids[pos.index()], &None);

            let contrib0 = Address::generate(&ctx.env);
            let contrib1 = Address::generate(&ctx.env);
            let contrib2 = Address::generate(&ctx.env);
            let contribs = [contrib0.clone(), contrib1.clone(), contrib2.clone()];

            let mut release_items = Vec::new(&ctx.env);
            for i in 0..3 {
                release_items.push_back(ReleaseFundsItem {
                    bounty_id: ids[i],
                    contributor: contribs[i].clone(),
                });
            }

            let accounts = [
                sentinel_depositor.clone(),
                depositor.clone(),
                contrib0,
                contrib1,
                contrib2,
            ];
            let tracked_depositors = [sentinel_depositor, depositor];
            let tracked_ids = [SENTINEL_BOUNTY_ID, ids[0], ids[1], ids[2]];
            let before = capture_state(&ctx, &accounts, &tracked_depositors, &tracked_ids);

            let err = invoke_release(&ctx, entrypoint, &release_items)
                .unwrap_err()
                .unwrap();
            assert_eq!(
                err,
                Error::EscrowFrozen,
                "{} (pos={}): expected EscrowFrozen",
                entrypoint.label(),
                pos.label()
            );

            assert_state_unchanged(
                &ctx,
                &before,
                &accounts,
                &tracked_depositors,
                &tracked_ids,
                entrypoint.label(),
            );
        }
    }
}

// ===========================================================================
// 3. Runtime batch size cap enforcement (`set_batch_size_caps`)
// ===========================================================================

/// Lowering both runtime caps with `set_batch_size_caps(&5, &5)` is enforced
/// across all five entry points: a 6-item batch fails with `InvalidBatchSize`
/// (leaving state untouched) and a 5-item batch succeeds.
#[test]
fn runtime_cap_lowering_enforced_across_all_lock_and_release_entrypoints() {
    // --- Lock entry points ---
    for entrypoint in LockEntrypoint::ALL {
        let ctx = setup();
        ctx.client.set_batch_size_caps(&5, &5);
        assert_eq!(ctx.client.get_max_batch_size(), 5);
        assert_eq!(
            ctx.client.get_batch_size_caps(),
            BatchSizeCaps {
                lock_cap: 5,
                release_cap: 5,
            }
        );
        ctx.env.as_contract(&ctx.contract_id, || {
            assert_eq!(crate::admin::get_max_release_batch_size(ctx.env.clone()), 5);
        });

        let depositor = funded_depositor(&ctx, 6);
        let ids_6 = [1001u64, 1002, 1003, 1004, 1005, 1006];
        let mut six_items = Vec::new(&ctx.env);
        for &id in &ids_6 {
            six_items.push_back(lock_item(&ctx, id, &depositor, AMOUNT));
        }

        let accounts = [depositor.clone()];
        let tracked_depositors = [depositor.clone()];
        let before = capture_state(&ctx, &accounts, &tracked_depositors, &ids_6);

        let err = invoke_lock(&ctx, entrypoint, &six_items)
            .unwrap_err()
            .unwrap();
        assert_eq!(
            err,
            Error::InvalidBatchSize,
            "{}: 6-item batch must fail when lock_cap=5",
            entrypoint.label()
        );
        assert_state_unchanged(
            &ctx,
            &before,
            &accounts,
            &tracked_depositors,
            &ids_6,
            entrypoint.label(),
        );

        let mut five_items = Vec::new(&ctx.env);
        for &id in &ids_6[..5] {
            five_items.push_back(lock_item(&ctx, id, &depositor, AMOUNT));
        }
        let settled = invoke_lock(&ctx, entrypoint, &five_items).unwrap().unwrap();
        assert_count_is_all_items(5, settled, entrypoint.label());
        assert_eq!(ctx.client.get_balance(), AMOUNT * 5);
        assert_eq!(ctx.client.get_escrow_count(), 5);
        for &id in &ids_6[..5] {
            assert_settled(&ctx, id);
        }
        assert_not_settled(&ctx, ids_6[5]);
        assert_invariants_healthy(&ctx);
    }

    // --- Release entry points ---
    for entrypoint in ReleaseEntrypoint::ALL {
        let ctx = setup();
        let depositor = funded_depositor(&ctx, 6);
        let ids_6 = [2001u64, 2002, 2003, 2004, 2005, 2006];
        let mut seed_items = Vec::new(&ctx.env);
        for &id in &ids_6 {
            seed_items.push_back(lock_item(&ctx, id, &depositor, AMOUNT));
        }
        // Seed all 6 while default cap (20) is active, then lower both caps to 5.
        assert_eq!(ctx.client.batch_lock_funds(&seed_items), 6);
        ctx.client.set_batch_size_caps(&5, &5);

        let contributor = Address::generate(&ctx.env);
        let mut six_releases = Vec::new(&ctx.env);
        for &id in &ids_6 {
            six_releases.push_back(ReleaseFundsItem {
                bounty_id: id,
                contributor: contributor.clone(),
            });
        }

        let accounts = [depositor.clone(), contributor.clone()];
        let tracked_depositors = [depositor.clone()];
        let before = capture_state(&ctx, &accounts, &tracked_depositors, &ids_6);

        let err = invoke_release(&ctx, entrypoint, &six_releases)
            .unwrap_err()
            .unwrap();
        assert_eq!(
            err,
            Error::InvalidBatchSize,
            "{}: 6-item batch must fail when release_cap=5",
            entrypoint.label()
        );
        assert_state_unchanged(
            &ctx,
            &before,
            &accounts,
            &tracked_depositors,
            &ids_6,
            entrypoint.label(),
        );

        let mut five_releases = Vec::new(&ctx.env);
        for &id in &ids_6[..5] {
            five_releases.push_back(ReleaseFundsItem {
                bounty_id: id,
                contributor: contributor.clone(),
            });
        }
        let released = invoke_release(&ctx, entrypoint, &five_releases)
            .unwrap()
            .unwrap();
        assert_count_is_all_items(5, released, entrypoint.label());
        assert_eq!(balance_of(&ctx, &contributor), AMOUNT * 5);
        assert_eq!(ctx.client.get_balance(), AMOUNT);
        assert_eq!(
            ctx.client
                .get_escrow_ids_by_status(&EscrowStatus::Released, &0, &50)
                .len(),
            5
        );
        assert_eq!(
            ctx.client
                .get_escrow_ids_by_status(&EscrowStatus::Locked, &0, &50),
            vec![&ctx.env, ids_6[5]]
        );
        assert_invariants_healthy(&ctx);
    }
}

/// Lock and release caps are enforced independently across all five entry points:
/// lowering `lock_cap` does not lower `release_cap` and vice versa.
#[test]
fn runtime_lock_and_release_caps_are_enforced_independently() {
    // Tight lock cap (3), looser release cap (5).
    for (lock_ep, release_ep) in [
        (
            LockEntrypoint::BatchLockFunds,
            ReleaseEntrypoint::BatchReleaseFunds,
        ),
        (
            LockEntrypoint::BatchLock,
            ReleaseEntrypoint::BatchReleaseFunds,
        ),
        (
            LockEntrypoint::BatchLockFundsSoa,
            ReleaseEntrypoint::BatchReleaseFundsSoa,
        ),
    ] {
        let ctx = setup();
        let depositor = funded_depositor(&ctx, 10);
        let contributor = Address::generate(&ctx.env);

        ctx.client.set_batch_size_caps(&3, &5);

        // 4-item lock fails (> lock_cap=3).
        let mut lock_4 = Vec::new(&ctx.env);
        for id in 3001u64..=3004 {
            lock_4.push_back(lock_item(&ctx, id, &depositor, AMOUNT));
        }
        assert_eq!(
            invoke_lock(&ctx, lock_ep, &lock_4).unwrap_err().unwrap(),
            Error::InvalidBatchSize
        );

        // Lock 3 + 2 in two batches (both <= lock_cap=3).
        let mut lock_3 = Vec::new(&ctx.env);
        for id in 3001u64..=3003 {
            lock_3.push_back(lock_item(&ctx, id, &depositor, AMOUNT));
        }
        assert_eq!(invoke_lock(&ctx, lock_ep, &lock_3).unwrap().unwrap(), 3);

        let mut lock_2 = Vec::new(&ctx.env);
        for id in 3004u64..=3005 {
            lock_2.push_back(lock_item(&ctx, id, &depositor, AMOUNT));
        }
        assert_eq!(invoke_lock(&ctx, lock_ep, &lock_2).unwrap().unwrap(), 2);

        // Release all 5 in a single batch (5 <= release_cap=5, even though lock_cap=3).
        let mut release_5 = Vec::new(&ctx.env);
        for id in 3001u64..=3005 {
            release_5.push_back(ReleaseFundsItem {
                bounty_id: id,
                contributor: contributor.clone(),
            });
        }
        assert_eq!(
            invoke_release(&ctx, release_ep, &release_5)
                .unwrap()
                .unwrap(),
            5
        );
    }

    // Looser lock cap (5), tight release cap (3).
    for (lock_ep, release_ep) in [
        (
            LockEntrypoint::BatchLockFunds,
            ReleaseEntrypoint::BatchReleaseFunds,
        ),
        (
            LockEntrypoint::BatchLockFundsSoa,
            ReleaseEntrypoint::BatchReleaseFundsSoa,
        ),
    ] {
        let ctx = setup();
        let depositor = funded_depositor(&ctx, 5);
        let contributor = Address::generate(&ctx.env);

        ctx.client.set_batch_size_caps(&5, &3);

        let mut lock_5 = Vec::new(&ctx.env);
        for id in 4001u64..=4005 {
            lock_5.push_back(lock_item(&ctx, id, &depositor, AMOUNT));
        }
        assert_eq!(invoke_lock(&ctx, lock_ep, &lock_5).unwrap().unwrap(), 5);

        // 4-item release fails (> release_cap=3, even though lock_cap=5).
        let mut release_4 = Vec::new(&ctx.env);
        for id in 4001u64..=4004 {
            release_4.push_back(ReleaseFundsItem {
                bounty_id: id,
                contributor: contributor.clone(),
            });
        }
        assert_eq!(
            invoke_release(&ctx, release_ep, &release_4)
                .unwrap_err()
                .unwrap(),
            Error::InvalidBatchSize
        );

        // 3-item release succeeds (3 <= release_cap=3).
        let mut release_3 = Vec::new(&ctx.env);
        for id in 4001u64..=4003 {
            release_3.push_back(ReleaseFundsItem {
                bounty_id: id,
                contributor: contributor.clone(),
            });
        }
        assert_eq!(
            invoke_release(&ctx, release_ep, &release_3)
                .unwrap()
                .unwrap(),
            3
        );
    }
}

/// Runtime caps must stay within `1..=MAX_BATCH_SIZE`: zero and `MAX_BATCH + 1`
/// are rejected with `InvalidBatchSizeCap` without altering the active caps.
#[test]
fn runtime_batch_cap_bounds_reject_zero_and_above_max_without_mutating_caps() {
    let ctx = setup();
    ctx.client.set_batch_size_caps(&7, &9);

    for (lock_cap, release_cap) in [
        (0u32, 5u32),
        (5, 0),
        (0, 0),
        (MAX_BATCH + 1, 5),
        (5, MAX_BATCH + 1),
        (MAX_BATCH + 1, MAX_BATCH + 1),
    ] {
        assert_eq!(
            ctx.client
                .try_set_batch_size_caps(&lock_cap, &release_cap)
                .unwrap_err()
                .unwrap(),
            Error::InvalidBatchSizeCap,
            "caps ({lock_cap}, {release_cap}) must be rejected"
        );
    }

    assert_eq!(
        ctx.client.get_batch_size_caps(),
        BatchSizeCaps {
            lock_cap: 7,
            release_cap: 9,
        }
    );
    assert_eq!(ctx.client.get_max_batch_size(), 7);
    ctx.env.as_contract(&ctx.contract_id, || {
        assert_eq!(crate::admin::get_max_release_batch_size(ctx.env.clone()), 9);
    });
}

/// The documented default cap value is 20 for both lock and release.
#[test]
fn documented_max_batch_size_is_20() {
    assert_eq!(MAX_BATCH, 20, "docs/batch-failure-semantics.md states 20");
    let ctx = setup();
    assert_eq!(ctx.client.get_max_batch_size(), MAX_BATCH);
    assert_eq!(
        ctx.client.get_batch_size_caps(),
        BatchSizeCaps {
            lock_cap: MAX_BATCH,
            release_cap: MAX_BATCH,
        }
    );
    ctx.env.as_contract(&ctx.contract_id, || {
        assert_eq!(
            crate::admin::get_max_release_batch_size(ctx.env.clone()),
            MAX_BATCH
        );
    });
}

// ===========================================================================
// 4. SoA alignment, return-value contract, and whole-batch retry semantics
// ===========================================================================

/// The SoA entry points reject misaligned parallel arrays as a whole-batch
/// error before any element is touched, leaving balances, records, and indexes
/// unchanged.
#[test]
fn soa_entry_points_reject_misaligned_arrays_without_touching_elements() {
    let ctx = setup();
    let sentinel_depositor = seed_sentinel(&ctx);
    let depositor = funded_depositor(&ctx, 3);
    let contributor = Address::generate(&ctx.env);

    let accounts = [
        sentinel_depositor.clone(),
        depositor.clone(),
        contributor.clone(),
    ];
    let tracked_depositors = [sentinel_depositor, depositor.clone()];
    let tracked_ids = [SENTINEL_BOUNTY_ID, 301u64, 302, 303];
    let before = capture_state(&ctx, &accounts, &tracked_depositors, &tracked_ids);

    // Three bounty ids, but only two depositors/amounts/deadlines.
    let bounty_ids: Vec<u64> = vec![&ctx.env, 301u64, 302u64, 303u64];
    let depositors: Vec<Address> = vec![&ctx.env, depositor.clone(), depositor];
    let amounts: Vec<i128> = vec![&ctx.env, AMOUNT, AMOUNT];
    let deadlines: Vec<u64> = vec![&ctx.env, 0u64, 0u64];

    assert_eq!(
        ctx.client
            .try_batch_lock_funds_soa(&bounty_ids, &depositors, &amounts, &deadlines)
            .unwrap_err()
            .unwrap(),
        Error::BatchSizeMismatch
    );
    assert_state_unchanged(
        &ctx,
        &before,
        &accounts,
        &tracked_depositors,
        &tracked_ids,
        "batch_lock_funds_soa misaligned",
    );

    // Same rule for the release SoA variant (targeting existing sentinel + another id).
    let release_ids: Vec<u64> = vec![&ctx.env, SENTINEL_BOUNTY_ID, 301u64];
    let contributors: Vec<Address> = vec![&ctx.env, contributor];
    assert_eq!(
        ctx.client
            .try_batch_release_funds_soa(&release_ids, &contributors)
            .unwrap_err()
            .unwrap(),
        Error::BatchSizeMismatch
    );
    assert_state_unchanged(
        &ctx,
        &before,
        &accounts,
        &tracked_depositors,
        &tracked_ids,
        "batch_release_funds_soa misaligned",
    );
}

/// The return value identifies the outcome of every element. Under atomicity
/// that means `Ok(n == items.len())` (all settled) or `Err` (zero settled).
/// Pinned by name from `docs/batch-failure-semantics.md`.
#[test]
fn return_value_contract_identifies_every_element() {
    let ctx = setup();
    let depositor = funded_depositor(&ctx, 3);
    let ids: [u64; 2] = [71, 72];

    let ok_items = vec![
        &ctx.env,
        lock_item(&ctx, ids[0], &depositor, AMOUNT),
        lock_item(&ctx, ids[1], &depositor, AMOUNT),
    ];
    match ctx.client.try_batch_lock_funds(&ok_items) {
        Ok(Ok(n)) => {
            assert_count_is_all_items(2, n, "batch_lock_funds");
            assert_settled(&ctx, ids[0]);
            assert_settled(&ctx, ids[1]);
        }
        other => panic!("expected a settled count, got {:?}", other),
    }

    let err_items = vec![
        &ctx.env,
        lock_item(&ctx, 73, &depositor, AMOUNT),
        lock_item(&ctx, 74, &depositor, 0),
    ];
    match ctx.client.try_batch_lock_funds(&err_items) {
        Err(Ok(e)) => assert_eq!(e, Error::InvalidAmount),
        other => panic!("expected InvalidAmount, got {:?}", other),
    }
    assert_not_settled(&ctx, 73);
    assert_not_settled(&ctx, 74);
}

/// After a failed batch there is no remainder: nothing settled, so the caller
/// retries by re-submitting the whole corrected batch without double-charging.
#[test]
fn retry_after_failed_batch_resubmits_the_whole_batch() {
    let ctx = setup();
    let depositor = funded_depositor(&ctx, 4);
    let ids: [u64; 3] = [51, 52, 53];

    let bad_attempt = vec![
        &ctx.env,
        lock_item(&ctx, ids[0], &depositor, AMOUNT),
        lock_item(&ctx, ids[1], &depositor, 0),
        lock_item(&ctx, ids[2], &depositor, AMOUNT),
    ];
    let err = ctx
        .client
        .try_batch_lock_funds(&bad_attempt)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, Error::InvalidAmount);
    for id in ids {
        assert_not_settled(&ctx, id);
    }
    assert_eq!(ctx.client.get_balance(), 0);
    assert_eq!(ctx.client.get_escrow_count(), 0);

    let corrected = vec![
        &ctx.env,
        lock_item(&ctx, ids[0], &depositor, AMOUNT),
        lock_item(&ctx, ids[1], &depositor, AMOUNT),
        lock_item(&ctx, ids[2], &depositor, AMOUNT),
    ];
    let settled = ctx.client.batch_lock_funds(&corrected);
    assert_count_is_all_items(3, settled, "retry of the corrected batch");

    for id in ids {
        assert_settled(&ctx, id);
    }
    assert_eq!(ctx.client.get_balance(), AMOUNT * 3);
    assert_eq!(ctx.client.get_escrow_count(), 3);
    assert_invariants_healthy(&ctx);
}

/// A failed batch does not consume its bounty IDs; a subsequent batch can claim
/// them cleanly. Pinned by name from `docs/batch-failure-semantics.md`.
#[test]
fn failed_batch_does_not_consume_its_bounty_ids() {
    let ctx = setup();
    let depositor = funded_depositor(&ctx, 2);

    let failing = vec![
        &ctx.env,
        lock_item(&ctx, 61, &depositor, AMOUNT),
        lock_item(&ctx, 61, &depositor, AMOUNT),
    ];
    assert_eq!(
        ctx.client
            .try_batch_lock_funds(&failing)
            .unwrap_err()
            .unwrap(),
        Error::DuplicateBountyId
    );
    assert_not_settled(&ctx, 61);

    let retry = vec![&ctx.env, lock_item(&ctx, 61, &depositor, AMOUNT)];
    assert_eq!(ctx.client.batch_lock_funds(&retry), 1);
    assert_settled(&ctx, 61);
}

// ===========================================================================
// 5. Regression tests for contract error-path cleanup & overflow validation
// ===========================================================================

/// Direct (in-frame) invocations of `batch_lock_funds` and `batch_release_funds`
/// must release the reentrancy guard on `?`-propagated error paths
/// (`ParticipantBlocked`, `InvalidAmount` total overflow, `EscrowFrozen`) so
/// subsequent operations never trip a stale guard, and total lock amount
/// overflow must fail cleanly in validation rather than panicking after effects.
#[test]
fn direct_batch_error_paths_release_reentrancy_guard_and_reject_total_overflow() {
    let ctx = setup();
    let blocked = funded_depositor(&ctx, 1);
    let ok_dep = funded_depositor(&ctx, 2);
    let contributor = Address::generate(&ctx.env);

    // 1. ParticipantBlocked on direct batch_lock_funds leaves guard idle.
    ctx.client
        .set_filter_mode(&ParticipantFilterMode::BlocklistOnly);
    ctx.client.set_blocklist(&blocked, &true);

    let blocked_items = vec![
        &ctx.env,
        lock_item(&ctx, 701, &ok_dep, AMOUNT),
        lock_item(&ctx, 702, &blocked, AMOUNT),
    ];
    ctx.env.as_contract(&ctx.contract_id, || {
        assert_eq!(
            BountyEscrowContract::batch_lock_funds(ctx.env.clone(), blocked_items),
            Err(Error::ParticipantBlocked)
        );
        assert!(
            !crate::reentrancy_guard::is_active(&ctx.env),
            "reentrancy guard leaked after ParticipantBlocked"
        );
    });

    // 2. Total amount i128 overflow fails cleanly in validation (not via unwrap
    //    panic after writing storage) and leaves guard idle and state untouched.
    let overflow_items = vec![
        &ctx.env,
        lock_item(&ctx, 703, &ok_dep, i128::MAX),
        lock_item(&ctx, 704, &ok_dep, 1),
    ];
    ctx.env.as_contract(&ctx.contract_id, || {
        assert_eq!(
            BountyEscrowContract::batch_lock_funds(ctx.env.clone(), overflow_items),
            Err(Error::InvalidAmount)
        );
        assert!(
            !crate::reentrancy_guard::is_active(&ctx.env),
            "reentrancy guard leaked after total-amount overflow"
        );
    });
    assert_not_settled(&ctx, 703);
    assert_not_settled(&ctx, 704);
    assert_eq!(ctx.client.get_escrow_count(), 0);

    // 3. EscrowFrozen on direct batch_release_funds leaves guard idle.
    let valid_lock = vec![&ctx.env, lock_item(&ctx, 705, &ok_dep, AMOUNT)];
    assert_eq!(ctx.client.batch_lock_funds(&valid_lock), 1);
    ctx.client.freeze_escrow(&705, &None);

    let frozen_release = vec![
        &ctx.env,
        ReleaseFundsItem {
            bounty_id: 705,
            contributor: contributor.clone(),
        },
    ];
    ctx.env.as_contract(&ctx.contract_id, || {
        assert_eq!(
            BountyEscrowContract::batch_release_funds(ctx.env.clone(), frozen_release),
            Err(Error::EscrowFrozen)
        );
        assert!(
            !crate::reentrancy_guard::is_active(&ctx.env),
            "reentrancy guard leaked after EscrowFrozen"
        );
    });

    // After unfreezing, normal batch release succeeds without tripping the guard.
    ctx.client.unfreeze_escrow(&705);
    let ok_release = vec![
        &ctx.env,
        ReleaseFundsItem {
            bounty_id: 705,
            contributor,
        },
    ];
    assert_eq!(ctx.client.batch_release_funds(&ok_release), 1);
    assert_invariants_healthy(&ctx);
}
