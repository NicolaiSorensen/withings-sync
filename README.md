# withings-sync

A permanent archive of Withings body-measurement data (weight and body composition), and
a read-only MCP server over it. Two binaries, one scratch image:

- `withings-ingest` reads the official Withings public API (OAuth 2.0, `Measure -
  Getmeas`) and writes the archive in PostgreSQL. It backfills the whole history and
  keeps it current, as a daemon or, with `--once`, one round per scheduled run.
- `withings-mcp` serves the archive to MCP clients. It holds no credential and never
  reaches Withings.

Measurements are stored by type code, so a new scale model needs no code change. The
ingester keeps the OAuth session (rolling refresh token, access token, userid) in the
`ingest_session` table, which the MCP role cannot read.

## Design notes

- **No `#` comments in `deploy/compose.yaml`.** Rationale lives here, not in the compose
  file, by house convention.
- **Raw-first storage.** Every response is kept verbatim in `raw_response`; typed tables
  (`measure`, `measure_group`) are projections for the MCP to query. Nothing is lost when
  Withings adds a field. (The score and trajectory tables stay in the schema; the public
  API's `user.metrics` scope does not fill them.)
- **Seed-once auth.** The owner registers a Withings developer application and grants it
  `user.metrics` once in a browser; the resulting refresh token is seeded into
  `ingest_session` and the ingester refreshes it itself (every refresh returns a new one).
  It never signs in and never holds the password.

## Seeding the session

1. Register a Withings developer application and run `deploy/azure/sign_in.py` on your
   own PC: it asks for the client id and secret, opens the Withings consent page, catches
   the redirect and writes `session.json`:
   `{ "refresh_token": "...", "access_token": "...", "access_expires_at": 0,
   "userid": 0, "client_id": "...", "client_secret": "..." }`.
   `deploy/azure/README.md` has the exact steps.
2. Give the ingester `WITHINGS_CLIENT_ID` and `WITHINGS_CLIENT_SECRET` permanently (every
   refresh needs them) and point it at the file for one start with
   `WITHINGS_SESSION_FROM=/path/to/session.json`. The tokens and userid are written to
   `ingest_session` (the client secret is not) and the database wins from then on; remove
   the env var and file afterwards.

The access token lasts about 3 hours and the ingester refreshes it before it runs out. The
MCP `status` tool shows when the tokens were last refreshed and any refused refresh.

To replace a dead grant, delete the `ingest_session` row and seed again.

On Azure, `deploy/azure/` does all of this next to garmin-sync; see its README.
