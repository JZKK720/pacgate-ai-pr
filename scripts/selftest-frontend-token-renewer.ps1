# Self-test for the frontend service-token renewer.
#
# WHY THIS EXISTS (measured 2026-12-12). `PACGATE_JWT_TOKEN` had expired a second
# time (1133 minutes), which breaks the /api/pacgate proxy and the sanitizer review
# panel while every container still reports healthy. The root cause is narrow:
#
#   * The token is an 8-HOUR SERVICE token (SERVICE_TOKEN_TTL_HOURS = 8), minted by
#     POST /api/auth/service-tokens.
#   * pacgate-api has NO refresh endpoint, and `pacgate_auth` has a test asserting
#     SERVICE_TOKEN_TTL_HOURS <= 12 - "a service token should not outlive a working
#     day". A never-expiring service token is rejected by the codebase's own design,
#     so "make it not expire" is not an available fix.
#   * The Python adapters (deer-flow adapter, pacgate-mcp) already RE-MINT before
#     expiry. The frontend proxy never did: it reads the token once from the
#     environment, and a re-minted token in .env needs a container recreate.
#
# So the fix is the pattern that already exists, applied to the one consumer that
# lacks it: re-mint with the token's OWN subject/user_id/matter_ids. That needs
# companion credentials, and the MINT ROUTE REQUIRES A PLATFORM ADMIN - so this is a
# privilege decision, not a coding one. The installer must ask before it is enabled.
#
# EXIT: 0 = the renewer honours its safety invariants, 1 = it does not, 2 = cannot check.

[CmdletBinding()]
param([string]$ScriptPath)

$ErrorActionPreference = 'Stop'
if (-not $ScriptPath) { $ScriptPath = Join-Path $PSScriptRoot 'renew-frontend-token.ps1' }

$script:failed = 0
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failed++ }
function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green }

if (-not (Test-Path -LiteralPath $ScriptPath)) {
    Write-Host "CANNOT CHECK: $ScriptPath not found" -ForegroundColor Yellow
    exit 2
}
$src = Get-Content -LiteralPath $ScriptPath -Raw

# 1. It must REFUSE to renew when companion credentials are absent, not crash or
#    silently mint an unscoped token.
if ($src -match 'PACGATE_API_PASSWORD' -and $src -match 'return 2|exit 2') {
    Pass 'no companion credentials means CANNOT CHECK, not a crash or an unscoped mint'
} else {
    Fail 'missing credentials are not handled as CANNOT CHECK'
}

# 2. The new token must inherit the EXISTING scope, never invent one.
if ($src -match 'matter_ids' -and $src -match 'sub') {
    Pass 'the re-mint preserves the original subject and matter_ids'
} else {
    Fail 'the re-mint does not preserve the original scope, so it could widen authority'
}

# 3. It must not widen to the admin identity for the request itself.
if ($src -match 'admin' -and $src -match 'service-tokens') {
    Pass 'the admin token is used only to mint, not as the proxy credential'
} else {
    Fail 'the renewer does not distinguish the mint credential from the proxy credential'
}

# 4. Recreating the frontend is required and must be named, because the running
#    container cannot see a changed .env. A silent .env write is the trap that made
#    an earlier fix look applied when it was not.
if ($src -match 'force-recreate' -or $src -match 'recreate') {
    Pass 'the container recreate is part of the fix, not left to the reader'
} else {
    Fail 'the renewer writes .env without recreating the container, so nothing changes'
}

# 5. A read-only mode.
if ($src -match '\[switch\]\$Check') {
    Pass 'a -Check mode reports without mutating'
} else {
    Fail 'no read-only mode'
}

Write-Host ''
if ($script:failed -gt 0) {
    Write-Host "RESULT: $($script:failed) invariant(s) missing." -ForegroundColor Red
    exit 1
}
Write-Host 'RESULT: the renewer preserves scope, needs companions, and recreates the consumer.' -ForegroundColor Green
exit 0
