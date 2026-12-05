//! The OAuth session and the application credentials.
//!
//! [`Session`] is what `ingest_session.session` holds: the rolling refresh token, the
//! current access token and when it expires, and the Withings userid the grant belongs
//! to. Each refresh replaces both tokens.
//!
//! [`Credentials`] (the developer application's client id and secret) are needed for
//! every refresh but are never stored with the session: the ingester reads them from its
//! environment. A seed file may carry them too (the sign-in script writes them there);
//! [`Session`] ignores them when it is parsed, so they never reach the database.
//!
//! Both `Debug`s are redacted so a stray log line cannot print a credential.

use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Session {
    /// The rolling refresh token. Replaced on every refresh; the old one dies once the new
    /// access token is used.
    pub refresh_token: String,
    #[serde(default)]
    pub access_token: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub access_expires_at: Option<i64>,
    /// The Withings userid that granted access: the owner's profile.
    #[serde(default, deserialize_with = "lenient_userid")]
    pub userid: Option<i64>,
}

/// `userid` is a number in some answers and a numeric string in others.
fn lenient_userid<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(crate::api::lenient_i64(v.as_ref()))
}

impl Session {
    /// Whether the access token is present and good for at least `margin` more seconds.
    pub fn access_valid(&self, now: i64, margin: i64) -> bool {
        self.access_token.is_some() && self.access_expires_at.is_some_and(|at| at - margin > now)
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("refresh_token", &"**********")
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "**********"),
            )
            .field("access_expires_at", &self.access_expires_at)
            .field("userid", &self.userid)
            .finish()
    }
}

/// A string that never prints.
#[derive(Clone)]
pub struct Hidden(String);

impl Hidden {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Hidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("**********")
    }
}

/// The developer application's client id and secret.
#[derive(Clone, Debug)]
pub struct Credentials {
    pub client_id: String,
    pub client_secret: Hidden,
}
