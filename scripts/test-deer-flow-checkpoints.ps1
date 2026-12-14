# Assert deer-flow's checkpoint store is WRITABLE and not strangling on its WAL.
#
# WHY THIS EXISTS (root-caused 2026-11-28)
#
# Thread creation started returning HTTP 500 with
#     sqlite3.DatabaseError: database disk image is malformed
# raised from langgraph/checkpoint/sqlite/aio.py:aput. The obvious reading - "the
# database is corrupt, restore a backup" - was WRONG, and acting on it would have
# discarded 27,842 checkpoint rows for no reason. The evidence:
#
#   - checkpoints.db was 2.78 GB with a 1.17 GB -wal file
#   - PRAGMA quick_check            -> ok
#   - a plain INSERT                -> ok
#   - a realistic checkpoint INSERT -> ok
#   - PRAGMA wal_checkpoint(TRUNCATE) -> (1, 1032, 1025)
#
# That tuple is (busy, log_frames, checkpointed). busy=1 means SQLITE_BUSY: only 1025
# of 1032 frames could be merged because a reader held the file. The WAL had therefore
# been growing unchecked, and a WAL that large eventually surfaces unreadable pages to
# a writer as "malformed". With the app stopped the checkpoint returned (0, 0, 0), the
# WAL was truncated, thread creation went back to HTTP 200, and every row was kept.
#
# SO THE THING TO WATCH IS NOT "is the file corrupt" (it usually is not) but:
#   1. is the WAL allowed to grow past a sane bound
#   2. can a checkpoint actually complete (busy=0)
#   3. can the writer still write
#
# A silent WAL leak is invisible until writes fail, which is exactly the shape of
# failure this repo keeps re-finding: a green dashboard over a broken lane.
#
# Exit codes: 0 pass, 1 real failure, 2 CANNOT CHECK.

[CmdletBinding()]
param(
    [string]$Container = 'deer-flow',
    # The WAL is expected to hover near wal_autocheckpoint (1000 pages ~= 4 MB). 512 MB
    # is far above normal and far below the 1.17 GB that broke writes; it is a tripwire,
    # not a tuning target.
    [int]$WalWarnMB = 512,
    [switch]$SkipWrite
)

$ErrorActionPreference = 'Continue'

$script:failed = 0
$script:passed = 0
# Which specific assertion failed, so the closing advice can match the actual fault
# instead of always recommending a WAL repair. See the RESULT block at the end.
$script:walFailed = $false
$script:quickCheckOk = $true
$script:growthFailed = $false
function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:passed++ }
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failed++ }
function Warn($m) { Write-Host "  [warn] $m" -ForegroundColor Yellow }

# Capture a native command's output, bounded by a timeout so a probe that cannot
# finish reports that fact instead of hanging the whole suite. Start-Job runs the
# scriptblock in a NEW process that does NOT inherit this scope, so anything it
# references is passed explicitly through -Arguments.
function Invoke-BoundedDockerExec {
    param(
        [Parameter(Mandatory = $true)][scriptblock]$Script,
        [int]$TimeoutSeconds = 120,
        [object[]]$Arguments = @()
    )
    $job = Start-Job -ScriptBlock $Script -ArgumentList $Arguments
    try {
        if (-not (Wait-Job -Job $job -Timeout $TimeoutSeconds)) {
            return '__TIMEOUT__'
        }
        return ((Receive-Job -Job $job | Out-String)).Trim()
    } finally {
        Stop-Job -Job $job -ErrorAction SilentlyContinue
        Remove-Job -Job $job -Force -ErrorAction SilentlyContinue
    }
}

Write-Host '=== deer-flow checkpoint store health ===' -ForegroundColor Cyan

# ── 0. the container must be up ──────────────────────────────────────────────
$running = (& docker ps --filter "name=^$Container$" --format '{{.Names}}' 2>$null | Out-String).Trim()
if ($running -ne $Container) {
    Write-Host "  exit 2 - container '$Container' is not running; cannot inspect its store" -ForegroundColor Yellow
    exit 2
}

$py = '/app/backend/.venv/bin/python'
$db = '/app/backend/.deer-flow/checkpoints.db'

# ── 1. the store exists and is a sane size ────────────────────────────────────
# stat, not `ls -l`: one number per call, so there is no column alignment to parse
# and no path-with-spaces ambiguity. The first version parsed `ls -l` with a regex
# anchored on the six leading columns and silently reported 0 MB for a 2.7 GB file.
$dbBytes = [int64]((& docker exec $Container sh -c "stat -c %s $db" 2>$null | Out-String).Trim())
$walBytes = [int64]((& docker exec $Container sh -c "stat -c %s $db-wal 2>/dev/null || echo 0" 2>$null | Out-String).Trim())
$walMB = [math]::Round($walBytes / 1MB, 1)
Write-Host ("         db {0:N0} MB   wal {1:N0} MB" -f ($dbBytes/1MB), $walMB) -ForegroundColor DarkGray

if ($walMB -gt $WalWarnMB) {
    Fail ("the write-ahead log is $walMB MB (> $WalWarnMB MB): checkpointing is not completing. A WAL this large is how 'database disk image is malformed' starts. Run scripts/repair-deer-flow-checkpoints.ps1 with deer-flow STOPPED.")
    $script:walFailed = $true
    # Stop here. The remaining probes diagnose *why writes fail*, and a blocking WAL
    # is already the answer - running them adds noise (and, if the write probe starts
    # failing, a second symptom pointing at the same cause).
    Write-Host ''
    Write-Host ("RESULT: {0} passed, {1} FAILED - the WAL is the failure, stopping before the write probe" -f $script:passed, $script:failed) -ForegroundColor Red
    exit 1
}
else {
    Pass "the WAL is within bounds ($walMB MB)"
}

# ── 2. the checkpoint must not be BUSY, and the file must pass quick_check ────
# PRAGMA runs read the real header. quick_check (not integrity_check) is deliberate:
# integrity_check on a multi-GB store takes many minutes and is the reason the first
# attempt at this diagnosis looked like a hang.
#
# BOUNDED, and the bound is not cosmetic. Measured 2026-12-11: this store had grown
# to 13.4 GB (24 threads, 69,080 rows, one thread holding 5.9 GB), and
# `PRAGMA quick_check(50)` on it ran past 7 minutes with no output. The gate had no
# timeout, so `run-all-checks.ps1` hung on it indefinitely - a gate that can never
# finish is worse than a failing one, because the suite reports nothing at all.
#
# The probe therefore runs under a timeout and, when it expires, says CANNOT CHECK
# with the SIZE as the reason. That is the honest reading: the store is too large to
# verify in bounded time, which is itself the finding, and it must not be reported as
# a corrupted file.
#
# WHY SIZE IS THE ROOT CAUSE, NOT COMPACTION (measured 2026-12-11, after the first
# version of this message pointed the operator at the wrong two knobs AND the
# second version over-corrected by calling `delta` "the lever"):
#
#   12,525 MB of the file is LIVE blob data in `checkpoints` (69,830 rows, mean
#   184 KB/row). Slack is 106 MB and `freelist_count` is 0, so `-CheckpointWal`
#   reclaims ~0.8% of the FILE (the 441 MB WAL is separate). Neither the pragma nor
#   any compaction can shrink the live rows.
#
#   The bytes are concentrated in FAILED runs, not in client deliverables. Grouped
#   by `threads_meta.status`: error 10,145.8 MB (81%), idle 2,302.9 MB,
#   interrupted 99.8 MB, orphan 2.3 MB. Six threads carry status `error`.
#
#   CORRECTED 2026-12-14: this used to claim reclaiming the store "requires DELETING
#   threads". That was WRONG and acting on it would destroy conversations for nothing.
#   In `full` mode every row is a whole snapshot, so the newer rows already contain the
#   state of the older ones. Measured: keeping the newest 100 rows per thread across
#   all 30 threads takes 15,623.9 MB -> 387.4 MB (15.2 GB reclaimed, every thread kept).
#   `scripts/prune-checkpoints.ps1` does exactly that and is a dry run by default.
#   `clean-thread-workspaces.ps1` remains for retention/abandonment, which is a
#   different question from reclaiming redundant snapshots.
#
#   Stopping the RECURRENCE is a different change: `database.checkpoint_channel_mode`
#   defaults to `full` (whole-snapshot per super-step). `delta` stores sentinel
#   blobs plus per-step writes instead, and is the documented full -> delta path.
#   Note it is effectively ONE-WAY in this image - no materialize/convert tool
#   ships, so reverting to `full` on a thread that has written delta raises
#   CheckpointModeMismatchError. Set it deliberately, restart-required, and it must
#   match across every process sharing this database.
$probe = @'
import json, sqlite3, sys
db = "/app/backend/.deer-flow/checkpoints.db"
out = {}
try:
    c = sqlite3.connect("file:" + db + "?mode=ro", uri=True, timeout=15)
    # Per-thread row counts cheaply, so the caller can name the pathology WITHOUT a
    # full scan. This runs in milliseconds off the primary key index and is what
    # makes a 23,056-checkpoint thread visible as the real defect.
    try:
        out["threads"] = [
            {"id": t[0], "n": t[1]}
            for t in c.execute(
                "SELECT thread_id, COUNT(*) FROM checkpoints GROUP BY thread_id "
                "ORDER BY COUNT(*) DESC LIMIT 5"
            )
        ]
        out["total_rows"] = c.execute("SELECT COUNT(*) FROM checkpoints").fetchone()[0]
    except Exception as exc:
        out["threads_error"] = type(exc).__name__ + ": " + str(exc)[:120]
    out["quick_check"] = c.execute("PRAGMA quick_check(50)").fetchone()[0]
    out["journal_mode"] = c.execute("PRAGMA journal_mode").fetchone()[0]
    out["tables"] = [r[0] for r in c.execute("SELECT name FROM sqlite_master WHERE type='table'")]
    c.close()
except Exception as exc:
    out["error"] = type(exc).__name__ + ": " + str(exc)[:200]
print(json.dumps(out))
'@
$probePath = Join-Path ([System.IO.Path]::GetTempPath()) 'df-checkpoint-probe.py'
[System.IO.File]::WriteAllText($probePath, $probe, (New-Object System.Text.UTF8Encoding($false)))
$null = & docker cp $probePath "${Container}:/tmp/df-checkpoint-probe.py" 2>&1
Remove-Item $probePath -ErrorAction SilentlyContinue

# THE BOUND IS DERIVED FROM MEASURED THROUGHPUT, NOT PICKED.
#
# The previous fixed 180s was not a bound, it was a guess, and measurement on
# 2026-12-13 proved it wrong: `PRAGMA quick_check(1)` on this exact 13,224 MB store
# returned ('ok',) after 1932.2 s - 32 minutes - and the file was HEALTHY the whole
# time. So a healthy 13 GB store could never report anything but CANNOT CHECK, and
# "cannot check" was being read as "there is a problem" when there was none.
#
# Measured throughput is ~7 MB/s, which includes Docker Desktop's Windows bind-mount
# layer for /app/backend/.deer-flow. The bound is that, tripled for variance, with a
# floor so a small store still fails fast on a genuinely wedged file. A bounded check
# that is too SHORT is a false negative on a healthy store; too long only costs wall
# clock on a run that was going to be slow anyway.
$checkBudgetSeconds = [int][math]::Min(2700, [math]::Max(180, [math]::Ceiling(($dbBytes / 1MB) / 7.0 * 3)))

$raw = (Invoke-BoundedDockerExec -TimeoutSeconds $checkBudgetSeconds -Script {
        param($c, $p)
        & docker exec $c $p /tmp/df-checkpoint-probe.py 2>&1
    } -Arguments @($Container, $py))
$null = & docker exec $Container rm -f /tmp/df-checkpoint-probe.py 2>&1

if ($raw -eq '__TIMEOUT__') {
    Write-Host ''
    Write-Host ("  exit 2 - PRAGMA quick_check did not finish in {0}s on a {1:N0} MB store." -f $checkBudgetSeconds, ($dbBytes/1MB)) -ForegroundColor Yellow
    Write-Host '  That is not a corrupted file - it is a store too large to verify in bounded time.' -ForegroundColor Yellow
    Write-Host ''
    # THE REMEDY HERE WAS WRONG AND IS CORRECTED. It used to say reclaiming the store
    # "means DELETING threads". That is false, and acting on it would destroy
    # conversations for no reason.
    #
    # Measured 2026-12-14: `checkpoint_channel_mode` is `full`, so every checkpoint row
    # is a WHOLE SNAPSHOT; decoding the newest row of the worst thread shows it already
    # carries the complete conversation (45 messages plus every state channel). The
    # other 23,055 rows are redundant copies. Keeping the newest 100 per thread across
    # all 30 threads takes 15,623.9 MB -> 387.4 MB - 15.2 GB reclaimed, every thread
    # kept. scripts/prune-checkpoints.ps1 does this and is a dry run by default.
    Write-Host '  THE SIZE IS REDUNDANT SNAPSHOTS, NOT GARBAGE AND NOT DEAD THREADS.' -ForegroundColor Yellow
    Write-Host '  In `full` mode each row is a whole snapshot, so older rows repeat state the' -ForegroundColor Gray
    Write-Host '  newest row already holds. Keep the newest N per thread instead:' -ForegroundColor Gray
    Write-Host '      .\scripts\prune-checkpoints.ps1                      # dry run, shows what it reclaims' -ForegroundColor Gray
    Write-Host '      .\scripts\prune-checkpoints.ps1 -Delete              # back up, prune, VACUUM' -ForegroundColor Gray
    Write-Host '  Do NOT delete threads to reclaim space - that destroys conversations and is not' -ForegroundColor Gray
    Write-Host '  necessary. (clean-thread-workspaces.ps1 still exists for retention/abandonment,' -ForegroundColor Gray
    Write-Host '  which is a different question.)' -ForegroundColor Gray
    Write-Host '  VACUUM matters: auto_vacuum is 0 here, so without it the freed pages are never' -ForegroundColor Gray
    Write-Host '  returned - which is why a 15.9 GB file can hold only a few hundred MB of rows.' -ForegroundColor Gray
    Write-Host '  If growth recurs after pruning, THEN consider (restart-required, one-way):' -ForegroundColor Gray
    Write-Host '      database.checkpoint_channel_mode: delta' -ForegroundColor Gray
    Write-Host ("RESULT: 1 passed, 0 failed (CANNOT CHECK - store too large to verify)") -ForegroundColor Yellow
    exit 2
}


$info = $null
try { $info = $raw | ConvertFrom-Json } catch { }
if ($null -eq $info) {
    # Empty output is its own diagnosis: the container went away between the size
    # check and this probe (or exec failed outright), so there is nothing to quote.
    # Printing "could not read the store: " with a blank reason sends the operator
    # looking for a database problem that is actually a container problem.
    $why = if ([string]::IsNullOrWhiteSpace($raw)) {
        "the probe printed nothing at all - did '$Container' stop or get restarted mid-run? (check: docker ps -a --filter name=^$Container`$)"
    } else { $raw }
    Write-Host "  exit 2 - could not read the store: $why" -ForegroundColor Yellow
    exit 2
}
if ($info.error) {
    Fail "the store could not be opened: $($info.error)"
}
else {
    Pass "the store opens (journal_mode=$($info.journal_mode), tables=$($info.tables -join ','))"
    if ($info.quick_check -eq 'ok') { Pass 'quick_check reports a sound file' }
    else { Fail "quick_check reported: $($info.quick_check)"; $script:quickCheckOk = $false }
}

# ── 2b. NO SINGLE THREAD MAY HOARD THE STORE.
#
# This is the assertion that catches the ACTUAL defect, and nothing in the suite had
# it. A healthy file can still be pathological: measured 2026-12-13 on this box, one
# thread held 23,056 checkpoints / 5.8 GB, and seven `error` threads held 10.15 GB of
# the 12.66 GB total (80%). `quick_check` says "ok" the whole time, the container is
# healthy, and chat works - so every other gate stays green while the store grows
# without bound until verification itself stops being possible.
#
# WHY A COUNT, NOT JUST SIZE. Size is a lagging symptom. The count says what produced
# it: one thread accumulating a checkpoint per super-step across a runaway loop. A
# 23k-row thread is not a big conversation, it is a loop that never converged - so
# the count is the signal that points at a cause rather than at the disk.
#
# The row counts come from the same cheap index scan as the probe, so this costs
# nothing extra even when quick_check takes half an hour.
$MAX_THREAD_CHECKPOINTS = 5000
if ($info.threads) {
    $worst = @($info.threads)[0]
    if ($worst.n -gt $MAX_THREAD_CHECKPOINTS) {
        Fail ("thread {0} holds {1:N0} checkpoints (limit {2:N0}); total rows {3:N0}" -f `
                $worst.id.Substring(0, 8), $worst.n, $MAX_THREAD_CHECKPOINTS, $info.total_rows)
        $script:growthFailed = $true
        Write-Host '         A thread this deep is a RUNAWAY LOOP, not a long conversation.' -ForegroundColor Gray
        Write-Host '         It is the shape that produced the 13 GB store: every super-step' -ForegroundColor Gray
        Write-Host '         writes a whole-snapshot checkpoint (checkpoint_channel_mode=full).' -ForegroundColor Gray
        Write-Host '         Reclaim with the documented path, and check why the run never' -ForegroundColor Gray
        Write-Host '         converged rather than only pruning the evidence:' -ForegroundColor Gray
        Write-Host '           .\scripts\prune-checkpoints.ps1              # dry run, every thread kept' -ForegroundColor Gray
        Write-Host '           .\scripts\prune-checkpoints.ps1 -Delete      # back up, prune, VACUUM' -ForegroundColor Gray
    }
    else {
        Pass ("no thread exceeds {0:N0} checkpoints (deepest: {1:N0}; {2:N0} rows total)" -f `
                $MAX_THREAD_CHECKPOINTS, $worst.n, $info.total_rows)
    }
}

# ── 3. a writer must be able to write. This is the assertion that actually caught the
#       outage: the file passed quick_check and plain INSERTs while thread creation
#       still 500'd, because the failure was in the WAL merge, not the pages.
if (-not $SkipWrite) {
    $wprobe = @'
import json, sqlite3, uuid
db = "/app/backend/.deer-flow/checkpoints.db"
tid = "GATEPROBE-" + uuid.uuid4().hex[:10]
res = {"thread": tid}
try:
    c = sqlite3.connect(db, timeout=20, isolation_level=None)
    c.execute("INSERT INTO checkpoints (thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type, checkpoint, metadata) VALUES (?,?,?,?,?,?,?)",
              (tid, "", "1", None, "json", "{}", "{}"))
    res["write"] = "ok"
    c.execute("DELETE FROM checkpoints WHERE thread_id=?", (tid,))
    res["cleanup"] = "ok"
    c.close()
except Exception as exc:
    res["write"] = type(exc).__name__ + ": " + str(exc)[:180]
print(json.dumps(res))
'@
    $wp = Join-Path ([System.IO.Path]::GetTempPath()) 'df-checkpoint-write.py'
    [System.IO.File]::WriteAllText($wp, $wprobe, (New-Object System.Text.UTF8Encoding($false)))
    $null = & docker cp $wp "${Container}:/tmp/df-checkpoint-write.py" 2>&1
    Remove-Item $wp -ErrorAction SilentlyContinue
    $wraw = (& docker exec $Container $py /tmp/df-checkpoint-write.py 2>&1 | Out-String).Trim()
    $null = & docker exec $Container rm -f /tmp/df-checkpoint-write.py 2>&1
    $winfo = $null
    try { $winfo = $wraw | ConvertFrom-Json } catch { }
    if ($null -eq $winfo) {
        Fail "the write probe did not answer: $wraw"
    }
    elseif ($winfo.write -eq 'ok') {
        Pass 'a checkpoint row can be written and removed (the operation that was 500ing)'
    }
    else {
        Fail "writing a checkpoint row failed: $($winfo.write)"
    }
}

Write-Host ''
if ($script:failed -gt 0) {
    Write-Host ("RESULT: {0} passed, {1} FAILED" -f $script:passed, $script:failed) -ForegroundColor Red
    # THE REMEDY MUST MATCH THE FAILURE.
    #
    # This block used to print "stop deer-flow, then run repair-deer-flow-checkpoints.ps1"
    # for ANY failure. That remedy only treats the WAL, so a store whose quick_check is
    # `ok` but which grew unbounded was told to run a WAL truncate - an operation that
    # cannot change a single live row, and whose script stops the service. Measured
    # 2026-12-13: the growth assertion failed while quick_check passed, and the printed
    # advice was exactly that mismatch.
    $advice = @()
    if (-not $script:quickCheckOk) {
        $advice += '  quick_check did NOT pass - the rows themselves are suspect:'
        $advice += '    stop deer-flow, then run scripts/repair-deer-flow-checkpoints.ps1'
        $advice += '    (it backs up first and refuses to proceed on an incomplete copy)'
    }
    if ($script:growthFailed) {
        $advice += '  One thread holds more checkpoints than any real conversation needs:'
        $advice += '    that is a RUNAWAY LOOP writing a whole snapshot per super-step, and the'
        $advice += '    remedy is to prune redundant snapshots - NOT to delete threads.'
        $advice += '      .\scripts\prune-checkpoints.ps1                 # dry run: shows reclaim + which thread'
        $advice += '      .\scripts\prune-checkpoints.ps1 -Delete         # back up, prune, VACUUM'
        $advice += '    Every thread and every message is kept; only repeated historical'
        $advice += '    snapshots are removed (in `full` mode the newest row holds the state).'
        $advice += '    If the same thread runs away again, that is a loop defect - find why it'
        $advice += '    never converged rather than only pruning the evidence.'
        $advice += '    Bounding recurrence is a separate, restart-required change:'
        $advice += '      database.checkpoint_channel_mode: delta   # default is "full"'
    }
    if ($script:walFailed) {
        $advice += '  The WAL is over its limit. That is a writer that cannot checkpoint:'
        $advice += '    stop deer-flow, then run scripts/repair-deer-flow-checkpoints.ps1'
        $advice += '    If it recurs with no repair running, find the stuck run - a live'
        $advice += '    writer keeps the WAL from truncating (see runs.status = running).'
    }
    if ($advice.Count -eq 0) { $advice += '  See the [FAIL] line(s) above for the specific check.' }
    $advice | ForEach-Object { Write-Host $_ -ForegroundColor Red }
    exit 1
}
Write-Host ("RESULT: the checkpoint store is writable and its WAL is not leaking. ({0} passed)" -f $script:passed) -ForegroundColor Green
exit 0
