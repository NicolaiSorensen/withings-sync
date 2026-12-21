#Requires -Version 7.2
<#
.SYNOPSIS
  Deploys or updates withings-sync on Azure, next to garmin-sync in its resource group.
  Idempotent; the only thing done by hand is `az login` (and the one-time sign-in, README.md).

.DESCRIPTION
      .\deploy\azure\setup.ps1                          # first setup, and every update after it
      .\deploy\azure\setup.ps1 -SeedFile .\session.json # hand over the sign-in (README.md)

  What a run does:
    1. Checks that garmin-sync's shared resources exist (environment, PostgreSQL server,
       registry, Key Vault). It never creates, changes or redeploys them.
    2. Generates the withings secrets that are missing straight into the shared Key Vault (the
       two role passwords, the MCP bearer token). Never prints or overwrites them.
    3. With -SeedFile: writes withings-client-id and withings-client-secret (kept: every token
       refresh needs them) and the one-time withings-session-seed from the file sign_in.py
       wrote. Nothing is printed.
    4. Builds the two images in the registry with `az acr build` when their tags are not there:
       withings-sync:<last commit to its sources> from this checkout, withings-azure:<hash of
       its sources>.
    5. Deploys stage "data" (identities, DSN secrets, secret access, the provision job), runs
       the provision job (database `withings` + its two roles) and waits for it.
    6. Deploys stage "apps" (the withings-ingest job, the withings-mcp app) and prints the MCP
       address.
    7. With -SeedFile or -Seed: runs withings-ingest once with the seed mounted, reports the
       outcome, then deploys again without the mount and deletes and purges the seed secret.

.PARAMETER SeedFile
  The session.json deploy/azure/sign_in.py wrote. Implies -Seed. Delete the file afterwards.
.PARAMETER Seed
  Seed from an existing Key Vault secret withings-session-seed instead of a file.
.PARAMETER McpAllowedIps
  Comma-separated IPv4 addresses / CIDR ranges that may reach withings-mcp. Empty (default)
  allows any address; the bearer token is required either way. Not remembered: pass it on
  every run.
#>
[CmdletBinding()]
param(
    [string]$ResourceGroup = 'garmin',
    [string]$Environment = 'garmin-env',
    [string]$Registry = 'garminacrcvd7h5ld',
    [string]$Vault = 'garmin-kv-cvd7h5ld',
    [string]$Postgres = 'garmin-pg-morh6i34',
    [string]$Account = 'owner',
    [string]$TimeZone = 'Europe/Copenhagen',
    [string]$McpAllowedIps = '',
    [string]$SeedFile,
    [switch]$Seed
)

$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$repo = (Resolve-Path (Join-Path $here '..\..')).Path
if ($SeedFile) { $Seed = [switch]::new($true) }

function Say([string]$Text) { Write-Host $Text -ForegroundColor Cyan }
function Fail([string]$Text) { Write-Host $Text -ForegroundColor Red; exit 1 }

# az with a JSON answer; stops the script when az fails.
function Az-Json {
    $out = az @args -o json
    if ($LASTEXITCODE -ne 0) { Fail "az $($args[0..2] -join ' ') failed (above)." }
    if ($out) { $out | ConvertFrom-Json }
}

function Deploy-Stage([string]$Stage, [hashtable]$Extra = @{}) {
    Say "Deploying stage '$Stage' ..."
    $p = @{ stage = $Stage; account = $Account; timeZone = $TimeZone; mcpAllowedIps = $McpAllowedIps
        environmentName = $Environment; registryName = $Registry; keyVaultName = $Vault
        postgresName = $Postgres; postgresAdminLogin = $script:pgAdmin } + $Extra
    $pairs = $p.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }
    (Az-Json deployment group create --resource-group $ResourceGroup --name "withings-$Stage" `
        --template-file (Join-Path $here 'main.bicep') --parameters @pairs).properties.outputs
}

function Test-Secret([string]$Name) {
    az keyvault secret show --vault-name $Vault --name $Name --query id -o tsv 2>$null | Out-Null
    $LASTEXITCODE -eq 0
}

# Writes a value through a temporary file, so it is never on a command line or printed.
function Set-Secret([string]$Name, [string]$Value) {
    $file = New-TemporaryFile
    try {
        [System.IO.File]::WriteAllText($file, $Value)
        az keyvault secret set --vault-name $Vault --name $Name --file $file --encoding utf-8 -o none
        if ($LASTEXITCODE -ne 0) { Fail "could not write the secret $Name." }
    }
    finally { Remove-Item $file -Force }
}

# 32 random bytes as hex: safe in a DSN and in an HTTP header without any escaping.
function New-Secret([string]$Name) {
    if (Test-Secret $Name) { return }
    $bytes = [byte[]]::new(32)
    [System.Security.Cryptography.RandomNumberGenerator]::Fill($bytes)
    Set-Secret $Name ([Convert]::ToHexString($bytes).ToLower())
    Say "  generated $Name"
}

function Test-Image([string]$Repository, [string]$Tag) {
    $tags = az acr repository show-tags --name $Registry --repository $Repository -o tsv 2>$null
    $LASTEXITCODE -eq 0 -and ($tags -split '\s+') -contains $Tag
}

function Wait-Execution([string]$Job, [string]$Run) {
    do {
        Start-Sleep -Seconds 10
        $status = az containerapp job execution show --name $Job --resource-group $ResourceGroup `
            --job-execution-name $Run --query properties.status -o tsv
    } while ($status -in 'Running', 'Processing', 'Unknown', '')
    $status
}

# ---------------------------------------------------------------------------------------- checks
$acct = Az-Json account show
Say "Subscription '$($acct.name)', resource group '$ResourceGroup' (shared with garmin-sync)."
foreach ($check in @(
        @('containerapp', 'env', 'show', '--name', $Environment),
        @('acr', 'show', '--name', $Registry),
        @('keyvault', 'show', '--name', $Vault),
        @('postgres', 'flexible-server', 'show', '--name', $Postgres))) {
    az @check --resource-group $ResourceGroup --query id -o tsv 2>$null | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "$($check[0..1] -join ' ') '$($check[-1])' is not in ${ResourceGroup}: deploy garmin-sync first." }
}
$script:pgAdmin = az postgres flexible-server show --resource-group $ResourceGroup --name $Postgres --query administratorLogin -o tsv
if (-not (Test-Secret 'pg-admin-password')) { Fail "the server admin password (pg-admin-password) is not in $Vault." }

$session = $null
if ($SeedFile) {
    # Checked before anything changes. Only the field names are ever reported.
    try { $session = Get-Content -Raw -LiteralPath $SeedFile | ConvertFrom-Json }
    catch { Fail "$SeedFile is not readable JSON." }
    foreach ($field in 'refresh_token', 'client_id', 'client_secret') {
        if (-not ($session.$field -is [string]) -or -not $session.$field) { Fail "$SeedFile has no $field (run sign_in.py again)." }
    }
}
elseif ($Seed -and -not (Test-Secret 'withings-session-seed')) {
    Fail "-Seed needs the secret withings-session-seed in $Vault, or use -SeedFile (README.md)."
}

# ---------------------------------------------------------------------------------------- secrets
Say 'Secrets ...'
'withings-db-ingest-password', 'withings-db-mcp-password', 'withings-mcp-token' | ForEach-Object { New-Secret $_ }
if ($session) {
    Set-Secret 'withings-client-id' $session.client_id
    Set-Secret 'withings-client-secret' $session.client_secret
    # The seed carries the tokens only; the client secret stays in its own secret.
    $seedTokens = [ordered]@{ refresh_token = $session.refresh_token }
    foreach ($field in 'access_token', 'access_expires_at', 'userid') {
        if ($null -ne $session.$field) { $seedTokens[$field] = $session.$field }
    }
    Set-Secret 'withings-session-seed' ($seedTokens | ConvertTo-Json -Compress)
    $session = $null; $seedTokens = $null
    Say '  wrote withings-client-id, withings-client-secret and withings-session-seed'
}
$clientCredentials = (Test-Secret 'withings-client-id') -and (Test-Secret 'withings-client-secret')

# ---------------------------------------------------------------------------------------- images
# Tagged by the last commit that touched what the image is built from, so a change to the
# documentation or to this directory does not cost a rebuild.
$imageSources = 'Cargo.toml', 'Cargo.lock', 'crates', 'src', 'db-migrations', 'deploy/Dockerfile'
if (git -C $repo status --porcelain -- @imageSources) { Fail 'commit or stash the changes to the image sources first: the image is tagged by git commit.' }
$imageTag = (git -C $repo log -1 --format=%h --abbrev=12 -- @imageSources).Trim()
$opsFiles = 'Dockerfile', 'Caddyfile', 'provision.sql' | ForEach-Object { (Get-FileHash (Join-Path $here $_) -Algorithm SHA256).Hash }
$opsTag = [Convert]::ToHexString([System.Security.Cryptography.SHA256]::HashData([Text.Encoding]::ASCII.GetBytes($opsFiles -join ''))).Substring(0, 12).ToLower()

if (-not (Test-Image 'withings-sync' $imageTag)) {
    Say "Building withings-sync:$imageTag in Azure (a release build of the workspace: 10-25 minutes) ..."
    az acr build --registry $Registry --image "withings-sync:$imageTag" --file (Join-Path $repo 'deploy\Dockerfile') `
        --build-arg "GIT_SHA=$imageTag" --no-logs $repo -o none
    if ($LASTEXITCODE -ne 0) { Fail "the build failed: az acr task list-runs --registry $Registry -o table" }
}
if (-not (Test-Image 'withings-azure' $opsTag)) {
    Say "Building withings-azure:$opsTag in Azure ..."
    az acr build --registry $Registry --image "withings-azure:$opsTag" --no-logs $here -o none
    if ($LASTEXITCODE -ne 0) { Fail "the build failed: az acr task list-runs --registry $Registry -o table" }
}
$common = @{ imageTag = $imageTag; opsImageTag = $opsTag; clientCredentials = $clientCredentials.ToString().ToLower() }

# ---------------------------------------------------------------------------------------- data
# A new DSN version restarts the apps, so the DSNs are written only when one is missing.
$writeDsns = -not ((Test-Secret 'withings-dsn') -and (Test-Secret 'withings-mcp-dsn'))
$data = Deploy-Stage 'data' ($common + @{ writeDsns = $writeDsns.ToString().ToLower(); seedSession = $Seed.IsPresent.ToString().ToLower() })

Say 'Running the provision job (database + roles) ...'
$job = $data.provisionJob.value
$run = (Az-Json containerapp job start --name $job --resource-group $ResourceGroup).name
$status = Wait-Execution $job $run
if ($status -ne 'Succeeded') { Fail "the provision job ended '$status': az containerapp job logs show -n $job -g $ResourceGroup --execution $run --container psql" }

# ---------------------------------------------------------------------------------------- apps
$apps = Deploy-Stage 'apps' ($common + @{ writeDsns = 'false'; seedSession = $Seed.IsPresent.ToString().ToLower() })
$ingestJob = $apps.ingestJob.value

if (-not $Seed) {
    # withings-mcp refuses to serve a database without the schema, which only the ingester
    # applies; one run applies it at once instead of at the next scheduled one. Before the
    # sign-in that run ends 'Failed' ("no session"), which is expected.
    Say 'Running withings-ingest once (applies the schema) ...'
    $run = (Az-Json containerapp job start --name $ingestJob --resource-group $ResourceGroup).name
    $status = Wait-Execution $ingestJob $run
    Say "  ended '$status'$(if (-not $clientCredentials) { ' (expected before the sign-in)' })"
}
else {
    Say 'Running withings-ingest once with the seed mounted ...'
    $run = (Az-Json containerapp job start --name $ingestJob --resource-group $ResourceGroup).name
    $status = Wait-Execution $ingestJob $run
    Say "  the seeded run ended '$status'"
    Say 'Removing the seed mount and the seed secret ...'
    $apps = Deploy-Stage 'apps' ($common + @{ writeDsns = 'false'; seedSession = 'false' })
    az keyvault secret delete --vault-name $Vault --name 'withings-session-seed' -o none
    for ($i = 0; $i -lt 12; $i++) {
        Start-Sleep -Seconds 5
        az keyvault secret purge --vault-name $Vault --name 'withings-session-seed' -o none 2>$null
        if ($LASTEXITCODE -eq 0) { break }
    }
    if ($status -ne 'Succeeded') {
        Write-Host "The seeded run did not complete. Its log (Log Analytics can lag a few minutes):" -ForegroundColor Yellow
        Write-Host "  az containerapp job logs show -n $ingestJob -g $ResourceGroup --execution $run --container ingest" -ForegroundColor Yellow
        Write-Host "'refused the refresh token' means Withings refused it: run sign_in.py again. Otherwise run the same -SeedFile command again; keep session.json until a run succeeds." -ForegroundColor Yellow
        $script:seedFailed = $true
    }
}

Say ''
Say "MCP address : $($apps.mcpUrl.value)"
Say 'MCP header  : Authorization: Bearer <token>'
Say "MCP token   : az keyvault secret show --vault-name $Vault --name $($apps.mcpTokenSecret.value) --query value -o tsv"
if (-not $clientCredentials) { Say 'Not signed in yet: withings-ingest waits for the seed (README.md, "One-time sign-in").' }
if ($script:seedFailed) { exit 2 }
