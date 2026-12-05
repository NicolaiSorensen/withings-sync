# Working in this repo

## Gates — all clean before every commit

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`cargo test` starts a `postgres:18-alpine` testcontainer, named `withings-sync-test-pg`
and marked for reuse. `docker rm -f withings-sync-test-pg` reclaims it. Tests that need
it skip with a printed reason when Docker is unreachable, so run the suite where Docker
works (on the Windows workstation that is WSL). **Never point tests at
`homelab-postgres`**: nothing in the test support reads a DSN from the environment.

## Commits

- Two lines maximum. No co-author trailers. No emojis.
- Subject line says what changed; the second line says why, if it is not obvious.

## Releases and deployment

A release is a version bump: change `version` under `[workspace.package]` in
`Cargo.toml` and merge to main. `.github/workflows/tag.yml` tags it and starts
`image.yml`, which builds `deploy/Dockerfile` and pushes `ghcr.io/rgryta/withings-sync`
as `X.Y.Z` and `latest`. The live stack follows the version tags through wud. `ci.yml`
(fmt, clippy, test, release build) runs on every pull request.

## Secrets

- `.env` files committed to this repo carry variable **names with empty values**.
- The DSN is a `Secret` (`crates/core/src/config.rs`) whose `Debug` is redacted.
- The ingester uses the **official Withings public API** (OAuth 2.0,
  `wbsapi.withings.net`, scope `user.metrics`). Never the Withings app's private API,
  the app itself, its APK, or captured traffic.
- The session lives in `ingest_session`, which migration 0001 revokes from the MCP role.
  It holds the rolling OAuth refresh token, the current access token (about 3 hours)
  and the granting userid. Each refresh returns a new refresh token, so the row is the
  only live copy; it is saved before the new access token is used.
- The developer application's client id and secret come from the environment
  (`WITHINGS_CLIENT_ID`, `WITHINGS_CLIENT_SECRET`; Key Vault on Azure) and are never
  written to the database.
- Never commit a captured payload. Fixtures are synthetic: call-sign words for names
  and text, `example.com` for URLs, made-up ids and plausible fake values.

## Invariants worth not breaking

- **The MCP binary never links `withings-client` or `withings-ingest`**: the process
  that serves the archive cannot reach Withings, because the code to do so is not in it.
  The root package carrying `src/bin/withings-mcp.rs` depends on `withings-core` and
  `withings-mcp-server` only, and `tests/archive/isolation.rs` keeps the manifests honest.
- **All SQL lives in `crates/core/src/store/`.** Nothing else writes a query.
- **Read-only toward Withings.** The client names `measure?action=getmeas` and the token
  refresh only; no writes, no notification subscriptions, ever.
- **The client never does the interactive sign-in.** The owner grants access once in a
  browser (`deploy/azure/sign_in.py`); the ingester only refreshes. A refused refresh
  token is recorded and retried after `WITHINGS_AUTH_RETRY`; a new grant comes from the
  owner.
- Migrations are forward-only and never edited once applied.
- **The granting user is archived.** The public API answers for the user who granted the
  token, so that profile is the owner; tools default to it. Other profiles on the
  account, and unassigned weigh-ins, are not reachable through it.
