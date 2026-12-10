# Is the pinned OfficeCLI the current upstream release?
#
# WHY THIS EXISTS. Document generation is this product's primary job, so the
# document binary has to be current. Two failure modes are both unacceptable:
#
#   1. SILENT DRIFT. officecli self-updates from github.com on first invocation.
#      Measured 2026-12-10: a baked v1.0.149 binary replaced itself with 1.0.164 at
#      runtime, so the deployed version depended on the client network and on the
#      day the image first ran. Unreproducible. compose sets OFFICECLI_SKIP_UPDATE=1.
#   2. SILENT STALENESS. Turning self-update off without watching upstream traps
#      every client on whatever version happened to be pinned. That is the other
#      half of the same bug.
#
# This gate closes (2): it compares the Dockerfile pin against the latest upstream
# release and reports the gap loudly. It is a REPORTING gate locally (a slightly
# older pin is not a broken build) and a BLOCKING gate in the release preflight
# (shipping a stale document engine on purpose is a decision, not an accident).
#
# Exit: 0 = pin is current, 1 = pin is behind (or ahead/unresolvable), 2 = cannot check.
#
# Usage: pwsh -File scripts/check-officecli-upstream.ps1
#        pwsh -File scripts/check-officecli-upstream.ps1 -FailIfBehind
#        pwsh -File scripts/check-officecli-upstream.ps1 -Json

[CmdletBinding()]
param(
    [string]$Dockerfile = '',
    [string]$Repo = 'iOfficeAI/OfficeCLI',
    # Turn "behind upstream" into a non-zero exit. Use in release preflight.
    [switch]$FailIfBehind,
    [switch]$Json
)

$ErrorActionPreference = 'Continue'
if (-not $Dockerfile) {
    $Dockerfile = Join-Path (Split-Path -Parent $PSScriptRoot) 'deploy/deer-flow-pacgate/Dockerfile'
}

function CannotCheck($message) {
    if ($Json) {
        [pscustomobject]@{ status = 'cannot_check'; detail = $message } | ConvertTo-Json -Compress
    } else {
        Write-Host "CANNOT CHECK: $message" -ForegroundColor Yellow
    }
    exit 2
}

if (-not (Test-Path $Dockerfile)) { CannotCheck "missing Dockerfile: $Dockerfile" }

$df = Get-Content $Dockerfile -Raw
$m = [regex]::Match($df, '(?m)^\s*ARG\s+OFFICECLI_VERSION\s*=\s*(\S+)\s*$')
if (-not $m.Success) { CannotCheck "no 'ARG OFFICECLI_VERSION=' in $Dockerfile" }
$pinRaw = $m.Groups[1].Value.Trim()
$pin = $pinRaw -replace '^v', ''
if ($pin -notmatch '^\d+\.\d+\.\d+$') { CannotCheck "pin '$pinRaw' is not a concrete vX.Y.Z tag" }

# Upstream latest. gh first (authenticated, reliable); plain HTTPS as a fallback
# because a client/CI network may have gh but not have gh authenticated.
$latest = $null
$latestSource = $null
try {
    $ghOut = & gh api "repos/$Repo/releases/latest" --jq '.tag_name' 2>$null
    if ($ghOut) { $latest = ($ghOut | Select-Object -First 1).Trim() -replace '^v', ''; $latestSource = 'gh api' }
} catch { }
if (-not $latest) {
    try {
        $resp = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" `
            -Headers @{ 'User-Agent' = 'pacgate-check'; 'Accept' = 'application/vnd.github+json' } -TimeoutSec 30
        if ($resp.tag_name) { $latest = $resp.tag_name -replace '^v', ''; $latestSource = 'api.github.com' }
    } catch { }
}
if (-not $latest) { CannotCheck "could not reach the GitHub API to resolve the latest $Repo release" }

function Compare-Semver([string]$a, [string]$b) {
    $pa = $a.Split('.') | ForEach-Object { [int]$_ }
    $pb = $b.Split('.') | ForEach-Object { [int]$_ }
    for ($i = 0; $i -lt 3; $i++) {
        if ($pa[$i] -lt $pb[$i]) { return -1 }
        if ($pa[$i] -gt $pb[$i]) { return 1 }
    }
    return 0
}

$cmp = Compare-Semver $pin $latest
$state = switch ($cmp) { -1 { 'behind' } 0 { 'current' } 1 { 'ahead' } }

if ($Json) {
    [pscustomobject]@{
        status     = $state
        pinned     = $pin
        latest     = $latest
        source     = $latestSource
        dockerfile = $Dockerfile
    } | ConvertTo-Json -Compress
} else {
    Write-Host '=== officecli upstream currency ===' -ForegroundColor Cyan
    Write-Host "  pinned : v$pin"
    Write-Host "  latest : v$latest  ($latestSource)"
    switch ($state) {
        'current' {
            Write-Host "  [PASS] the pin is the current upstream release" -ForegroundColor Green
        }
        'behind' {
            Write-Host "  [WARN] the pin is $($cmp * -1) release(s) behind upstream" -ForegroundColor Yellow
            Write-Host '         Document generation is the primary product job; do not let this' -ForegroundColor DarkGray
            Write-Host "         age. Upgrade with:" -ForegroundColor DarkGray
            Write-Host "           pwsh -File scripts/bump-officecli.ps1" -ForegroundColor DarkGray
        }
        'ahead' {
            Write-Host "  [WARN] the pin is AHEAD of the latest public release - a pre-release tag," -ForegroundColor Yellow
            Write-Host '         or the release was unpublished. Confirm this is deliberate.' -ForegroundColor DarkGray
        }
    }
}

if ($state -eq 'current') { exit 0 }
if ($FailIfBehind) {
    if (-not $Json) { Write-Host '  [FAIL] -FailIfBehind set: refusing to ship a stale document engine' -ForegroundColor Red }
    exit 1
}
exit 1
