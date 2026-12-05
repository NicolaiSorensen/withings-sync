//! The Withings public API client (<https://developer.withings.com>). Every request goes
//! through one function that refuses anything not in [`ALLOWED`]: the read-only guarantee
//! is a code fact, not a promise.
//!
//! Auth is OAuth 2.0. The owner grants the application `user.metrics` once, in a browser;
//! from then on the ingester trades its refresh token for a fresh access token (about
//! three hours) and a new refresh token, and calls `measure?action=getmeas` with
//! `Authorization: Bearer <access token>`.

use serde_json::Value;

use crate::error::ClientError;
use crate::session::{Credentials, Session};

/// The public API's base (EU and global cloud).
pub const DEFAULT_BASE: &str = "https://wbsapi.withings.net/";

/// Every request this client may issue: path and `action`. One read call, plus the token
/// refresh, which mints new tokens and changes nothing on the account. Nothing here writes.
pub const ALLOWED: &[(&str, &str)] = &[
    ("v2/oauth2", "requesttoken"), // grant_type=refresh_token
    ("measure", "getmeas"),
];

/// Withings statuses that mean "this token is not accepted" on a data call.
const TOKEN_STATUSES: &[i64] = &[401, 342, 343];
/// Withings' status for "too many requests".
const THROTTLED_STATUS: i64 = 601;

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
}

/// An integer Withings sends either as a number or as a numeric string (`userid`,
/// `updatetime` and `more` all appear both ways across the docs).
pub fn lenient_i64(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

/// A page of measurement groups.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasPage {
    pub groups: Vec<Value>,
    pub updatetime: i64,
    pub more: bool,
    pub next_offset: Option<i64>,
    pub raw: Value,
}

impl Client {
    pub fn new() -> Self {
        Self::with_base(DEFAULT_BASE)
    }

    /// A client against a given base, for tests.
    pub fn with_base(base: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("withings-sync/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .expect("a default reqwest client builds");
        let mut base = base.into();
        if !base.ends_with('/') {
            base.push('/');
        }
        Self { http, base }
    }

    /// POST a form to `path` with `action`, carrying the access token when given, and
    /// return the Withings status with the `body` object.
    async fn call(
        &self,
        bearer: Option<&str>,
        path: &str,
        action: &str,
        form: &[(&str, &str)],
    ) -> Result<(i64, Value), ClientError> {
        if !ALLOWED.iter().any(|(p, a)| *p == path && *a == action) {
            return Err(ClientError::NotAllowed(format!("{path}?action={action}")));
        }
        let mut fields: Vec<(&str, &str)> = vec![("action", action)];
        fields.extend_from_slice(form);
        let mut req = self
            .http
            .post(format!("{}{}", self.base, path))
            .form(&fields);
        if let Some(token) = bearer {
            req = req.bearer_auth(token);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        let status = resp.status();
        if status.as_u16() == 429 {
            return Err(ClientError::Throttled);
        }
        if status.as_u16() == 401 && bearer.is_some() {
            return Err(ClientError::Unauthorized(401));
        }
        if !status.is_success() {
            return Err(ClientError::Http(status.as_u16()));
        }
        let json: Value = resp
            .json()
            .await
            .map_err(|e| ClientError::Shape(e.to_string()))?;
        let code = lenient_i64(json.get("status"))
            .ok_or_else(|| ClientError::Shape("no status field".to_owned()))?;
        if code == THROTTLED_STATUS {
            return Err(ClientError::Throttled);
        }
        Ok((code, json.get("body").cloned().unwrap_or(Value::Null)))
    }

    /// Trade the refresh token for a new access token and a new refresh token. The old
    /// refresh token stops working once the new access token is used, so the caller must
    /// persist the returned session before its next request.
    ///
    /// A non-zero Withings status is [`ClientError::Rejected`]: the grant is gone and only
    /// a new sign-in by the owner fixes it. A transport or HTTP failure is not.
    pub async fn refresh(
        &self,
        creds: &Credentials,
        s: &Session,
        now: i64,
    ) -> Result<Session, ClientError> {
        let (code, body) = self
            .call(
                None,
                "v2/oauth2",
                "requesttoken",
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", creds.client_id.as_str()),
                    ("client_secret", creds.client_secret.expose()),
                    ("refresh_token", s.refresh_token.as_str()),
                ],
            )
            .await?;
        if code != 0 {
            return Err(ClientError::Rejected(code));
        }
        let field = |k: &str| {
            body.get(k)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| ClientError::Shape(format!("requesttoken returned no {k}")))
        };
        let expires_in = lenient_i64(body.get("expires_in")).unwrap_or(10_800);
        Ok(Session {
            refresh_token: field("refresh_token")?,
            access_token: Some(field("access_token")?),
            access_expires_at: Some(now + expires_in),
            userid: lenient_i64(body.get("userid")).or(s.userid),
        })
    }

    /// One page of measurement groups (every type, real measures only) updated or created
    /// after `lastupdate`.
    pub async fn measures(
        &self,
        s: &Session,
        lastupdate: i64,
        offset: i64,
    ) -> Result<MeasPage, ClientError> {
        let token = s
            .access_token
            .as_deref()
            .ok_or(ClientError::Unauthorized(0))?;
        let lastupdate = lastupdate.to_string();
        let offset_s = offset.to_string();
        let mut form: Vec<(&str, &str)> = vec![("category", "1"), ("lastupdate", &lastupdate)];
        if offset > 0 {
            form.push(("offset", &offset_s));
        }
        let (code, body) = self.call(Some(token), "measure", "getmeas", &form).await?;
        if TOKEN_STATUSES.contains(&code) {
            return Err(ClientError::Unauthorized(code));
        }
        if code != 0 {
            return Err(ClientError::Status(code));
        }
        let groups = body
            .get("measuregrps")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(MeasPage {
            groups,
            updatetime: lenient_i64(body.get("updatetime")).unwrap_or(0),
            more: lenient_i64(body.get("more")).is_some_and(|m| m != 0),
            next_offset: lenient_i64(body.get("offset")),
            raw: body,
        })
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}
