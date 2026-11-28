-- When the ingester last minted a session. It lives on `account`, which the MCP role can
-- read, so the status tool can show the session's age without touching `ingest_session`.
ALTER TABLE account ADD COLUMN IF NOT EXISTS session_renewed_at timestamptz;

INSERT INTO account (id, session_renewed_at, updated_at)
SELECT account_id, updated_at, now() FROM ingest_session
ON CONFLICT (id) DO UPDATE SET session_renewed_at = EXCLUDED.session_renewed_at;
