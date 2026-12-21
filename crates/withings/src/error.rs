//! Client errors. A rejected grant is distinct from a transport failure so the runner can
//! tell "the owner must sign in again" from "try again later".

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The refresh token was refused (non-zero status from `requesttoken`). Only a new
    /// sign-in by the owner fixes this.
    #[error("Withings refused the refresh token (status {0})")]
    Rejected(i64),
    /// The access token was refused on a data call; a refresh may fix it.
    #[error("Withings refused the access token (status {0})")]
    Unauthorized(i64),
    /// Rate-limited; back off and retry.
    #[error("rate limited by Withings")]
    Throttled,
    /// Any other non-zero Withings status on a data call.
    #[error("Withings answered status {0}")]
    Status(i64),
    /// A non-success HTTP status.
    #[error("Withings returned HTTP {0}")]
    Http(u16),
    /// A response that did not match the shape the parser expects.
    #[error("unexpected response shape: {0}")]
    Shape(String),
    /// A request the allow-list does not name — a bug, never reached in production.
    #[error("refused a request outside the read allow-list: {0}")]
    NotAllowed(String),
    /// Network or TLS failure.
    #[error("transport error: {0}")]
    Transport(String),
}
