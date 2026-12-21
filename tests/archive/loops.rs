//! Runner tests against a fake Source and the shared test database: rotated tokens are
//! saved before the next request, a valid access token is not refreshed, a refused
//! refresh is a rejection (not a crash), tokens another run rotated are adopted, a refused
//! access token is refreshed once, a deleted group is marked, and backfill respects the
//! budget and finishes.

use std::sync::Mutex;

use serde_json::{Value, json};
use withings_client::{ClientError, Credentials, Hidden, MeasPage, Session};
use withings_ingest::runner::{self, RunError, Runner};
use withings_ingest::source::Source;

use crate::support::db_test;

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// A session whose access token is good for another two hours.
fn live_session() -> Session {
    Session {
        refresh_token: "r0".into(),
        access_token: Some("a0".into()),
        access_expires_at: Some(now() + 7200),
        userid: Some(7),
    }
}

/// A session whose access token has run out.
fn expired_session() -> Session {
    Session {
        access_expires_at: Some(now() - 60),
        ..live_session()
    }
}

fn creds() -> Option<Credentials> {
    Some(Credentials {
        client_id: "client-alpha".into(),
        client_secret: Hidden::new("hush"),
    })
}

/// A fake that records every access token it was handed and serves canned pages.
/// `refresh_rejects` refuses the refresh token; `refuse_access` refuses this access token.
#[derive(Default)]
struct Fake {
    seen_access: Mutex<Vec<String>>,
    refreshed_with: Mutex<Vec<String>>,
    refresh_rejects: bool,
    refuse_access: Option<&'static str>,
    groups: Vec<Value>,
}

impl Source for Fake {
    async fn refresh(
        &self,
        _creds: &Credentials,
        s: &Session,
        now: i64,
    ) -> Result<Session, ClientError> {
        let mut used = self.refreshed_with.lock().unwrap();
        used.push(s.refresh_token.clone());
        if self.refresh_rejects {
            return Err(ClientError::Rejected(503));
        }
        let n = used.len();
        Ok(Session {
            refresh_token: format!("r{n}"),
            access_token: Some(format!("a{n}")),
            access_expires_at: Some(now + 10_800),
            userid: s.userid,
        })
    }
    async fn measures(
        &self,
        s: &Session,
        _lastupdate: i64,
        offset: i64,
    ) -> Result<MeasPage, ClientError> {
        let token = s.access_token.clone().unwrap_or_default();
        self.seen_access.lock().unwrap().push(token.clone());
        if self.refuse_access == Some(token.as_str()) {
            return Err(ClientError::Unauthorized(401));
        }
        let groups = if offset == 0 {
            self.groups.clone()
        } else {
            vec![]
        };
        Ok(MeasPage {
            groups,
            updatetime: 1710000000,
            more: false,
            next_offset: None,
            raw: json!({}),
        })
    }
}

fn weigh_in(grpid: i64) -> Value {
    json!({"grpid": grpid, "date": 1710000000, "measures": [{"value": 70, "type": 1, "unit": 0}]})
}

async fn stored(pool: &sqlx::PgPool) -> Value {
    sqlx::query_scalar("SELECT session FROM ingest_session WHERE account_id = 'owner'")
        .fetch_one(pool)
        .await
        .unwrap()
}

db_test!(rotated_tokens_are_saved_before_the_next_request, |f| {
    let fake = Fake {
        groups: vec![weigh_in(1)],
        ..Default::default()
    };
    let mut runner = Runner::new(
        f.pool.clone(),
        "owner".into(),
        500,
        fake,
        creds(),
        expired_session(),
    );
    runner.pass().await.unwrap();
    let s = stored(&f.pool).await;
    assert_eq!(s.get("refresh_token").and_then(Value::as_str), Some("r1"));
    assert_eq!(s.get("access_token").and_then(Value::as_str), Some("a1"));
    assert_eq!(runner.session().refresh_token, "r1");
    assert!(
        !s.to_string().contains("hush"),
        "the client secret is never stored"
    );
    let owner: bool = sqlx::query_scalar("SELECT is_owner FROM person WHERE id = 7")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert!(owner, "the grant's userid is the owner");
});

db_test!(a_valid_access_token_is_not_refreshed, |f| {
    let fake = Fake {
        groups: vec![weigh_in(9)],
        ..Default::default()
    };
    let mut runner = Runner::new(
        f.pool.clone(),
        "owner".into(),
        500,
        fake,
        creds(),
        live_session(),
    );
    runner.pass().await.unwrap();
    assert_eq!(runner.session().refresh_token, "r0");
    let present: bool = sqlx::query_scalar(
        "SELECT exists(SELECT 1 FROM measure_group WHERE grpid = 9 AND person_id = 7)",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(present);
});

db_test!(a_refused_refresh_is_a_rejection_not_a_crash, |f| {
    let fake = Fake {
        refresh_rejects: true,
        ..Default::default()
    };
    let mut runner = Runner::new(
        f.pool.clone(),
        "owner".into(),
        500,
        fake,
        creds(),
        expired_session(),
    );
    let err = runner.pass().await.unwrap_err();
    assert!(matches!(err, RunError::Rejected(503)), "{err:?}");
    assert!(err.needs_owner());
});

db_test!(no_client_credentials_needs_the_owner, |f| {
    let mut runner = Runner::new(
        f.pool.clone(),
        "owner".into(),
        500,
        Fake::default(),
        None,
        expired_session(),
    );
    let err = runner.pass().await.unwrap_err();
    assert!(matches!(err, RunError::NoCredentials), "{err:?}");
});

db_test!(tokens_another_run_rotated_are_adopted, |f| {
    // The database already holds newer tokens than this runner (another run refreshed):
    // spending the old refresh token would fail, so the stored session is used instead.
    let newer = Session {
        refresh_token: "r-other".into(),
        access_token: Some("a-other".into()),
        access_expires_at: Some(now() + 7200),
        userid: Some(7),
    };
    let mut conn = f.pool.acquire().await.unwrap();
    withings_core::store::session::save(&mut conn, "owner", &json!(newer))
        .await
        .unwrap();
    drop(conn);
    let fake = Fake::default();
    let mut runner = Runner::new(
        f.pool.clone(),
        "owner".into(),
        500,
        fake,
        creds(),
        expired_session(),
    );
    runner.pass().await.unwrap();
    assert_eq!(runner.session().refresh_token, "r-other");
});

db_test!(a_refused_access_token_is_refreshed_once, |f| {
    let fake = Fake {
        refuse_access: Some("a0"),
        groups: vec![weigh_in(4)],
        ..Default::default()
    };
    let mut runner = Runner::new(
        f.pool.clone(),
        "owner".into(),
        500,
        fake,
        creds(),
        live_session(),
    );
    runner.pass().await.unwrap();
    assert_eq!(runner.session().access_token.as_deref(), Some("a1"));
    assert_eq!(
        stored(&f.pool)
            .await
            .get("refresh_token")
            .and_then(Value::as_str),
        Some("r1")
    );
});

db_test!(a_deleted_group_is_marked_deleted, |f| {
    let fake = Fake {
        groups: vec![json!({"grpid": 2, "date": 1710000000, "measures": [], "deleted": 1})],
        ..Default::default()
    };
    let mut runner = Runner::new(
        f.pool.clone(),
        "owner".into(),
        500,
        fake,
        creds(),
        live_session(),
    );
    runner.pass().await.unwrap();
    let deleted: bool =
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM measure_group WHERE grpid = 2")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(deleted);
});

db_test!(backfill_finishes_and_respects_the_budget, |f| {
    let fake = Fake {
        groups: vec![weigh_in(3)],
        ..Default::default()
    };
    // Budget of 1: the first step fetches, finds no more pages, marks done.
    let mut runner = Runner::new(
        f.pool.clone(),
        "owner".into(),
        1,
        fake,
        creds(),
        live_session(),
    );
    assert!(runner.backfill_step().await.unwrap(), "one page, so done");
    let present: bool =
        sqlx::query_scalar("SELECT exists(SELECT 1 FROM measure_group WHERE grpid = 3)")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(present);
    let done: bool = sqlx::query_scalar("SELECT backfill_done FROM sync_state WHERE loop = $1")
        .bind(runner::LOOP)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert!(done);
});

db_test!(backfill_stops_when_the_budget_is_spent, |f| {
    // Budget 0: no request may be spent, so the step returns false without finishing.
    let mut runner = Runner::new(
        f.pool.clone(),
        "owner".into(),
        0,
        Fake::default(),
        creds(),
        live_session(),
    );
    assert!(
        !runner.backfill_step().await.unwrap(),
        "budget 0 blocks the step"
    );
    let done: bool = sqlx::query_scalar::<_, Option<bool>>(
        "SELECT backfill_done FROM sync_state WHERE loop = $1",
    )
    .bind(runner::LOOP)
    .fetch_optional(&f.pool)
    .await
    .unwrap()
    .flatten()
    .unwrap_or(false);
    assert!(!done);
});

db_test!(a_seed_file_is_stored_without_its_client_secret, |f| {
    let dir = std::env::temp_dir().join(format!("withings-seed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("session.json");
    std::fs::write(
        &path,
        r#"{"refresh_token": "r-seed", "userid": 7, "client_id": "client-alpha", "client_secret": "hush"}"#,
    )
    .unwrap();
    let s = runner::load_session(&f.pool, "owner", path.to_str())
        .await
        .unwrap()
        .expect("seeded");
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(s.refresh_token, "r-seed");
    let row = stored(&f.pool).await;
    assert!(!row.to_string().contains("hush"), "{row}");
    assert!(!row.to_string().contains("client"), "{row}");
});

db_test!(a_new_seed_replaces_only_a_dead_session, |f| {
    let dir = std::env::temp_dir().join(format!("withings-reseed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("session.json");
    std::fs::write(&path, r#"{"refresh_token": "r-new", "userid": 7}"#).unwrap();
    let mut conn = f.pool.acquire().await.unwrap();
    withings_core::store::session::save(&mut conn, "owner", &json!(live_session()))
        .await
        .unwrap();
    drop(conn);

    // A working session wins over a seed left mounted.
    let s = runner::load_session(&f.pool, "owner", path.to_str())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.refresh_token, "r0");

    // A dead one is replaced.
    withings_core::store::sync::record_auth_error(&f.pool, "owner", "refused")
        .await
        .unwrap();
    let s = runner::load_session(&f.pool, "owner", path.to_str())
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(s.refresh_token, "r-new");
    assert_eq!(
        stored(&f.pool)
            .await
            .get("refresh_token")
            .and_then(Value::as_str),
        Some("r-new")
    );
});

db_test!(
    a_refresh_clears_the_auth_error_so_a_stale_seed_is_ignored,
    |f| {
        // Before the sign-in every run records "no session seeded"; the seeded run then
        // refreshes. A pass failing after that refresh must not leave the error behind, or
        // re-mounting the (now spent) seed would replace the live tokens.
        withings_core::store::sync::record_auth_error(&f.pool, "owner", "no session seeded")
            .await
            .unwrap();
        let mut conn = f.pool.acquire().await.unwrap();
        withings_core::store::session::save(&mut conn, "owner", &json!(expired_session()))
            .await
            .unwrap();
        drop(conn);
        let fake = Fake {
            refuse_access: Some("a1"),
            ..Default::default()
        };
        let mut runner = Runner::new(
            f.pool.clone(),
            "owner".into(),
            500,
            fake,
            creds(),
            expired_session(),
        );
        // Refreshes (r1/a1), then a1 is refused, refreshes again (r2/a2) and succeeds.
        runner.pass().await.unwrap();
        assert!(
            withings_core::store::sync::auth_error(&f.pool, "owner")
                .await
                .unwrap()
                .is_none()
        );
        let dir = std::env::temp_dir().join(format!("withings-stale-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        std::fs::write(&path, r#"{"refresh_token": "r0", "userid": 7}"#).unwrap();
        let s = runner::load_session(&f.pool, "owner", path.to_str())
            .await
            .unwrap()
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            s.refresh_token, "r2",
            "the live session wins over the spent seed"
        );
    }
);
