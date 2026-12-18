# Re-mint the frontend's service token before it expires, and recreate the consumer.
#
# WHY THIS EXISTS (measured 2026-12-12). `PACGATE_JWT_TOKEN` expired a second time
# (1133 minutes), breaking the /api/pacgate proxy and the sanitizer review panel
# while every container reported healthy. The design constraint matters more than
# the symptom:
#
#   * The token is an 8-HOUR SERVICE token. `pacgate_auth` has a test asserting
#     SERVICE_TOKEN_TTL_HOURS <= 12, with the comment "a service token should not
#     outlive a working day". A never-expiring service token is therefore not an
#     available fix - it would violate the codebase's own stated invariant.
#   * pacgate-api has no refresh endpoint. The supported path is to RE-MINT with the
#     same subject/user_id/matter_ids, which is exactly what the Python adapters
#     (patches/pacgate-adapter-client.py) already do. The frontend proxy is the one
#     consumer that never got that treatment.
#   * The running container cannot see a changed .env, so a re-mint alone changes
#     nothing. The recreate is part of the fix, not a step after it.
#   * Renewal re-mints with the token's OWN `matter_ids` - it can never widen the
#     scope. A token minted before a matter was granted keeps the old scope
#     forever; granting a matter means minting a token with the added id, writing
#     .env, and recreating all three consumers (deer-flow, deer-flow-frontend,
#     pacgate-mcp), not only the frontend.
#
# PRIVILEGE NOTE, because this is the part that is not a coding decision:
# POST /api/auth/service-tokens requires a PLATFORM ADMIN principal. Renewing
# unattended therefore means the deploying machine keeps an admin credential to
# mint with. That is a real widening of what this box holds, so it is opt-in and
# stated here rather than assumed.
#
# EXIT: 0 = renewed (or still valid), 1 = renewal failed, 2 = cannot check.

[CmdletBinding()]
param(
    [string]$BaseUrl = 'http://localhost:8089/pacgate',
    [string]$EnvFile = '',
    [string]$ComposeFile = '',
    [string]$Service = 'deer-flow-frontend',
    # Re-mint only when fewer than this many minutes remain.
    [int]$RenewBelowMinutes = 60,
    # Report only.
    [switch]$Check,
    # Recreate the container after writing. Default on: without it nothing changes.
    [switch]$SkipRecreate
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $EnvFile) { $EnvFile = Join-Path $repo 'deploy/client-bundle/.env' }
if (-not $ComposeFile) { $ComposeFile = Join-Path $repo 'deploy/client-bundle/compose.bundle.yaml' }

function CannotCheck($m) {
    Write-Host "CANNOT CHECK: $m" -ForegroundColor Yellow
    exit 2
}
function Ok($m) { Write-Host "  [PASS] $m" -ForegroundColor Green }
function Bad($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red }

Write-Host '=== frontend service token ==='

if (-not (Test-Path -LiteralPath $EnvFile)) { CannotCheck "no .env at $EnvFile" }

$lines = [System.IO.File]::ReadAllLines($EnvFile)
function Get-EnvValue([string]$name) {
    foreach ($l in $lines) {
        if ($l -match "^\s*$name\s*=(.*)$") { return $Matches[1].Trim() }
    }
    return $null
}

function Get-Claims([string]$token) {
    if (-not $token) { return $null }
    $parts = $token -split '\.'
    if ($parts.Count -ne 3) { return $null }
    $pad = $parts[1].Replace('-', '+').Replace('_', '/')
    while ($pad.Length % 4) { $pad += '=' }
    try { return [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($pad)) | ConvertFrom-Json }
    catch { return $null }
}

$token = Get-EnvValue 'PACGATE_JWT_TOKEN'
$claims = Get-Claims $token

if (-not $claims -or -not $claims.exp) {
    Bad 'PACGATE_JWT_TOKEN is missing or not a decodable JWT with an exp claim'
    Write-Host '        Mint one: POST /api/auth/service-tokens (see .env.example)' -ForegroundColor DarkGray
    exit 1
}

$expiry = [DateTimeOffset]::FromUnixTimeSeconds([long]$claims.exp)
$minutesLeft = [math]::Round(($expiry - [DateTimeOffset]::UtcNow).TotalMinutes)
$subject = $claims.sub
$matterIds = @($claims.matter_ids)
$userId = $claims.user_id

Write-Host "  subject=$subject matter_ids=$($matterIds -join ',')" -ForegroundColor DarkGray
Write-Host "  expires $($expiry.UtcDateTime.ToString('u')) ($minutesLeft minute(s) left)" -ForegroundColor DarkGray

if ($minutesLeft -gt $RenewBelowMinutes) {
    Ok "still valid for $minutesLeft minute(s); nothing to renew"
    exit 0
}

if ($Check) {
    Bad "expires in $minutesLeft minute(s) - renew it (run without -Check)"
    exit 1
}

# ── companions ─────────────────────────────────────────────────────────────
# The mint route needs a PLATFORM ADMIN principal. These are the install's own
# admin credentials; without them this CANNOT proceed, and it says so rather than
# minting something broader or failing obscurely.
$email = Get-EnvValue 'PACGATE_API_EMAIL'
$password = Get-EnvValue 'PACGATE_API_PASSWORD'
if (-not $email -or -not $password) {
    CannotCheck 'PACGATE_API_EMAIL / PACGATE_API_PASSWORD are needed to obtain an admin token for the mint call'
}
if (-not $matterIds -or $matterIds.Count -eq 0 -or -not $userId) {
    CannotCheck 'the current token carries no matter_ids/user_id, so the original scope cannot be preserved'
}

# ── mint ───────────────────────────────────────────────────────────────────
$loginBody = @{ email = $email; password = $password } | ConvertTo-Json -Compress
$adminToken = $null
foreach ($p in @("$BaseUrl/api/auth/login", "$BaseUrl/auth/login")) {
    try {
        $login = Invoke-RestMethod -Uri $p -Method Post -Body $loginBody -ContentType 'application/json' -TimeoutSec 20
        if ($login.token) { $adminToken = $login.token; break }
    }
    catch { }
}
if (-not $adminToken) {
    Bad "admin login failed at $BaseUrl - cannot mint"
    exit 1
}

$mintBody = @{
    subject    = $subject
    user_id    = $userId
    matter_ids = $matterIds
} | ConvertTo-Json -Compress

$fresh = $null
try {
    $resp = Invoke-RestMethod -Uri "$BaseUrl/api/auth/service-tokens" -Method Post `
        -Headers @{ Authorization = "Bearer $adminToken" } `
        -ContentType 'application/json' -Body $mintBody -TimeoutSec 30
    $fresh = $resp.token
}
catch {
    Bad "mint failed: $($_.Exception.Message)"
    Write-Host '        A 403 here means the configured account is not a PLATFORM ADMIN.' -ForegroundColor DarkGray
    exit 1
}
if (-not $fresh) { Bad 'mint returned no token'; exit 1 }
Ok 're-minted with the original subject/user_id/matter_ids'

# Verify the scope did not widen - a wider token would be a silent authority change.
$newClaims = Get-Claims $fresh
$newMatter = @($newClaims.matter_ids)
if (($newMatter -join ',') -ne ($matterIds -join ',')) {
    Bad "the new token's matter scope differs ($($newMatter -join ',')) - refusing to install it"
    exit 1
}
Ok 'the new token carries exactly the original matter scope'

# ── write .env ─────────────────────────────────────────────────────────────
$out = foreach ($l in $lines) {
    if ($l -match '^\s*PACGATE_JWT_TOKEN\s*=') { "PACGATE_JWT_TOKEN=$fresh" } else { $l }
}
[System.IO.File]::WriteAllLines($EnvFile, @($out), (New-Object System.Text.UTF8Encoding($false)))
Ok "wrote the new token to $EnvFile"

# ── recreate the consumer ──────────────────────────────────────────────────
# The container holds the OLD value in its environment. Writing the file alone
# changes nothing, which is precisely how an earlier fix looked applied when it
# was not.
if ($SkipRecreate) {
    Write-Host "  [note] -SkipRecreate: $Service still holds the OLD token until recreated" -ForegroundColor Yellow
    exit 0
}

$bundleDir = Split-Path -Parent $ComposeFile
Push-Location $bundleDir
try {
    & docker compose -f (Split-Path -Leaf $ComposeFile) up -d --force-recreate --no-deps $Service 2>&1 |
        Select-Object -Last 2 | ForEach-Object { Write-Host "  $_" -ForegroundColor DarkGray }
    if ($LASTEXITCODE -ne 0) {
        Bad "recreating $Service failed; it still holds the OLD token"
        exit 1
    }
}
finally { Pop-Location }

Ok "recreated $Service with the new token"

Write-Host ''
Write-Host 'RESULT: the frontend token is renewed and the consumer is restarted.' -ForegroundColor Green
exit 0
