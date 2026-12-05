# withings-sync on Azure

Runs next to garmin-sync, in its resource group `garmin`, on the resources garmin-sync
already pays for. Deployed by one script (PowerShell 7, Azure CLI, git):

```powershell
az login
.\deploy\azure\setup.ps1
```

The script is idempotent: the first run creates everything, a later run updates it. The
images are built from this checkout in garmin's registry (`az acr build`); nothing is
pulled from `ghcr.io`. It never deploys garmin-sync's template and never touches
`garmin-ingest`, `garmin-mcp` or `garmin-provision`.

## What is shared, what is added

| Resource | Name | |
| --- | --- | --- |
| Container Apps environment | `garmin-env` | shared, referenced only |
| PostgreSQL flexible server | `garmin-pg-morh6i34` (North Europe) | shared; **new database `withings`** with roles `withings_ingest`, `withings_mcp` |
| Container registry | `garminacrcvd7h5ld` | shared; new repositories `withings-sync`, `withings-azure` |
| Key Vault | `garmin-kv-cvd7h5ld` | shared; new secrets, all named `withings-*` |
| Log Analytics | `garmin-logs` | shared (through the environment) |
| Container Apps job | `withings-ingest` | **new**; scheduled, one round every 30 minutes |
| Container app | `withings-mcp` | **new**; public HTTPS, bearer token required, scales to zero |
| Container Apps job | `withings-provision` | **new**; manual; creates the database and its roles |
| Managed identities | `withings-id-ingest`, `-mcp`, `-provision` | **new**; one per workload, each reads only its own secrets |

Deployments are named `withings-data` and `withings-apps`, so garmin's deployment history
is untouched.

## Database

`provision.sql` is the Azure counterpart of `deploy/provision-withings-db.sql`: database
`withings` owned by `withings_ingest` (read-write), `withings_mcp` read-only, and CONNECT
on it revoked from PUBLIC so garmin's roles cannot enter it. The provision job runs it as
the server admin (garmin's `pg-admin-password`) on every deploy. The schema is not applied
there: `withings-ingest` applies `db-migrations/pg` itself on each run.

The apps connect with `sslmode=verify-full`, through the server's existing public endpoint
and "Allow Azure services" rule.

## Secrets

All in garmin's Key Vault, read by the workloads through their managed identity, one role
assignment per secret. None is in this repository, a template parameter or the script's
output.

| Secret | Written by | Read by |
| --- | --- | --- |
| `withings-db-ingest-password`, `withings-db-mcp-password` | `setup.ps1`, once, random | `withings-provision` |
| `pg-admin-password` | garmin-sync's setup | `withings-provision` (and garmin's) |
| `withings-dsn` / `withings-mcp-dsn` | the deployment, from the passwords | `withings-ingest` / `withings-mcp` |
| `withings-mcp-token` | `setup.ps1`, once, random | `withings-mcp` (the `auth` container) |
| `withings-client-id`, `withings-client-secret` | `setup.ps1 -SeedFile`, from your sign-in | `withings-ingest`, **permanently** |
| `withings-session-seed` | `setup.ps1 -SeedFile` | `withings-ingest`, for one run; then deleted and purged |

**Why the client id and secret stay in Key Vault.** The Withings public API needs them on
every token refresh, and the access token lasts about 3 hours. They are your developer
application's credentials, not your Withings password. The **live tokens are not in Key
Vault**: every refresh returns a new refresh token, so the only current copy is the
`ingest_session` row in the `withings` database, which the MCP role cannot read
(migration 0001).

## Reaching the MCP server

`withings-mcp` has no authentication and a raw `sql` tool, so it is never exposed directly.
The container app runs two containers: `mcp` listens on loopback only, and `auth` (Caddy,
`Caddyfile`) is where the ingress points. `auth` forwards a request only when it carries
the token; anything else gets a 401.

```
URL     https://withings-mcp.happywater-a14555f1.swedencentral.azurecontainerapps.io/mcp
Header  Authorization: Bearer <token>
Token   az keyvault secret show --vault-name garmin-kv-cvd7h5ld --name withings-mcp-token --query value -o tsv
```

For an MCP client configured with JSON:

```json
{ "type": "http", "url": "https://withings-mcp.happywater-a14555f1.swedencentral.azurecontainerapps.io/mcp",
  "headers": { "Authorization": "Bearer <token>" } }
```

`-McpAllowedIps <address>` additionally restricts the ingress to those addresses (pass it
on every run). To replace the token: delete and purge `withings-mcp-token`, run
`setup.ps1`, then `az containerapp revision restart` the active `withings-mcp` revision.
The first request after an idle period waits a few seconds for the replica to start.

## One-time sign-in (the owner)

The ingester reads the **official Withings public API** (`https://wbsapi.withings.net`,
`Measure - Getmeas`) with an OAuth 2.0 grant you give it once. You need your Withings
account login; nobody else handles your password, client secret or tokens.

### 1. Register a Withings developer application

1. Open <https://developer.withings.com/dashboard/> and sign in with your Withings
   account (the same one the scale syncs to). Accept the developer terms if asked.
2. Create an application and choose the **Public API integration** (the free one for
   reading your own data; not the medical/cellular programs).
3. Fill in:
   - **Application name**: e.g. `withings-sync` (anything; it shows on the consent page).
   - **Description**: e.g. `Personal archive of my own scale data`.
   - **Contact email**: your email.
   - **Callback URL** (also called registered/redirect URL): exactly
     `http://localhost:8765/callback`
     If the form refuses a localhost address, enter this one instead (or both, separated
     by a comma; Withings allows several):
     `https://withings-mcp.happywater-a14555f1.swedencentral.azurecontainerapps.io/callback`
   - **Environment**, if asked: the development/default one is enough for your own
     account.
   - Logo and company fields: optional; leave empty or put anything.
4. Save. The dashboard shows the application's **Client ID** and **Client Secret**
   (sometimes "Consumer Secret"). Keep the page open for the next step; do not paste them
   anywhere else.

### 2. Sign in and grant access (on your Windows PC)

From this repository's root, with Python 3.10+ from python.org (it includes tkinter):

```powershell
py deploy\azure\sign_in.py
```

1. Two small dialogs ask for the Client ID and the Client Secret: paste them (Ctrl+V works
   in the dialogs; the secret is masked).
2. Your browser opens the Withings consent page for scope `user.metrics` (weight and body
   composition). Sign in there if asked, choose your profile and **Allow**.
3. The browser comes back to `http://localhost:8765/callback`, the script exchanges the code
   at once and the page says "Done". `session.json` is now in the current directory.

If you registered the `https://withings-mcp…/callback` address instead, run
`py deploy\azure\sign_in.py --redirect-uri https://withings-mcp.happywater-a14555f1.swedencentral.azurecontainerapps.io/callback`.
After Allow, the browser lands on a page that asks for exactly this: copy the **whole
address** from the address bar into the dialog that asks for it, within 30 seconds (the
code expires fast; just run the script again if it does).

### 3. Hand it over

```powershell
.\deploy\azure\setup.ps1 -SeedFile .\session.json
```

This writes `withings-client-id` and `withings-client-secret` (kept), writes the tokens as
`withings-session-seed`, runs `withings-ingest` once with that secret mounted as
`/seed/session.json` (it copies the tokens into `ingest_session`; the database wins from
then on), then deploys again without the mount and deletes and purges the seed secret.
Success is the line `the seeded run ended 'Succeeded'` (and exit code 0); the first run
also backfills your whole history. From then on the job runs every 30 minutes. **Only
then** delete the file:

```powershell
Remove-Item .\session.json
```

If the run did not succeed, setup prints the log command and exits with code 2. If the log
says Withings refused the refresh token, sign in again (step 2); otherwise run the same
`-SeedFile` command again with the same file.

To check later:

```powershell
az containerapp job execution list -n withings-ingest -g garmin -o table
az containerapp job logs show -n withings-ingest -g garmin --container ingest --execution <name>
```

or ask the bot for the MCP `status` tool, which shows the last successful sync, the last
token refresh and any refused refresh.

Executions before step 3 end `Failed` with `no session: seed one` in the log: expected.

### If the grant dies

A refresh token lapses after a year unused, or when you revoke the application's access in
your Withings account. The MCP `status` tool then says `SYNC STOPPED ... refused the
refresh token`. Run steps 2 and 3 again. While a refused refresh is recorded, a seed with a
new refresh token replaces the stored session; while the session works, the database wins
and a seed is ignored.

## What is archived

The public API answers for the Withings user who granted access, so that profile is the
owner and the only one archived; weigh-ins the scale could not assign to anyone are not
reachable through it. Every measure type the scale records (weight, fat mass and ratio,
muscle, bone, hydration, visceral fat, pulse wave velocity, ...) is stored by type code, raw
answers verbatim in `raw_response`.

## Cost

About **0.5 to 2 USD a month** added, at list prices (garmin's always-on ingester most likely
uses up the subscription's monthly Container Apps free grant, so none of it is assumed):

| | USD / month |
| --- | --- |
| `withings` database on the existing server | 0 (same server, same storage) |
| Registry, Key Vault, Log Analytics, environment | 0 (shared; cents of Key Vault operations and log volume) |
| `withings-ingest`: 0.25 vCPU + 0.5 GiB, about 35-60 s per run, 1440 runs | about 0.40 to 0.70 |
| `withings-mcp`: 0.5 vCPU + 1 GiB (two containers) while awake, about 6 min per bot session | about 0.005 per session; 0.50 at 100 sessions |

The image builds (`az acr build`) cost a few cents of registry task time each.

## Teardown (withings only)

```powershell
az containerapp delete -n withings-mcp -g garmin --yes
az containerapp job delete -n withings-ingest -g garmin --yes
az containerapp job delete -n withings-provision -g garmin --yes
az identity delete -n withings-id-ingest -g garmin
az identity delete -n withings-id-mcp -g garmin
az identity delete -n withings-id-provision -g garmin
# Key Vault: delete + purge each withings-* secret. Database: DROP DATABASE withings;
# DROP ROLE withings_ingest, withings_mcp; (as the server admin).
```
