//! The read-only Withings public-API client. Fetches and parses; no database.

pub mod api;
pub mod error;
pub mod session;

pub use api::{ALLOWED, Client, MeasPage, lenient_i64};
pub use error::ClientError;
pub use session::{Credentials, Hidden, Session};
