# OfficeCLI version coherence gate.
#
# WHY THIS EXISTS. Measured 2026-12-10: the deliverable-docx skill vendored a
# verbatim `officecli help` capture taken from 1.0.164, while the deer-flow image
# baked v1.0.149. The agent read documentation for a different binary than the
# one it executed, and two documented elements (`table-row`, `table-cell`) did not
# exist in the shipped help output. Nothing detected this because nothing compared
# the three places the version appears:
#
#   1. deploy/deer-flow-pacgate/Dockerfile  -> ARG OFFICECLI_VERSION (what ships)
#   2. skills/.../references/officecli-help.txt -> the captured banner (what the
#      agent is told the binary can do)
#   3. the RUNNING container -> `officecli --version` (what actually answers)
#
# A second, worse drift was also found: officecli SELF-UPDATES from github.com on
# first invocation. The baked 1.0.149 binary was silently replaced by 1.0.164 at
# runtime, so the deployed version depended on the client network and the day the
# image first ran. compose.*.yaml now sets OFFICECLI_SKIP_UPDATE=1; this gate
# proves both that the variable is wired and that the binary stayed put.
#
# ASSERTS:
#   A1 the Dockerfile pin is a concrete vX.Y.Z tag (not `latest`, not a branch)
#   A2 the vendored help reference records the SAME version as the pin
#   A3 both compose lanes set OFFICECLI_SKIP_UPDATE (self-update disabled)
#   A4 (live, optional) the running container reports the pinned version
#   A5 (live, optional) a second invocation does not change the binary
#
# Exit: 0 = pass, 1 = a real failure, 2 = cannot check (missing inputs).
#
# Usage: pwsh -File scripts/test-officecli-version-coherence.ps1
#        pwsh -File scripts/test-officecli-version-coherence.ps1 -SkipLive

[CmdletBinding()]
param(
    [string]$Dockerfile = '',
    [string]$HelpReference = '',
    [string]$Container = 'deer-flow',
    [switch]$SkipLive
)

$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Dockerfile) { $Dockerfile = Join-Path $repo 'deploy/deer-flow-pacgate/Dockerfile' }
if (-not $HelpReference) { $HelpReference = Join-Path $repo 'deploy/client-bundle/deer-flow-skills/deliverable-docx/references/officecli-help.txt' }

$script:failures = 0
$script:checks = 0
function Check($label, $condition, $detail = '') {
    $script:checks++
    if ($condition) {
        Write-Host "  [PASS] $label" -ForegroundColor Green
    } else {
        Write-Host "  [FAIL] $label" -ForegroundColor Red
        if ($detail) { Write-Host "         $detail" -ForegroundColor DarkGray }
        $script:failures++
    }
}
function CannotCheck($message) {
    Write-Host "`nCANNOT CHECK: $message" -ForegroundColor Yellow
    exit 2
}

Write-Host '=== officecli version coherence ===' -ForegroundColor Cyan

if (-not (Test-Path $Dockerfile)) { CannotCheck "missing Dockerfile: $Dockerfile" }
if (-not (Test-Path $HelpReference)) { CannotCheck "missing help reference: $HelpReference" }

# -- A1: the pin is a concrete release tag -----------------------------------
$df = Get-Content $Dockerfile -Raw
$m = [regex]::Match($df, '(?m)^\s*ARG\s+OFFICECLI_VERSION\s*=\s*(\S+)\s*$')
if (-not $m.Success) { CannotCheck "no 'ARG OFFICECLI_VERSION=' found in $Dockerfile" }
$pinRaw = $m.Groups[1].Value.Trim()
$pin = $pinRaw -replace '^v', ''

Check 'the pin is a concrete vX.Y.Z release tag' `
    ($pin -match '^\d+\.\d+\.\d+$') `
    "got '$pinRaw' - a floating tag (latest/main) makes the shipped binary unreproducible"
Write-Host "         pinned: v$pin" -ForegroundColor DarkGray

# -- A2: the vendored help reference matches the pin -------------------------
$ref = Get-Content $HelpReference -Raw
$rv = [regex]::Match($ref, 'officecli version:\s*(\d+(?:\.\d+)*)')
if (-not $rv.Success) {
    Check 'the help reference records the officecli version it was captured from' $false `
        "no 'officecli version: X.Y.Z' banner in $HelpReference - re-capture it and keep the banner"
} else {
    $refVersion = $rv.Groups[1].Value
    Write-Host "         documented: v$refVersion" -ForegroundColor DarkGray
    Check 'the documented version matches the pinned version' `
        ($refVersion -eq $pin) `
        "skill documents v$refVersion but the image bakes v$pin. Either bump ARG OFFICECLI_VERSION to v$refVersion, or re-capture the help text from v$pin. Do not leave the agent reading docs for a binary it does not have."
}

# -- A3: self-update is disabled in BOTH compose lanes -----------------------
foreach ($lane in @('deploy/client-bundle/compose.prod.yaml', 'deploy/client-bundle/compose.bundle.yaml')) {
    $lanePath = Join-Path $repo $lane
    if (-not (Test-Path $lanePath)) { CannotCheck "missing compose lane: $lane" }
    $lc = Get-Content $lanePath -Raw
    $hasSkip = $lc -match '(?m)^\s*OFFICECLI_SKIP_UPDATE:\s*\$\{OFFICECLI_SKIP_UPDATE:-1\}'
    Check "$lane disables officecli self-update" $hasSkip `
        "expected 'OFFICECLI_SKIP_UPDATE: `${OFFICECLI_SKIP_UPDATE:-1}'. Without it the binary rewrites itself from github.com on first run, so the deployed version depends on the client network."
}

# -- A4/A5: live container (optional) ---------------------------------------
if ($SkipLive) {
    Write-Host '  [skip] live container checks (-SkipLive)' -ForegroundColor DarkGray
} else {
    $running = & docker ps --filter "name=^/$Container$" --format '{{.Names}}' 2>$null
    if (-not $running) {
        Write-Host "  [skip] live checks - container '$Container' is not running" -ForegroundColor DarkGray
    } else {
        $live = (& docker exec $Container sh -c 'officecli --version' 2>$null | Select-Object -First 1)
        if (-not $live) {
            Write-Host '  [skip] live checks - could not read officecli version' -ForegroundColor DarkGray
        } else {
            $live = ($live -replace '^v', '').Trim()
            Check "the running container reports the pinned version (v$pin)" `
                ($live -eq $pin) `
                "container reports v$live, image pins v$pin. If this persists with OFFICECLI_SKIP_UPDATE set, the image predates the pin bump and needs a rebuild."

            # A5: invoke twice and prove the binary did not change under us.
            $before = (& docker exec $Container sh -c 'md5sum /usr/local/bin/officecli' 2>$null | Select-Object -First 1)
            & docker exec $Container sh -c 'officecli --version >/dev/null 2>&1' | Out-Null
            $after = (& docker exec $Container sh -c 'md5sum /usr/local/bin/officecli' 2>$null | Select-Object -First 1)
            Check 'invoking officecli does not replace the binary' `
                ($before -and $after -and ($before -eq $after)) `
                "binary hash changed: '$before' -> '$after' - self-update is still active"
        }
    }
}

Write-Host ''
if ($script:failures -eq 0) {
    Write-Host "RESULT: $($script:checks) passed, 0 failed" -ForegroundColor Green
    exit 0
}
Write-Host "RESULT: $($script:checks - $script:failures) passed, $($script:failures) FAILED" -ForegroundColor Red
exit 1
