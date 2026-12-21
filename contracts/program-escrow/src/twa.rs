//! Time-weighted average (TWA) metrics over a rolling 24-hour window.
//!
//! Activity is aggregated into 24 hourly buckets keyed by `period_id % 24`
//! where `period_id = ledger_timestamp / TWA_PERIOD_SECS`. Updates are O(1)
//! and storage is bounded to 24 buckets plus the last lock timestamp.

use crate::types::{DataKey, TimeWeightedMetrics, TwaBucket};
use soroban_sdk::Env;

/// Length of a single bucket period in seconds (1 hour).
pub const TWA_PERIOD_SECS: u64 = 3_600;
/// Number of hourly buckets retained in the rolling window.
pub const TWA_BUCKET_COUNT: u64 = 24;
/// Total window length in seconds (24 hours).
pub const TWA_WINDOW_SECS: u64 = TWA_PERIOD_SECS * TWA_BUCKET_COUNT;

fn current_period(env: &Env) -> u64 {
    env.ledger().timestamp() / TWA_PERIOD_SECS
}

fn bucket_index(period_id: u64) -> u32 {
    (period_id % TWA_BUCKET_COUNT) as u32
}

fn load_bucket(env: &Env, period_id: u64, index: u32) -> TwaBucket {
    let key = DataKey::TwaBucket(index);
    match env
        .storage()
        .instance()
        .get::<DataKey, TwaBucket>(&key)
    {
        Some(bucket) if bucket.period_id == period_id => bucket,
        _ => TwaBucket {
            period_id,
            sum_lock_amount: 0,
            lock_count: 0,
            sum_settlement_time: 0,
            settlement_count: 0,
        },
    }
}

/// Record a successful lock of `amount` in the current hourly bucket.
pub fn record_lock(env: &Env, amount: i128) {
    let now = env.ledger().timestamp();
    let period_id = current_period(env);
    let index = bucket_index(period_id);

    let mut bucket = load_bucket(env, period_id, index);
    bucket.period_id = period_id;
    bucket.sum_lock_amount = bucket.sum_lock_amount.saturating_add(amount);
    bucket.lock_count = bucket.lock_count.saturating_add(1);

    env.storage()
        .instance()
        .set(&DataKey::TwaBucket(index), &bucket);
    env.storage()
        .instance()
        .set(&DataKey::TwaLastLock, &now);
}

/// Record `count` successful payouts in the current hourly bucket.
///
/// Each payout's settlement time is `payout_timestamp - last_lock_timestamp`,
/// saturating at zero when no lock timestamp is available or the clock is
/// behind the last lock.
pub fn record_settlement(env: &Env, count: u64) {
    if count == 0 {
        return;
    }

    let now = env.ledger().timestamp();
    let period_id = current_period(env);
    let index = bucket_index(period_id);

    let last_lock_ts: u64 = env
        .storage()
        .instance()
        .get(&DataKey::TwaLastLock)
        .unwrap_or(now);
    let settlement_time = now.saturating_sub(last_lock_ts);

    let mut bucket = load_bucket(env, period_id, index);
    bucket.period_id = period_id;
    bucket.sum_settlement_time = bucket
        .sum_settlement_time
        .saturating_add(settlement_time.saturating_mul(count));
    bucket.settlement_count = bucket.settlement_count.saturating_add(count);

    env.storage()
        .instance()
        .set(&DataKey::TwaBucket(index), &bucket);
}

/// Compute time-weighted average metrics over the last 24 hourly periods.
pub fn snapshot(env: &Env) -> TimeWeightedMetrics {
    let now_period = current_period(env);

    let mut sum_lock_amount: i128 = 0;
    let mut lock_count: u64 = 0;
    let mut sum_settlement_time: u64 = 0;
    let mut settlement_count: u64 = 0;

    let mut index = 0u32;
    while index < TWA_BUCKET_COUNT as u32 {
        if let Some(bucket) = env
            .storage()
            .instance()
            .get::<DataKey, TwaBucket>(&DataKey::TwaBucket(index))
        {
            let age = now_period.saturating_sub(bucket.period_id);
            if bucket.period_id <= now_period && age < TWA_BUCKET_COUNT {
                sum_lock_amount = sum_lock_amount.saturating_add(bucket.sum_lock_amount);
                lock_count = lock_count.saturating_add(bucket.lock_count);
                sum_settlement_time =
                    sum_settlement_time.saturating_add(bucket.sum_settlement_time);
                settlement_count = settlement_count.saturating_add(bucket.settlement_count);
            }
        }
        index += 1;
    }

    let avg_lock_size = if lock_count == 0 {
        0
    } else {
        sum_lock_amount / (lock_count as i128)
    };
    let avg_settlement_time_secs = if settlement_count == 0 {
        0
    } else {
        sum_settlement_time / settlement_count
    };

    TimeWeightedMetrics {
        window_secs: TWA_WINDOW_SECS,
        avg_lock_size,
        avg_settlement_time_secs,
        lock_count,
        settlement_count,
    }
}
