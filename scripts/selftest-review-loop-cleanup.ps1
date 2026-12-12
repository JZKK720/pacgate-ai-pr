# Self-test for test-review-loop-journey.ps1's cleanup accounting.
#
# WHY THIS EXISTS (measured 2026-12-11). Two `reviewloop-*` matters survived a gate
# run, and the gate still reported PASS. The cleanup block caught its own failure and
# only printed a [WARN], so a leaked matter and a deleted matter were
# indistinguishable to any caller. That is the defect class this repo keeps paying
# for: a green line that means "did not run" or "did not finish".
#
# It became reachable rather than theoretical the same day: the running pacgate-api
# answers DELETE /api/matters/<id> with 500 for an already-deleted id, which is
# exactly the second delete a re-run performs.
#
# This asserts the GATE'S OWN SOURCE, because the failure mode is a gate that cannot
# fail. Running the journey twice to prove it would need a live stack, a redline
# round trip, and ~5 minutes; the invariant is textual and cheap.
#
# EXIT: 0 = the gate reports cleanup failures as failures, 1 = it can still pass
#       while leaking state, 2 = cannot check.

[CmdletBinding()]
param(
    [string]$GatePath
)

$ErrorActionPreference = 'Stop'
if (-not $GatePath) {
    $GatePath = Join-Path $PSScriptRoot 'test-review-loop-journey.ps1'
}

function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failed++ }
function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green }

$script:failed = 0

if (-not (Test-Path -LiteralPath $GatePath)) {
    Write-Host "CANNOT CHECK: $GatePath not found" -ForegroundColor Yellow
    exit 2
}

$src = Get-Content -LiteralPath $GatePath -Raw

# 1. The gate must count cleanup failures separately from passing assertions.
if ($src -match '\$script:cleanupFailures') {
    Pass 'the gate tracks cleanup failures in their own counter'
} else {
    Fail 'the gate has no cleanup-failure counter: a leaked matter is unwritable state that no caller can see'
}

# 2. Deleting a matter must not swallow its error into a [WARN] only.
$matterDelete = [regex]::Match($src, '(?s)Delete\s+-Path\s+"/api/matters/\$matterId".{0,600}')
if (-not $matterDelete.Success) {
    Fail 'could not locate the matter-delete call; this test needs updating rather than passing'
} else {
    $block = $matterDelete.Value
    if ($block -match '\$script:cleanupFailures\s*\+\+') {
        Pass 'a failed matter delete increments the cleanup-failure counter'
    } else {
        Fail 'a failed matter delete does not increment any counter, so the run can PASS while the matter survives'
    }
}

# 3. The exit path must be able to return non-zero because of cleanup alone.
$tail = $src.Substring([Math]::Max(0, $src.Length - 2500))
if ($tail -match 'cleanupFailures') {
    Pass 'the exit decision consults the cleanup-failure counter'
} else {
    Fail 'the exit decision never consults cleanup failures, so cleanup cannot make the gate red'
}

# 4. The gate must NOT exit 0 on a path that saw a cleanup failure.
if ($tail -match '(?s)if\s*\(\s*\$script:cleanupFailures\s*-gt\s*0\s*\)') {
    Pass 'the summary branches on cleanup failures before reporting PASS'
} else {
    Fail 'the summary has no branch for cleanup failures'
}

Write-Host ''
if ($script:failed -gt 0) {
    Write-Host "RESULT: $($script:failed) self-test check(s) failed - the gate can still PASS while leaking state." -ForegroundColor Red
    exit 1
}
Write-Host 'RESULT: the gate treats a failed cleanup as a failure.' -ForegroundColor Green
exit 0
