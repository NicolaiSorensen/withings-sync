//! Client tests against a local server: a refresh rotates both tokens and keeps the
//! userid, a refused refresh is a rejection not an HTTP error, a refused access token is
//! `Unauthorized`, paging reports `more`, the access token travels as a bearer header and
//! never in the form, and no credential reaches `Debug`.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{Router, extract::State, http::HeaderMap, response::Json, routing::post};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use withings_client::{ALLOWED, Client, ClientError, Credentials, Hidden, Session};

fn session() -> Session {
    Session {
        refresh_token: "SECRET-REFRESH".into(),
        access_token: Some("SECRET-ACCESS".into()),
        access_expires_at: Some(1_710_010_800),
        userid: Some(7),
    }
}

fn creds() -> Credentials {
    Credentials {
        client_id: "client-alpha".into(),
        client_secret: Hidden::new("SECRET-CLIENT"),
    }
}

/// What the fake server saw: (path, form, authorization header).
type Seen = Arc<Mutex<Vec<(String, String, Option<String>)>>>;

/// A server that answers the token and measure endpoints. `refresh_status` and
/// `measure_status` set the Withings status of each answer.
async fn serve(refresh_status: i64, measure_status: i64) -> (String, Seen) {
    #[derive(Clone)]
    struct App {
        seen: Seen,
        refresh_status: i64,
        measure_status: i64,
    }
    async fn oauth(State(app): State<App>, headers: HeaderMap, form: String) -> Json<Value> {
        record(&app.seen, "/v2/oauth2", &headers, form);
        if app.refresh_status != 0 {
            return Json(json!({"status": app.refresh_status, "error": "invalid refresh token"}));
        }
        Json(json!({"status": 0, "body": {
            "userid": "7", "access_token": "NEW-ACCESS", "refresh_token": "NEW-REFRESH",
            "expires_in": 10800, "scope": "user.metrics", "token_type": "Bearer"
        }}))
    }
    async fn measure(State(app): State<App>, headers: HeaderMap, form: String) -> Json<Value> {
        record(&app.seen, "/measure", &headers, form);
        if app.measure_status != 0 {
            return Json(json!({"status": app.measure_status, "error": "invalid token"}));
        }
        Json(json!({"status": 0, "body": {
            "updatetime": "1710000000",
            "timezone": "Europe/Copenhagen",
            "more": 1,
            "offset": 200,
            "measuregrps": [{"grpid": 1, "date": 1710000000, "category": 1,
                "measures": [{"value": 7234, "type": 1, "unit": -2}]}]
        }}))
    }
    fn record(seen: &Seen, path: &str, headers: &HeaderMap, form: String) {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        seen.lock().unwrap().push((path.to_owned(), form, auth));
    }
    let seen: Seen = Arc::default();
    let app = Router::new()
        .route("/v2/oauth2", post(oauth))
        .route("/measure", post(measure))
        .with_state(App {
            seen: seen.clone(),
            refresh_status,
            measure_status,
        });
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/"), seen)
}

#[test]
fn the_allow_list_is_the_token_refresh_and_one_read() {
    assert_eq!(
        ALLOWED,
        &[("v2/oauth2", "requesttoken"), ("measure", "getmeas")]
    );
}

#[tokio::test]
async fn a_refresh_rotates_both_tokens_and_keeps_the_userid() {
    let (base, seen) = serve(0, 0).await;
    let fresh = Client::with_base(base)
        .refresh(&creds(), &session(), 1_710_000_000)
        .await
        .unwrap();
    assert_eq!(fresh.refresh_token, "NEW-REFRESH");
    assert_eq!(fresh.access_token.as_deref(), Some("NEW-ACCESS"));
    assert_eq!(fresh.access_expires_at, Some(1_710_010_800));
    // Sent as a string; parsed as the number it is.
    assert_eq!(fresh.userid, Some(7));
    let seen = seen.lock().unwrap();
    let (path, form, auth) = &seen[0];
    assert_eq!(path, "/v2/oauth2");
    assert!(form.contains("action=requesttoken"), "{form}");
    assert!(form.contains("grant_type=refresh_token"), "{form}");
    assert!(form.contains("refresh_token=SECRET-REFRESH"), "{form}");
    assert!(form.contains("client_id=client-alpha"), "{form}");
    assert!(auth.is_none(), "the refresh carries no bearer token");
}

#[tokio::test]
async fn a_refused_refresh_is_a_rejection_not_http() {
    let (base, _) = serve(503, 0).await;
    let err = Client::with_base(base)
        .refresh(&creds(), &session(), 0)
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Rejected(503)), "{err:?}");
}

#[tokio::test]
async fn a_refused_access_token_is_unauthorized() {
    let (base, _) = serve(0, 401).await;
    let err = Client::with_base(base)
        .measures(&session(), 0, 0)
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Unauthorized(401)), "{err:?}");
}

#[tokio::test]
async fn throttling_is_its_own_error() {
    let (base, _) = serve(0, 601).await;
    let err = Client::with_base(base)
        .measures(&session(), 0, 0)
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Throttled), "{err:?}");
}

#[tokio::test]
async fn paging_reports_more_and_offset_and_sends_the_bearer_token() {
    let (base, seen) = serve(0, 0).await;
    let page = Client::with_base(base)
        .measures(&session(), 1_700_000_000, 0)
        .await
        .unwrap();
    assert_eq!(page.groups.len(), 1);
    assert!(page.more);
    assert_eq!(page.next_offset, Some(200));
    assert_eq!(page.updatetime, 1710000000, "a string updatetime parses");
    let seen = seen.lock().unwrap();
    let (_, form, auth) = &seen[0];
    assert_eq!(auth.as_deref(), Some("Bearer SECRET-ACCESS"));
    assert!(form.contains("action=getmeas"), "{form}");
    assert!(form.contains("lastupdate=1700000000"), "{form}");
    assert!(!form.contains("SECRET"), "no token in the form: {form}");
}

#[tokio::test]
async fn no_access_token_is_unauthorized_without_a_request() {
    let s = Session {
        access_token: None,
        ..session()
    };
    let err = Client::with_base("http://127.0.0.1:1/")
        .measures(&s, 0, 0)
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Unauthorized(0)), "{err:?}");
}

#[test]
fn secrets_and_tokens_never_appear_in_debug() {
    let shown = format!("{:?} {:?}", session(), creds());
    for secret in ["SECRET-REFRESH", "SECRET-ACCESS", "SECRET-CLIENT"] {
        assert!(!shown.contains(secret), "{shown}");
    }
    assert!(shown.contains("**********"));
}

#[test]
fn a_seed_with_client_credentials_parses_and_drops_them() {
    let seed = json!({
        "refresh_token": "SECRET-REFRESH", "userid": "7",
        "client_id": "client-alpha", "client_secret": "SECRET-CLIENT"
    });
    let s: Session = serde_json::from_value(seed).unwrap();
    assert_eq!(s.userid, Some(7));
    assert!(s.access_token.is_none());
    let stored = serde_json::to_string(&s).unwrap();
    assert!(!stored.contains("client"), "{stored}");
}
