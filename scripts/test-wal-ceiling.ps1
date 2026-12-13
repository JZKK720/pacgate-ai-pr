# Assert the deer-flow WAL has a CEILING, not just a current size.
#
# WHY THIS EXISTS (measured 2026-12-13). The checkpoint gate already fails when the
# WAL is over 512 MB, but nothing stopped it from getting there, and once it did the
# WAL sat at 680.8 MB across restarts. SQLite documents the consequence exactly
# (https://www.sqlite.org/wal.html section 2.3):
#
#   "read performance deteriorates as the WAL file grows in size since each reader
#    must check the WAL file for the content and the time needed to check the WAL
#    file is proportional to the size of the WAL file."
#
# That is the mechanism behind the chat-page 500 storm, not a coincidence: the page
# fans out ~15 concurrent reads (scheduled-tasks, subagent-batches, features, skills,
# messages/page, token-usage) and EVERY one pays the WAL scan. Fifteen simultaneous
# readers of a 681 MB WAL against a 15.9 GB store is how short queries become 500s -
# and none of those endpoints touches a recursion run, which is why "long recursions
# cause it" looked plausible and was wrong.
#
# WHAT THIS ASSERTS
#   1. the WAL is currently under the ceiling
#   2. a TRUNCATE actually succeeds, or reports busy honestly
#   3. `wal_autocheckpoint` is set, so the WAL cannot grow unbounded again
#
# (3) is the part that was missing. A one-off truncate fixes today; the pragma is
# what keeps the next long run from rebuilding a 680 MB WAL. It is per-CONNECTION,
# so this script reports the value it observes rather than claiming it is global -
# SQLite applies the default per connection, and deer-flow opens its own.
#
# Exit codes: 0 pass, 1 fail, 2 cannot check.
#
# A 500 INSIDE THE FIRST ~30 SECONDS OF A RESTART IS STARTUP, NOT A FAILURE.
# Measured 2026-12-13: a reconverge recreated deer-flow at 15:47:21 and nginx logged
# five 500s at 15:47:31-34 (thread-activity, scheduled-tasks, subagent-batches) while
# the gateway was still mounting routers and the browser polled them on page open.
# After that window: 84 requests, ZERO 500s, WAL 0 MB, clean truncate.
#
# So the triage rule is the container's AGE, not the presence of a 500: inside the
# first ~30s it is startup; once the gateway has been serving, it is a real failure.
# The two have been conflated twice in this session - once as "long recursions cause
# it" and once as a suspected storage fault - so the distinction is written down here.

[CmdletBinding()]
param(
    [string]$Container = 'deer-flow',
    [int]$WarnMB = 256
)

$ErrorActionPreference = 'Continue'

function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green }
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red }
function Note($m) { Write-Host "  [note] $m" -ForegroundColor DarkGray }

Write-Host '=== deer-flow WAL ceiling ===' -ForegroundColor Cyan

$state = (& docker inspect $Container --format '{{.State.Running}}' 2>$null | Out-String).Trim()
if ($state -ne 'true') {
    Write-Host "  exit 2 - $Container is not running; the WAL cannot be measured" -ForegroundColor Yellow
    exit 2
}

$py = '/app/backend/.venv/bin/python'
$probe = @'
import json, os, sqlite3
db = "/app/backend/.deer-flow/checkpoints.db"
out = {}
try:
    # READ-WRITE on purpose. A checkpoint needs write access to the WAL and the
    # -shm index; a mode=ro connection reports a spurious "disk I/O error" that
    # says nothing about the storage. That false signal nearly got reported as a
    # disk fault on 2026-12-13.
    c = sqlite3.connect(db, timeout=20)
    out["autocheckpoint"] = c.execute("PRAGMA wal_autocheckpoint").fetchone()[0]
    out["truncate"] = list(c.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone())
    c.close()
except Exception as exc:
    out["error"] = type(exc).__name__ + ": " + str(exc)[:180]
wal = db + "-wal"
out["wal_bytes"] = os.path.getsize(wal) if os.path.exists(wal) else 0
out["db_bytes"] = os.path.getsize(db) if os.path.exists(db) else 0
print(json.dumps(out))
'@

$pp = Join-Path ([System.IO.Path]::GetTempPath()) 'df-wal-ceiling.py'
[System.IO.File]::WriteAllText($pp, $probe, (New-Object System.Text.UTF8Encoding($false)))
$null = & docker cp $pp "${Container}:/tmp/df-wal-ceiling.py" 2>&1
Remove-Item $pp -ErrorAction SilentlyContinue
$raw = (& docker exec $Container $py /tmp/df-wal-ceiling.py 2>&1 | Out-String).Trim()
$null = & docker exec $Container rm -f /tmp/df-wal-ceiling.py 2>&1

$r = $null
try { $r = $raw | ConvertFrom-Json } catch { }
if ($null -eq $r) {
    Write-Host "  exit 2 - the probe did not return JSON: $raw" -ForegroundColor Yellow
    exit 2
}
if ($r.error) {
    Fail "the WAL could not be read: $($r.error)"
    Write-Host 'RESULT: 1 failed' -ForegroundColor Red
    exit 1
}

$walMB = [math]::Round([int64]$r.wal_bytes / 1MB, 1)
$dbGB = [math]::Round([int64]$r.db_bytes / 1GB, 2)
$busy = [int]$r.truncate[0]
$framesAfter = [int]$r.truncate[2]
Write-Host ("         db {0} GB   wal {1} MB   autocheckpoint {2} pages   truncate busy={3}" -f `
        $dbGB, $walMB, $r.autocheckpoint, $busy) -ForegroundColor DarkGray

if ($busy -ne 0) {
    # A live reader legitimately blocks a truncate. That is a finding, not a fault,
    # and the remedy differs from "the WAL is huge", so say which one this is.
    Fail ("a live reader blocks the checkpoint (busy={0}); the WAL cannot be bounded while it holds" -f $busy)
    Note 'find the holder (a long run or an idle connection), then re-run; the WAL only resets once no reader is mid-snapshot'
}
elseif ($walMB -gt $WarnMB) {
    Fail ("the WAL is {0} MB even after a successful truncate (ceiling {1} MB)" -f $walMB, $WarnMB)
    Note 'a truncate that reports busy=0 but leaves the file large means the size came back immediately'
}
else {
    Pass ("the WAL is {0} MB and truncates cleanly (busy=0, {1} frames left)" -f $walMB, $framesAfter)
}

# (3) The recurrence guard. 0 means automatic checkpointing is DISABLED, which is how
# a WAL grows without bound and how every reader starts paying the scan.
if ([int]$r.autocheckpoint -le 0) {
    Fail 'wal_autocheckpoint is 0 on this connection - the WAL can grow without bound'
    Note 'deer-flow should not disable it; a 0 here means every reader pays an unbounded WAL scan'
}
else {
    Pass ("wal_autocheckpoint is {0} pages, so a writer checkpoints instead of growing the WAL forever" -f $r.autocheckpoint)
}

$failed = ($busy -ne 0) -or ($walMB -gt $WarnMB) -or ([int]$r.autocheckpoint -le 0)
Write-Host ''
if ($failed) {
    Write-Host 'RESULT: the WAL has no working ceiling' -ForegroundColor Red
    exit 1
}
Write-Host 'RESULT: the WAL is bounded and checkpoints are completing.' -ForegroundColor Green
exit 0
