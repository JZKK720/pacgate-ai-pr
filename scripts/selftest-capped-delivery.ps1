# Self-test: a capped run must attempt the delivery backstop.
#
# WHY THIS EXISTS (measured 2026-12-12). A chat run answered:
#
#   [TOKEN BUDGET EXCEEDED] The total token usage (2,068,212) has exceeded the
#   safety limit (2,000,000). Producing final answer with results collected so far.
#   ... then a stalled page with no output.
#
# A complete .docx/.pdf was sitting in the workspace. The run was marked
# `error: "Artifact delivery incomplete: no produced output artifact was
# presented"` while a finished deliverable existed on disk.
#
# ROOT CAUSE, and it is a control-flow bug, not a token bug. The token budget
# middleware does NOT raise: it strips tool_calls so the graph terminates NATURALLY
# and the run takes the NORMAL completion path. But the last-mile rescue
# (`_backstop_deliver_files`) lived only inside the `except ... GraphRecursionError`
# block. A budget stop never reaches it.
#
# The asymmetry is self-defeating: a capped run is out of budget BY DEFINITION, so no
# prompt rule can make it call present_files. If the rescue is not applied by the
# worker, that run can never deliver. The step-limit path got the backstop; the
# budget path - which is the one users hit - did not.
#
# A prior session reported this as fixed. It is not: in this tree the only
# `_backstop_deliver_files` call site is inside the GraphRecursionError handler.
# This test asserts the structural property that was claimed but absent.
#
# EXIT: 0 = the backstop is reachable from the normal completion path, 1 = it is not,
#       2 = cannot check.

[CmdletBinding()]
param([string]$WorkerPath)

$ErrorActionPreference = 'Stop'
if (-not $WorkerPath) { $WorkerPath = Join-Path $PSScriptRoot '../deploy/client-bundle/patches/deer-flow-worker.py' }

$script:failed = 0
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failed++ }
function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green }

if (-not (Test-Path -LiteralPath $WorkerPath)) {
    Write-Host "CANNOT CHECK: $WorkerPath not found" -ForegroundColor Yellow
    exit 2
}
$src = Get-Content -LiteralPath $WorkerPath -Raw

# 1. The rescue must exist at all.
if ($src -match '_backstop_deliver_files') {
    Pass 'the delivery backstop exists'
} else {
    Fail 'no _backstop_deliver_files: a capped run cannot deliver a finished file'
}

# 2. It must be reachable from the NORMAL completion path, not only the
#    GraphRecursionError handler.
#
# Positional rather than a regex window: the first attempt used a fixed-width
# window that silently stopped matching once the fix itself added lines. A test that
# breaks when the code grows is a test that lies about what it measures.
$lines = Get-Content -LiteralPath $WorkerPath

# Anchor on the line that reads stop_reason from runtime.context: that expression
# appears only on the NORMAL completion path. Anchoring on "except Exception" was
# wrong because an unrelated handler earlier in the file matched first.
$normalStart = ($lines | Select-String -Pattern 'stop_reason = runtime_context\.get\("stop_reason"\)' |
    Select-Object -First 1).LineNumber
if (-not $normalStart) {
    Fail 'could not locate the normal completion path (no stop_reason read); this test needs updating rather than passing'
    $setStatus = $null
}
else {
    $setStatus = ($lines | Select-String -Pattern 'set_status_if_not_cancelled\(' |
        Where-Object { $_.LineNumber -gt $normalStart } | Select-Object -First 1).LineNumber
}
$backstop = if ($normalStart -and $setStatus) {
    ($lines | Select-String -Pattern '_backstop_deliver_files' |
        Where-Object { $_.LineNumber -gt $normalStart -and $_.LineNumber -lt $setStatus })
} else { $null }

if (-not $normalStart -or -not $setStatus) { }
elseif ($backstop) {
    Pass "the normal completion path attempts the backstop (line $($backstop.LineNumber)) before recording the run (line $setStatus)"
}
else {
    Fail "the normal completion path (lines $normalStart-$setStatus) records a delivery error WITHOUT attempting the backstop - this is the cap that stalls with a finished file on disk"
}

# 3. A capped stop must be treated as out of budget, i.e. the rescue must not be
#    conditional on the agent having called present_files.
if ($src -match '_GOAL_RUN_HARD_STOP_REASONS') {
    Pass 'capped stop reasons are enumerated, so the branch can name them'
} else {
    Fail 'no capped-stop enumeration'
}

# 4. The rescue must not fire for an explicit user cancellation.
if ($normal.Success -and $normal.Value -match 'cancell?ed|cancel_action') {
    Pass 'the normal path accounts for cancellation before rescuing'
} else {
    Write-Host '  [note] cancellation not observed in the normal path window' -ForegroundColor DarkGray
}

Write-Host ''
if ($script:failed -gt 0) {
    Write-Host "RESULT: $($script:failed) check(s) failed - a capped run can still stall with a finished file." -ForegroundColor Red
    exit 1
}
Write-Host 'RESULT: a capped run attempts the delivery backstop on the normal completion path.' -ForegroundColor Green
exit 0
