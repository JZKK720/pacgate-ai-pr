# Gates the DeerFlow -> Pacgate run-plane adapter (pacgate-run-plane.py).
#
# WHY THIS GATE EXISTS: the adapter decides which matter a DeerFlow run binds
# to and builds the deterministic source locators that let the Pacgate run
# plane de-duplicate replayed events. Both failures are silent in production:
# a wrong scope writes run state into the wrong matter, and a non-deterministic
# locator makes every retry a duplicate event. Neither shows up in a smoke
# test. The unit suite is stdlib-only so it runs anywhere Python 3 exists.
#
# Exit codes: 0 pass, 1 real failure, 2 cannot check. "Cannot check" is never
# a pass.

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

$script:failures = 0
function Fail($m) { Write-Host "  FAIL  $m" -ForegroundColor Red; $script:failures++ }
function Pass($m) { Write-Host "  PASS  $m" -ForegroundColor Green }

Write-Host '=== deerflow run-plane adapter ===' -ForegroundColor Cyan

$suite = 'scripts/test-deerflow-run-plane-adapter.py'
if (-not (Test-Path $suite)) {
    Write-Host "  exit 2 - $suite not found; the adapter test moved and this gate is checking nothing" -ForegroundColor Yellow
    exit 2
}

$candidates = @('.venv/Scripts/python.exe', 'pacgate-adapters/python/.venv/Scripts/python.exe')
foreach ($c in @('python', 'python3')) {
    $cmd = Get-Command $c -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
}

$python = $null
foreach ($c in $candidates) {
    $resolved = if (Test-Path $c) { (Resolve-Path $c).Path } else { $null }
    if (-not $resolved) { continue }
    $ver = & $resolved -c "import sys; print(sys.version_info[0])" 2>$null
    if ($LASTEXITCODE -eq 0 -and "$ver".Trim() -eq '3') { $python = $resolved; break }
}

if (-not $python) {
    Write-Host '  exit 2 - no Python 3 interpreter found; cannot run the adapter suite' -ForegroundColor Yellow
    exit 2
}

$prevEap = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
try {
    $out = & $python $suite 2>&1 | Out-String
    $code = $LASTEXITCODE
}
finally {
    $ErrorActionPreference = $prevEap
}

$ran = [regex]::Match($out, 'Ran (\d+) tests?')
$count = if ($ran.Success) { [int]$ran.Groups[1].Value } else { 0 }

if ($code -ne 0) {
    $out -split "`n" | Where-Object { $_ -match 'FAIL|ERROR|Traceback|AssertionError|Error:' } | Select-Object -First 15 | ForEach-Object { Write-Host "        $($_.Trim())" -ForegroundColor Gray }
    Fail "the run-plane adapter suite failed (exit $code)"
}
elseif ($count -eq 0) {
    Fail 'the adapter suite reported 0 tests - discovery found nothing, so this gate would pass vacuously'
}
else {
    Pass "all $count run-plane adapter tests pass ($python)"
}

Write-Host ''
if ($script:failures -gt 0) {
    Write-Host "FAILED: $($script:failures) run-plane adapter check(s)" -ForegroundColor Red
    exit 1
}
Write-Host 'PASSED: the deerflow run-plane adapter suite is green' -ForegroundColor Green
exit 0
