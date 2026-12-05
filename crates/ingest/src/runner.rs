//! The ingest loops. A pass makes sure the access token is good (refreshing it, and
//! persisting the new tokens before any further request), then syncs the owner's
//! measurements from the watermark forward. Backfill walks the whole history once under a
//! daily request budget.
//!
//! A refresh Withings refuses is a `RunError::Rejected` the caller records and waits on;
//! the loop never exits on it.

use serde_json::{Value, json};
use sqlx::postgres::PgPool;
use withings_client::{ClientError, Credentials, MeasPage, Session};
use withings_core::store::{measures, people, raw, session as session_store, sync};

use crate::normalize;
use crate::source::Source;

/// The loop name under which the poll watermark and backfill flag live.
pub const LOOP: &str = "sync";

/// Refresh the access token when it has less than this many seconds left.
pub const REFRESH_MARGIN_SECS: i64 = 10 * 60;

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("Withings refused the refresh token (status {0})")]
    Rejected(i64),
    #[error("no client credentials: set WITHINGS_CLIENT_ID and WITHINGS_CLIENT_SECRET")]
    NoCredentials,
    #[error("rate limited")]
    Throttled,
    #[error("client error: {0}")]
    Client(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

impl RunError {
    /// Errors only a human can fix (a new sign-in, or configuration).
    pub fn needs_owner(&self) -> bool {
        matches!(self, RunError::Rejected(_) | RunError::NoCredentials)
    }
}

impl From<ClientError> for RunError {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Rejected(c) => RunError::Rejected(c),
            ClientError::Throttled => RunError::Throttled,
            other => RunError::Client(other.to_string()),
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct PassReport {
    pub groups: u64,
    pub revised: u64,
    pub deleted: u64,
}

pub struct Runner<S> {
    pool: PgPool,
    account: String,
    budget: i64,
    source: S,
    creds: Option<Credentials>,
    session: Session,
    backfill_offset: i64,
}

impl<S: Source> Runner<S> {
    pub fn new(
        pool: PgPool,
        account: String,
        budget: i64,
        source: S,
        creds: Option<Credentials>,
        session: Session,
    ) -> Self {
        Self {
            pool,
            account,
            budget,
            source,
            creds,
            session,
            backfill_offset: 0,
        }
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Make sure the access token is usable, refreshing it when it is missing, close to
    /// expiry, or `force`d (Withings refused it).
    ///
    /// The refresh runs with the stored session row locked. When another ingester has
    /// already rotated the tokens, its session is adopted instead of spending a refresh
    /// token that is already dead. The new tokens are saved, and committed, **before** any
    /// further request: the old refresh token dies once the new access token is used.
    async fn authenticate(&mut self, force: bool) -> Result<(), RunError> {
        let now = chrono::Utc::now().timestamp();
        if !force && self.session.access_valid(now, REFRESH_MARGIN_SECS) {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        if let Some(stored) = session_store::load_for_update(&mut tx, &self.account).await?
            && let Ok(stored) = serde_json::from_value::<Session>(stored)
            && stored.refresh_token != self.session.refresh_token
        {
            tracing::info!("another run already refreshed the tokens; using those");
            let stale_access = self.session.access_token.clone();
            self.session = stored;
            let usable = self.session.access_valid(now, REFRESH_MARGIN_SECS)
                && !(force && self.session.access_token == stale_access);
            if usable {
                tx.commit().await?;
                return Ok(());
            }
        }
        let creds = self.creds.as_ref().ok_or(RunError::NoCredentials)?;
        match self.source.refresh(creds, &self.session, now).await {
            Ok(fresh) => {
                session_store::save(&mut tx, &self.account, &json!(fresh)).await?;
                tx.commit().await?;
                self.session = fresh;
                // The grant works: a recorded auth error ("no session seeded", a refused
                // refresh) no longer describes it, and must not let a stale seed replace it.
                sync::clear_auth_error(&self.pool, &self.account).await?;
                tracing::info!("tokens refreshed; new session saved");
                Ok(())
            }
            Err(ClientError::Rejected(code)) => {
                tracing::error!(code, "the refresh token was rejected");
                Err(RunError::Rejected(code))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// One getmeas page. An access token Withings refuses before its expiry is refreshed
    /// once and the page asked for again.
    async fn page(&mut self, lastupdate: i64, offset: i64) -> Result<MeasPage, RunError> {
        match self
            .source
            .measures(&self.session, lastupdate, offset)
            .await
        {
            Err(ClientError::Unauthorized(code)) => {
                tracing::warn!(code, "the access token was refused; refreshing");
                self.authenticate(true).await?;
                Ok(self
                    .source
                    .measures(&self.session, lastupdate, offset)
                    .await?)
            }
            other => Ok(other?),
        }
    }

    /// The owner's Withings userid, from the grant, with its person row in place.
    async fn owner(&mut self) -> Result<i64, RunError> {
        let owner = self.session.userid.ok_or_else(|| {
            RunError::Client("the session carries no userid; seed it with one".to_owned())
        })?;
        let mut conn = self.pool.acquire().await?;
        people::ensure(&mut conn, owner, true).await?;
        Ok(owner)
    }

    /// Store one page: the raw answer first, then its groups. Returns (new, revised,
    /// deleted).
    async fn store_page(
        &self,
        owner: i64,
        key: &str,
        page: &MeasPage,
    ) -> Result<(u64, u64, u64), RunError> {
        let mut conn = self.pool.acquire().await?;
        raw::upsert(&mut conn, "getmeas", key, &page.raw).await?;
        let (mut groups, mut revised, mut deleted) = (0u64, 0u64, 0u64);
        for g in &page.groups {
            let mut mg = match normalize::group(g) {
                Ok(mg) => mg,
                Err(e) => {
                    tracing::warn!(%e, "skipping a group the parser does not understand");
                    continue;
                }
            };
            mg.person_id = Some(owner);
            if normalize::group_is_deleted(g) {
                measures::upsert_group(&mut conn, &mg).await?;
                measures::mark_deleted(&mut conn, mg.grpid).await?;
                deleted += 1;
            } else {
                match measures::upsert_group(&mut conn, &mg).await? {
                    withings_core::models::GroupChange::New => groups += 1,
                    withings_core::models::GroupChange::Revised => revised += 1,
                    withings_core::models::GroupChange::Unchanged => {}
                }
            }
        }
        Ok((groups, revised, deleted))
    }

    /// One poll pass: refresh if due, then sync the owner's groups from the watermark,
    /// paging by offset.
    pub async fn pass(&mut self) -> Result<PassReport, RunError> {
        self.authenticate(false).await?;
        let owner = self.owner().await?;
        let watermark = sync::watermark(&self.pool, LOOP).await?.unwrap_or(0);
        let mut report = PassReport::default();
        let mut newest = watermark;
        let mut offset = 0;
        loop {
            let page = self.page(watermark, offset).await?;
            newest = newest.max(page.updatetime);
            let (g, r, d) = self
                .store_page(owner, &format!("{owner}:{watermark}:{offset}"), &page)
                .await?;
            report.groups += g;
            report.revised += r;
            report.deleted += d;
            match page.next_offset {
                Some(next) if page.more && next != offset => offset = next,
                _ => break,
            }
        }
        if newest > watermark {
            sync::set_watermark(&self.pool, LOOP, newest).await?;
        }
        sync::record_ok(&self.pool, LOOP).await?;
        Ok(report)
    }

    /// One backfill step: spend one request's budget to page the owner's full history from
    /// the start. Returns true when the history is exhausted (backfill done). Returns
    /// false — without fetching — when the daily budget is spent.
    pub async fn backfill_step(&mut self) -> Result<bool, RunError> {
        if sync::is_backfill_done(&self.pool, LOOP).await? {
            return Ok(true);
        }
        if !sync::take_budget(&self.pool, LOOP, 1, self.budget).await? {
            return Ok(false);
        }
        self.authenticate(false).await?;
        let owner = self.owner().await?;
        let offset = self.backfill_offset;
        let page = self.page(0, offset).await?;
        self.store_page(owner, &format!("backfill:{owner}:{offset}"), &page)
            .await?;
        match page.next_offset {
            Some(next) if page.more && next != offset => {
                self.backfill_offset = next;
                Ok(false)
            }
            _ => {
                sync::mark_backfill_done(&self.pool, LOOP).await?;
                Ok(true)
            }
        }
    }
}

/// Load the session from the DB, or seed it from a file. `None` means no session is
/// available and the caller must wait for the owner to seed one.
///
/// The database wins over the seed file, so a seed left mounted cannot roll back a working
/// session to its spent refresh token. The one exception is a session already known to be
/// dead (an auth error is recorded): a seed with a different refresh token then replaces it,
/// so signing in again needs no manual clean-up.
///
/// The seed is stored as the parsed [`Session`], not verbatim, so the client id and secret
/// the sign-in script also writes into the file never reach the database.
pub async fn load_session(
    pool: &PgPool,
    account: &str,
    seed_path: Option<&str>,
) -> Result<Option<Session>, RunError> {
    let stored = match session_store::load(pool, account).await? {
        Some(value) => Some(serde_json::from_value::<Session>(value).map_err(|_| {
            RunError::Client("the stored session is not an OAuth session; seed again".to_owned())
        })?),
        None => None,
    };
    let Some(path) = seed_path else {
        return Ok(stored);
    };
    if let Some(current) = &stored
        && sync::auth_error(pool, account).await?.is_none()
    {
        return Ok(Some(current.clone()));
    }
    // serde's messages can quote a value, so the reasons are fixed strings.
    let seed = std::fs::read_to_string(path)
        .map_err(|e| format!("unreadable: {}", e.kind()))
        .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|_| "not JSON".to_owned()))
        .and_then(|v| {
            serde_json::from_value::<Session>(v)
                .map_err(|_| "not a session: it needs a string refresh_token".to_owned())
        });
    match seed {
        Ok(seed) if stored.as_ref().map(|s| &s.refresh_token) != Some(&seed.refresh_token) => {
            let mut conn = pool.acquire().await?;
            session_store::save(&mut conn, account, &json!(seed)).await?;
            tracing::info!("seeded the session from {path}");
            Ok(Some(seed))
        }
        Ok(_) => Ok(stored),
        // The reason only: never the file's content.
        Err(reason) => {
            tracing::warn!(path, %reason, "the seed file was not accepted");
            Ok(stored)
        }
    }
}
