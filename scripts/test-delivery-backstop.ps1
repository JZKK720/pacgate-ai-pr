# Gates the delivery backstop, which nothing ran.
#
# WHY THIS GATE EXISTS: the single most expensive failure on this stack is a
# FINISHED document that never reaches the user. Measured 2026-12-10 (thread
# 46be0b39): the rendered PDF landed in `workspace/` at 22:55 and the DOCX at
# 22:56, and the run then spent every remaining super-step on inspection scripts
# and died at the recursion ceiling WITHOUT ever copying either to `outputs/`.
# The user was told the run failed while the deliverable sat one `cp` away.
#
# The worker fix (`_backstop_deliver_files` in patches/deer-flow-worker.py) ships
# a provably-stable file itself when a run is about to report a step-limit
# failure. scripts/test-delivery-backstop.py proves it, including a replay of the
# real failed thread's workspace mix - but until 2026-12-11 no runner referenced
# that file, so the fix had zero regression cover and a .py nobody invokes is a
# test that passes only when a human types the command.
#
# SCOPE: it must run INSIDE the deer-flow image, because the worker under test is
# the one baked into the shipped image - testing the host copy of the patch would
# prove nothing about what clients run. The .py dispatches itself with
# `docker exec` and uses the backend venv (/app/backend/.venv/bin/python); the
# plain `python3` on that PATH cannot import deerflow, which is why the documented
# one-liner used to exit 2 and never report anything.
#
# Exit codes: 0 pass, 1 real failure, 2 cannot check. Cannot-check is never a pass.

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

Write-Host '=== delivery backstop (finished files reach outputs/) ===' -ForegroundColor Cyan

$test = 'scripts/test-delivery-backstop.py'
if (-not (Test-Path $test)) {
    Write-Host "  exit 2 - $test not found; the suite moved and this gate is checking nothing" -ForegroundColor Yellow
    exit 2
}

# The container is the prerequisite, so probe it here and report CANNOT CHECK
# rather than letting the test fail for an environment reason.
$running = (& docker ps --filter 'name=^deer-flow$' --format '{{.Names}}' 2>$null | Out-String).Trim()
if ($running -ne 'deer-flow') {
    Write-Host '  exit 2 - the deer-flow container is not running; cannot exercise the shipped worker' -ForegroundColor Yellow
    exit 2
}

$python = $null
foreach ($c in @('.venv/Scripts/python.exe', 'python', 'python3')) {
    $resolved = if (Test-Path $c) { (Resolve-Path $c).Path } else { (Get-Command $c -ErrorAction SilentlyContinue).Source }
    if (-not $resolved) { continue }
    $ver = & $resolved -c "import sys; print(sys.version_info[0])" 2>$null
    if ($LASTEXITCODE -eq 0 -and "$ver".Trim() -eq '3') { $python = $resolved; break }
}
if (-not $python) {
    Write-Host '  exit 2 - no Python 3 interpreter found; cannot run the backstop test' -ForegroundColor Yellow
    exit 2
}

& $python $test
$code = $LASTEXITCODE
if ($code -eq 0) {
    Write-Host '  PASS  a finished file is rescued from the workspace on a step-limit failure' -ForegroundColor Green
}
elseif ($code -eq 2) {
    Write-Host '  exit 2 - the backstop test could not run inside the deer-flow image' -ForegroundColor Yellow
}
else {
    Write-Host "  FAIL  backstop test exited $code" -ForegroundColor Red
}
exit $code
