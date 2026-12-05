//! What the runner needs from Withings, as a trait so a test can stand in a fake. The
//! real client implements it by delegating; nothing here adds behaviour.

use withings_client::{Client, ClientError, Credentials, MeasPage, Session};

#[allow(async_fn_in_trait)]
pub trait Source {
    /// Trade the refresh token for new tokens. `now` is unix seconds.
    async fn refresh(
        &self,
        creds: &Credentials,
        s: &Session,
        now: i64,
    ) -> Result<Session, ClientError>;
    /// One page of measurement groups updated after `lastupdate`.
    async fn measures(
        &self,
        s: &Session,
        lastupdate: i64,
        offset: i64,
    ) -> Result<MeasPage, ClientError>;
}

impl Source for Client {
    async fn refresh(
        &self,
        creds: &Credentials,
        s: &Session,
        now: i64,
    ) -> Result<Session, ClientError> {
        Client::refresh(self, creds, s, now).await
    }
    async fn measures(
        &self,
        s: &Session,
        lastupdate: i64,
        offset: i64,
    ) -> Result<MeasPage, ClientError> {
        Client::measures(self, s, lastupdate, offset).await
    }
}
