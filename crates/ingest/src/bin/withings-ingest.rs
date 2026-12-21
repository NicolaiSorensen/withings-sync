//! The ingest daemon: `withings-ingest`.
//!
//! It never signs in. It refreshes the seeded OAuth grant, backfills the whole history
//! once under a daily budget, then polls for changes. A refused refresh token is recorded
//! and waited on; the process does not exit, so a dead grant cannot become a restart storm.
//!
//! `withings-ingest --once` does one round instead (backfill until done or out of budget,
//! then one pass) and exits, for a scheduler to run: 0 when the pass completed, 2 when
//! only the owner can fix it (no session, refused refresh token, no client credentials),
//! 1 for anything else.

use std::process::ExitCode;

use withings_client::Client;
use withings_core::db::{create_pool, ensure_schema};
use withings_core::store::sync as sync_store;
use withings_ingest::config::IngestSettings;
use withings_ingest::runner::{LOOP, PassReport, RunError, Runner, load_session};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "withings_ingest=info,info".into()),
        )
        .init();
    let once = std::env::args().skip(1).any(|a| a == "--once");

    let settings = match IngestSettings::from_env() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("configuration error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let pool = match create_pool(settings.dsn.expose()).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cannot connect to the database: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = ensure_schema(&pool).await {
        eprintln!("cannot apply the schema: {e}");
        return ExitCode::FAILURE;
    }

    loop {
        let session = match load_session(&pool, &settings.account, settings.session_from.as_deref())
            .await
        {
            Ok(Some(s)) => s,
            Ok(None) => {
                tracing::warn!("no session: seed one, then I will pick it up");
                let _ =
                    sync_store::record_auth_error(&pool, &settings.account, "no session seeded")
                        .await;
                if once {
                    return ExitCode::from(2);
                }
                tokio::time::sleep(settings.auth_retry).await;
                continue;
            }
            Err(e) => {
                tracing::error!(%e, "cannot load the session");
                if once {
                    return ExitCode::FAILURE;
                }
                tokio::time::sleep(settings.poll_interval).await;
                continue;
            }
        };

        let mut runner = Runner::new(
            pool.clone(),
            settings.account.clone(),
            settings.backfill_budget,
            Client::new(),
            settings.credentials.clone(),
            session,
        );

        let error = if once {
            match round(&mut runner, settings.backfill_budget).await {
                Ok(report) => {
                    let _ = sync_store::clear_auth_error(&pool, &settings.account).await;
                    log_pass(&report);
                    return ExitCode::SUCCESS;
                }
                Err(e) => e,
            }
        } else {
            run(&mut runner, &pool, &settings).await
        };

        if error.needs_owner() {
            tracing::error!(%error, "waiting for the owner to sign in again and re-seed");
            let _ =
                sync_store::record_auth_error(&pool, &settings.account, &error.to_string()).await;
            if once {
                return ExitCode::from(2);
            }
            tokio::time::sleep(settings.auth_retry).await;
        } else {
            tracing::error!(%error, "pass failed; retrying after the poll interval");
            let _ = sync_store::record_error(&pool, LOOP, &error.to_string()).await;
            if once {
                return ExitCode::FAILURE;
            }
            tokio::time::sleep(settings.poll_interval).await;
        }
    }
}

fn log_pass(report: &PassReport) {
    tracing::info!(
        groups = report.groups,
        revised = report.revised,
        deleted = report.deleted,
        "pass complete"
    );
}

/// One scheduled round: backfill until done or out of budget, then one pass.
/// A step returns false both for "more pages" and for "today's budget is spent", so it is
/// tried at most `budget + 1` times: every fetching step spends one unit of the budget.
async fn round(runner: &mut Runner<Client>, budget: i64) -> Result<PassReport, RunError> {
    for _ in 0..=budget.max(0) {
        if runner.backfill_step().await? {
            break;
        }
    }
    runner.pass().await
}

/// Run until an error bubbles up (the caller decides how long to wait on it). Backfill to
/// completion, then poll forever.
async fn run(
    runner: &mut Runner<Client>,
    pool: &sqlx::postgres::PgPool,
    settings: &IngestSettings,
) -> RunError {
    loop {
        // Backfill one step at a time until done, pausing when the budget is spent.
        match runner.backfill_step().await {
            Ok(true) => {}
            Ok(false) => {
                // More history, or the budget is spent for today: pause, then continue.
                let _ = sync_store::clear_auth_error(pool, &settings.account).await;
                tokio::time::sleep(settings.poll_interval).await;
                continue;
            }
            Err(e) => return e,
        }
        match runner.pass().await {
            Ok(report) => {
                let _ = sync_store::clear_auth_error(pool, &settings.account).await;
                log_pass(&report);
            }
            Err(e) => return e,
        }
        tokio::time::sleep(settings.poll_interval).await;
    }
}
