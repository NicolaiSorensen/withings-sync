//! Loop bookkeeping: last runs, the auth-error flag, and the daily request budget.

use chrono::{DateTime, Utc};
use sqlx::{Row, postgres::PgPool};

pub async fn record_ok(pool: &PgPool, loop_: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO sync_state (loop, last_run_at, last_ok_at, last_error) \
         VALUES ($1, now(), now(), NULL) \
         ON CONFLICT (loop) DO UPDATE SET last_run_at = now(), last_ok_at = now(), last_error = NULL",
    )
    .bind(loop_)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_error(pool: &PgPool, loop_: &str, error: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO sync_state (loop, last_run_at, last_error) VALUES ($1, now(), $2) \
         ON CONFLICT (loop) DO UPDATE SET last_run_at = now(), last_error = EXCLUDED.last_error",
    )
    .bind(loop_)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_auth_error(pool: &PgPool, account: &str, error: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO account (id, last_auth_error, last_auth_error_at, updated_at) \
         VALUES ($1, $2, now(), now()) \
         ON CONFLICT (id) DO UPDATE SET last_auth_error = EXCLUDED.last_auth_error, \
           last_auth_error_at = now(), updated_at = now()",
    )
    .bind(account)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(())
}

/// The access token lasts about three hours and the ingester refreshes it before it runs
/// out, so a last refresh older than this means the ingester has stopped refreshing.
pub const REFRESH_OVERDUE_HOURS: i64 = 12;
/// How long an unused refresh token stays valid, per the Withings documentation.
pub const REFRESH_TOKEN_DAYS: i64 = 365;

/// When the account's tokens were last refreshed (or seeded), if they ever were.
pub async fn session_renewed_at(
    pool: &PgPool,
    account: &str,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    Ok(
        sqlx::query_scalar("SELECT session_renewed_at FROM account WHERE id = $1")
            .bind(account)
            .fetch_optional(pool)
            .await?
            .flatten(),
    )
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AuthRow {
    pub id: String,
    pub session_renewed_at: Option<DateTime<Utc>>,
    pub last_auth_error: Option<String>,
    pub last_auth_error_at: Option<DateTime<Utc>>,
}

pub async fn auth_status(pool: &PgPool) -> sqlx::Result<Vec<AuthRow>> {
    sqlx::query_as(
        "SELECT id, session_renewed_at, last_auth_error, last_auth_error_at FROM account ORDER BY id",
    )
    .fetch_all(pool)
    .await
}

/// The recorded auth error for an account, if there is one.
pub async fn auth_error(pool: &PgPool, account: &str) -> sqlx::Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT last_auth_error FROM account WHERE id = $1")
            .bind(account)
            .fetch_optional(pool)
            .await?
            .flatten(),
    )
}

pub async fn clear_auth_error(pool: &PgPool, account: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE account SET last_auth_error = NULL, last_auth_error_at = NULL, updated_at = now() \
         WHERE id = $1 AND last_auth_error IS NOT NULL",
    )
    .bind(account)
    .execute(pool)
    .await?;
    Ok(())
}

/// Try to spend `n` requests against today's `ceiling`. The day is UTC, counted in the
/// row, so a restart does not hand out a fresh allowance. Returns false when the ceiling
/// is reached; the backfill then waits for the next day.
pub async fn take_budget(pool: &PgPool, loop_: &str, n: i64, ceiling: i64) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "INSERT INTO sync_state (loop, budget_day, budget_spent) VALUES ($1, current_date, 0) \
         ON CONFLICT (loop) DO UPDATE SET \
           budget_day = CASE WHEN sync_state.budget_day = current_date THEN sync_state.budget_day ELSE current_date END, \
           budget_spent = CASE WHEN sync_state.budget_day = current_date THEN sync_state.budget_spent ELSE 0 END \
         RETURNING budget_spent",
    )
    .bind(loop_)
    .fetch_one(&mut *tx)
    .await?;
    let spent: i64 = row.get("budget_spent");
    if spent + n > ceiling {
        tx.commit().await?;
        return Ok(false);
    }
    sqlx::query("UPDATE sync_state SET budget_spent = budget_spent + $2 WHERE loop = $1")
        .bind(loop_)
        .bind(n)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// A loop's state for the `status` tool.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct StatusRow {
    pub loop_name: String,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_ok_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub budget_day: Option<chrono::NaiveDate>,
    pub budget_spent: i64,
    pub backfill_done: bool,
}

pub async fn status(pool: &PgPool) -> sqlx::Result<Vec<StatusRow>> {
    sqlx::query_as(
        "SELECT loop AS loop_name, last_run_at, last_ok_at, last_error, budget_day, \
            budget_spent, backfill_done FROM sync_state ORDER BY loop",
    )
    .fetch_all(pool)
    .await
}

/// The poll watermark (max Withings `updatetime` seen), as unix seconds.
pub async fn watermark(pool: &PgPool, loop_: &str) -> sqlx::Result<Option<i64>> {
    let ts: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT backfill_cursor FROM sync_state WHERE loop = $1")
            .bind(loop_)
            .fetch_optional(pool)
            .await?
            .flatten();
    Ok(ts.map(|t| t.timestamp()))
}

/// Advance the watermark, never backwards.
pub async fn set_watermark(pool: &PgPool, loop_: &str, epoch: i64) -> sqlx::Result<()> {
    let ts = DateTime::<Utc>::from_timestamp(epoch, 0);
    sqlx::query(
        "INSERT INTO sync_state (loop, backfill_cursor) VALUES ($1, $2) \
         ON CONFLICT (loop) DO UPDATE SET backfill_cursor = \
           GREATEST(sync_state.backfill_cursor, EXCLUDED.backfill_cursor)",
    )
    .bind(loop_)
    .bind(ts)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn is_backfill_done(pool: &PgPool, loop_: &str) -> sqlx::Result<bool> {
    Ok(
        sqlx::query_scalar::<_, bool>("SELECT backfill_done FROM sync_state WHERE loop = $1")
            .bind(loop_)
            .fetch_optional(pool)
            .await?
            .unwrap_or(false),
    )
}

pub async fn mark_backfill_done(pool: &PgPool, loop_: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO sync_state (loop, backfill_done) VALUES ($1, true) \
         ON CONFLICT (loop) DO UPDATE SET backfill_done = true",
    )
    .bind(loop_)
    .execute(pool)
    .await?;
    Ok(())
}
