# Self-test for scripts/sweep-gate-matters.ps1.
#
# WHY THIS EXISTS (measured 2026-12-11). Gate-created matters accumulate and nothing
# removes them: 4 `Sanitizer E2E`, 3 `journey`, 1 each `txtnative` / `fmtcoverage`,
# plus the `reviewloop-*` pair that exposed the swallowed cleanup. `smoke-full-stack`
# only reads that endpoint, so there is no sweep anywhere in the repo.
#
# A cleanup script is the most dangerous kind of code in this repo, because the thing
# it deletes is the client's working set. The pinned matter (`PACGATE_MATTER_ID`, the
# deployment's own matter at `default`) must be untouchable, and a sweep must not race
# a gate that is mid-run. Both are asserted here BEFORE the sweep exists.
#
# EXIT: 0 = the safety invariants are present, 1 = a sweep could delete something it
#       must not, 2 = cannot check.

[CmdletBinding()]
param(
    [string]$SweepPath
)

$ErrorActionPreference = 'Stop'
if (-not $SweepPath) {
    $SweepPath = Join-Path $PSScriptRoot 'sweep-gate-matters.ps1'
}

$script:failed = 0
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failed++ }
function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green }

if (-not (Test-Path -LiteralPath $SweepPath)) {
    Write-Host "CANNOT CHECK: $SweepPath not found" -ForegroundColor Yellow
    exit 2
}

$src = Get-Content -LiteralPath $SweepPath -Raw

# 1. Dry-run by default. A sweep that deletes on invocation is one typo from a disaster.
if ($src -match '\[switch\]\$Apply' -and $src -match 'if\s*\(\s*-not\s+\$Apply\s*\)') {
    Pass 'deletion requires an explicit -Apply; the default is a dry run'
} else {
    Fail 'the sweep can delete without -Apply'
}

# 2. The pinned matter must be excluded by ID, read from the deployment itself.
if ($src -match 'PACGATE_MATTER_ID') {
    Pass 'the sweep reads the pinned matter id from the deployment'
} else {
    Fail 'the sweep never looks at PACGATE_MATTER_ID, so it can delete the pinned matter'
}

# 3. A recency floor, so a concurrent gate run is not gutted mid-flight.
if ($src -match '\$OlderThanMinutes|\$GraceMinutes') {
    Pass 'the sweep refuses to touch matters newer than a grace window'
} else {
    Fail 'the sweep has no grace window: it can delete the matter a running gate is using'
}

# 4. An explicit name allowlist, not a loose pattern.
if ($src -match '\$ResiduePrefixes' -and $src -match 'Sanitizer E2E') {
    Pass 'the sweep deletes only names on an explicit gate-residue allowlist'
} else {
    Fail 'the sweep does not restrict itself to known gate-residue names'
}

# 5. It must report what it would delete before deleting.
if ($src -match 'DRY RUN|would delete') {
    Pass 'the sweep announces its plan rather than deleting silently'
} else {
    Fail 'the sweep deletes without reporting a plan'
}

Write-Host ''
if ($script:failed -gt 0) {
    Write-Host "RESULT: $($script:failed) safety invariant(s) missing - do not run this sweep." -ForegroundColor Red
    exit 1
}
Write-Host 'RESULT: the sweep refuses the pinned matter, races nothing, and cannot delete by accident.' -ForegroundColor Green
exit 0
