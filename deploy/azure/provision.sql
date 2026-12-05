-- Provision the `withings` database and its two roles on the garmin resource group's
-- Azure Database for PostgreSQL server, next to the `garmin` database.
--
-- The Azure counterpart of deploy/provision-withings-db.sql, and the same end state: the
-- database is owned by withings_ingest, withings_mcp reads every table the ingester
-- creates and writes nothing. It differs where Azure does:
--   * the server admin is not a superuser, so it is made a member of withings_ingest
--     before it can hand the database over or set that role's default privileges;
--   * it is idempotent, because the provision job runs on every deploy, and a re-run also
--     re-applies the passwords from Key Vault (that is how they are rotated);
--   * there are no archive_data/nvme_indexes tablespaces to grant on. Migration
--     0002_place_on_tablespaces.sql finds none and leaves everything on the default.
-- Neither role can connect to the `garmin` database: CONNECT on it is not PUBLIC's
-- (checked at the end).
--
-- Run by the provision job (data.bicep) as the server admin, connected to `postgres`, with
-- the two role passwords in the environment. Needs PostgreSQL 16+ (GRANT ... WITH SET).

\getenv ingest_pw INGEST_PW
\getenv mcp_pw MCP_PW

SELECT format('CREATE ROLE %I LOGIN', r)
  FROM unnest(ARRAY['withings_ingest', 'withings_mcp']) AS r
 WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = r) \gexec

ALTER ROLE withings_ingest LOGIN PASSWORD :'ingest_pw';
ALTER ROLE withings_mcp    LOGIN PASSWORD :'mcp_pw';

GRANT withings_ingest TO CURRENT_USER WITH INHERIT TRUE, SET TRUE;

SELECT 'CREATE DATABASE withings OWNER withings_ingest'
 WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = 'withings') \gexec

-- Only the owner and the MCP role may connect to this database.
REVOKE CONNECT, TEMPORARY ON DATABASE withings FROM PUBLIC;
GRANT CONNECT ON DATABASE withings TO withings_mcp;

\connect withings

-- `public` belongs to pg_database_owner on stock PostgreSQL and to azure_pg_admin on Azure.
-- The admin is a member of both, so these hold whichever it is.
GRANT ALL ON SCHEMA public TO withings_ingest;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
GRANT USAGE ON SCHEMA public TO withings_mcp;

-- Every table the ingester creates is granted SELECT as it is created; `ingest_session` is
-- then revoked by 0001_init.sql, so the session stays unreadable to the MCP process.
ALTER DEFAULT PRIVILEGES FOR ROLE withings_ingest IN SCHEMA public
  GRANT SELECT ON TABLES TO withings_mcp;

-- A GRANT the grantor may not make is a warning, not an error, so check what actually holds.
DO $$
DECLARE
  ingest_creates boolean := has_schema_privilege('withings_ingest', 'public', 'CREATE');
  mcp_uses       boolean := has_schema_privilege('withings_mcp', 'public', 'USAGE');
  mcp_creates    boolean := has_schema_privilege('withings_mcp', 'public', 'CREATE')
                            OR has_database_privilege('withings_mcp', 'withings', 'CREATE');
  into_garmin    boolean := EXISTS (SELECT FROM pg_database WHERE datname = 'garmin')
                            AND (has_database_privilege('withings_ingest', 'garmin', 'CONNECT')
                                 OR has_database_privilege('withings_mcp', 'garmin', 'CONNECT'));
BEGIN
  IF NOT ingest_creates OR NOT mcp_uses OR mcp_creates THEN
    RAISE EXCEPTION 'grants on withings are wrong: ingest creates=%, mcp uses=%, mcp creates=% (public is owned by %)',
      ingest_creates, mcp_uses, mcp_creates,
      (SELECT nspowner::regrole FROM pg_namespace WHERE nspname = 'public');
  END IF;
  IF into_garmin THEN
    RAISE WARNING 'a withings role may connect to the garmin database (PUBLIC still has CONNECT there)';
  END IF;
END $$;
