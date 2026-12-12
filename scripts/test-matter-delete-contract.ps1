# Assert the DEPLOYED pacgate-api answers 404 for a matter that does not exist.
#
# WHY THIS EXISTS (measured 2026-12-11). The 404 fix was correct in source,
# compiled clean, and passed its Rust test - and the running image still answered
# 500, because the image was built the day BEFORE the handler changed. Nothing in
# the suite noticed: the only assertion on this behaviour was an `#[ignore]`d Rust
# test that needs a migrated Postgres and therefore never runs against a live stack.
#
# That gap is the defect class, not the 500 itself. A source-only assertion cannot
# see a stale image, and a stale image is the normal state of this box, because the
# release policy routes builds upstream. So the deployment gets its own gate.
#
# WHY 500 AND NOT 404 IS THE BUG. `install.ps1` probes this endpoint to decide
# whether a configured PACGATE_MATTER_ID is real. A 500 reads as "the API is down"
# and sends the operator to the database; a 404 reads as "that id does not exist".
# Every cleanup path also deletes twice after a re-run, so the second delete is the
# common case, not an exotic one.
#
# EXIT: 0 = the deployed API discriminates correctly, 1 = it does not, 2 = cannot check.

[CmdletBinding()]
param(
    [string]$BaseUrl = 'http://localhost:8089/pacgate',
    [string]$EnvFile = ''
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $EnvFile) { $EnvFile = Join-Path $repo 'deploy/client-bundle/.env' }

function CannotCheck($m) {
    Write-Host "CANNOT CHECK: $m" -ForegroundColor Yellow
    exit 2
}

Write-Host '=== the deployed API reports a missing matter as 404, not 500 ==='

if (-not (Test-Path -LiteralPath $EnvFile)) { CannotCheck "no .env at $EnvFile" }
$email = $null; $password = $null
foreach ($line in [System.IO.File]::ReadAllLines($EnvFile)) {
    if     ($line -match '^PACGATE_API_EMAIL=(.+)$')    { $email    = $Matches[1].Trim() }
    elseif ($line -match '^PACGATE_API_PASSWORD=(.+)$') { $password = $Matches[1].Trim() }
}
if (-not $email -or -not $password) { CannotCheck 'PACGATE_API_EMAIL / PACGATE_API_PASSWORD missing from .env' }

$token = $null
foreach ($p in @("$BaseUrl/api/auth/login", "$BaseUrl/auth/login")) {
    try {
        $body = @{ email = $email; password = $password } | ConvertTo-Json -Compress
        $login = Invoke-RestMethod -Uri $p -Method Post -Body $body -ContentType 'application/json' -TimeoutSec 20
        if ($login.token) { $token = $login.token; break }
    }
    catch { }
}
if (-not $token) { CannotCheck "login failed at $BaseUrl - is the stack up?" }
$H = @{ Authorization = "Bearer $token" }

# A well-formed UUID that cannot exist. Using a malformed id would be a 400 and
# would test the wrong branch.
$missing = '00000000-0000-4000-8000-000000000000'

$status = $null; $body = ''
try {
    $r = Invoke-WebRequest -Uri "$BaseUrl/api/matters/$missing" -Method Delete -Headers $H -TimeoutSec 30
    $status = [int]$r.StatusCode
}
catch {
    $status = [int]$_.Exception.Response.StatusCode.value__
    try {
        $sr = New-Object System.IO.StreamReader($_.Exception.Response.GetResponseStream())
        $body = $sr.ReadToEnd()
    }
    catch { }
}

Write-Host "  DELETE /api/matters/<missing> -> HTTP $status" -ForegroundColor DarkGray

switch ($status) {
    404 {
        Write-Host '  [PASS] a missing matter is reported as 404' -ForegroundColor Green
    }
    500 {
        Write-Host '  [FAIL] the deployed API answers 500 for a matter that does not exist' -ForegroundColor Red
        if ($body) {
            $short = if ($body.Length -gt 200) { $body.Substring(0, 200) } else { $body }
            Write-Host "         body: $short" -ForegroundColor DarkGray
        }
        Write-Host '         A 500 claims the database is broken when the answer is "no such id".' -ForegroundColor DarkGray
        Write-Host '         If the source fix is present (grep TenantError::MatterNotFound in' -ForegroundColor DarkGray
        Write-Host '         crates/pacgate-api/src/matters.rs), the running IMAGE predates it.' -ForegroundColor DarkGray
        Write-Host '         Per docs/superpowers/decisions/2026-11-08-no-local-release-cut.md this' -ForegroundColor DarkGray
        Write-Host '         box does not build; the fix reaches clients with the next release.' -ForegroundColor DarkGray
    }
    200 {
        Write-Host '  [FAIL] DELETE succeeded for a matter that should not exist' -ForegroundColor Red
        Write-Host '         Either the id is not as unique as assumed, or the handler does not check.' -ForegroundColor DarkGray
    }
    default {
        Write-Host "  [FAIL] expected 404; got $status" -ForegroundColor Red
    }
}

Write-Host ''
if ($status -eq 404) {
    Write-Host 'RESULT: the deployed API discriminates a missing matter correctly.' -ForegroundColor Green
    exit 0
}
Write-Host 'RESULT: the deployed API misreports a missing matter. See the diagnosis above.' -ForegroundColor Red
exit 1
