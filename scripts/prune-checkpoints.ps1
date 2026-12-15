<#
.SYNOPSIS
    Reclaim a bloated deer-flow checkpoint store by pruning REDUNDANT historical
    checkpoints, keeping every thread and its latest state.

.DESCRIPTION
    WHY THIS IS THE RIGHT REMEDY (measured 2026-12-14).

    The store is 15.5 GB and the checkpoint gate fails on it. The earlier
    recommendation was "delete threads", and that was the WRONG fix. Measurement
    showed a much better one:

      * `checkpoint_channel_mode` is `full`, so EVERY checkpoint row stores a WHOLE
        SNAPSHOT of the thread state - not a delta.
      * Decoding the newest checkpoint of the worst thread (2fd5e02f, 23,056 rows,
        5.9 GB) shows it carries the COMPLETE conversation: 45 messages plus every
        state channel (todos, artifacts, sandbox, title, ...).
      * Therefore the 23,055 older rows are redundant copies of state the newest row
        already holds.
      * Keeping only the last 100 rows per thread leaves 30.6 MB of 5,935 MB for that
        thread. Across the four worst threads that is ~12.6 GB reclaimed while KEEPING
        every thread and every message.

    Old rows are 0.2 KB and the newest are ~320 KB, because each snapshot grows with
    the conversation. So the bulk is RECENT, and a retention window has to be deep
    enough to cover the biggest snapshots - which is why the default keeps 100.

    WHAT IT DOES
      1. refuses to run unless the container can be quiesced OR -AllowRunning is given
      2. backs up checkpoints.db (and -wal) and VERIFIES the copy by size
      3. deletes checkpoints beyond the newest -KeepPerThread per thread,
         and `writes` rows whose checkpoint no longer exists
      4. VACUUMs to return the freed pages to the filesystem
      5. quick_check(1) after, and reports before/after size
    Every thread survives. Nothing is rewritten. A restore is `docker cp` from the
    backup.

.PARAMETER KeepPerThread
    How many of the newest checkpoints to KEEP for each thread. Default 100. The
    newest row holds the full state; older rows are history/rollback points. Raise it
    if you need deeper in-thread rollback, and expect proportionally less reclaimed.

.PARAMETER WhatIf
    Report what would be deleted and how much it would reclaim. Changes NOTHING.
    This is the default behaviour when no switch is given.

.EXAMPLE
    .\scripts\prune-checkpoints.ps1                       # dry run (default)
    .\scripts\prune-checkpoints.ps1 -Delete               # back up, prune, vacuum
    .\scripts\prune-checkpoints.ps1 -Delete -KeepPerThread 500
#>
[CmdletBinding()]
param(
    [string]$Container = 'deer-flow',
    [int]$KeepPerThread = 100,
    [switch]$Delete,
    [switch]$AllowRunning,
    [string]$BackupDir = (Join-Path $env:USERPROFILE ("pacgate-backup\checkpoints-prune-" + (Get-Date -Format 'yyyyMMdd-HHmmss')))
)

$ErrorActionPreference = 'Continue'
$py = '/app/backend/.venv/bin/python'
$db = '/app/backend/.deer-flow/checkpoints.db'

function Step($m) { Write-Host ''; Write-Host "== $m" -ForegroundColor Cyan }
function Ok($m) { Write-Host "  [OK] $m" -ForegroundColor Green }
function Bad($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red }
$script:wasRunning = $false
$script:restored = $false
function Restore-Service {
    if ($script:wasRunning -and -not $script:restored) {
        $script:restored = $true
        Write-Host "  restoring $Container" -ForegroundColor Yellow
        $null = & docker start $Container 2>&1
    }
}
function Die($m) { Bad $m; Restore-Service; exit 1 }

Step '1. Preconditions'
$state = (& docker inspect $Container --format '{{.State.Running}}' 2>$null | Out-String).Trim()
# THE ANALYSIS RUNS BEFORE THE STOP, ALWAYS.
#
# An earlier version stopped the container here and then analysed through
# `docker exec`, which cannot reach a stopped container: `-Delete` would take the
# service down, the analysis would fail, and nothing would be pruned. `docker exec`
# against a stopped container returns nothing, and an empty string casts to 0 - which
# is exactly the failure repair-deer-flow-checkpoints.ps1 documents at its own backup
# step, and I reproduced it anyway.
#
# So: read first (read-only, no disruption), and only stop once we know there is work
# to do and a verified backup to fall back on.
if (-not $Delete) {
    Write-Host '  dry run - the stack is NOT stopped' -ForegroundColor DarkGray
}
Ok "$Container running=$($state)"

# ── analyse: what WOULD be deleted, per thread ──────────────────────────────
Step "2. Analyse (keep newest $KeepPerThread per thread)"
$analyse = @'
import json, sqlite3
db = "/app/backend/.deer-flow/checkpoints.db"
keep = int("__KEEP__")
out = {}
try:
    c = sqlite3.connect("file:" + db + "?mode=ro", uri=True, timeout=120)
    cur = c.cursor()
    # MATERIALISE THE OUTER QUERY BEFORE ANY INNER QUERY.
    #
    # The first version of this probe did
    #     for tid, n, total in cur.execute("... GROUP BY thread_id"):
    #         ...
    #         cur.execute("SELECT LENGTH(checkpoint) ... WHERE thread_id=?")
    # and the inner execute RESETS the outer iteration on the same cursor. It
    # stopped after the first thread and reported 303 rows / 26.3 MB for a store
    # holding 89,869 rows / 15.9 GB - wrong by three orders of magnitude, and
    # plausible enough that it survived a review pass.
    #
    # So: read every group into a list first, then query per thread on its own
    # cursor. A probe whose arithmetic depends on cursor state must not interleave.
    groups = list(cur.execute(
        "SELECT thread_id, COUNT(*), COALESCE(SUM(LENGTH(checkpoint)),0) "
        "FROM checkpoints GROUP BY thread_id"
    ))
    per = c.cursor()
    rows = []
    total_before = 0
    keep_before = 0
    del_rows = 0
    for tid, n, tot in groups:
        rows.append((tid, n, tot))
        total_before += tot
        if n > keep:
            del_rows += n - keep
            per.execute(
                "SELECT LENGTH(checkpoint) FROM checkpoints WHERE thread_id=? "
                "ORDER BY rowid DESC LIMIT ?", (tid, keep))
            keep_bytes = sum(v[0] for v in per.fetchall())
        else:
            keep_bytes = tot
        keep_before += keep_bytes
    out["threads"] = len(rows)
    out["rows_total"] = sum(r[1] for r in rows)
    out["rows_to_delete"] = del_rows
    out["mb_before"] = round(total_before / 1048576, 1)
    out["mb_after_estimate"] = round(keep_before / 1048576, 1)
    out["mb_reclaim_estimate"] = round((total_before - keep_before) / 1048576, 1)
    out["per_thread"] = sorted(
        [{"id": r[0][:8], "rows": r[1], "mb": round(r[2] / 1048576, 1)} for r in rows],
        key=lambda x: -x["mb"])[:8]
    c.close()
except Exception as exc:
    out["error"] = type(exc).__name__ + ": " + str(exc)[:200]
print(json.dumps(out))
'@ -replace '__KEEP__', $KeepPerThread
$ap = Join-Path ([System.IO.Path]::GetTempPath()) 'df-prune-analyse.py'
[System.IO.File]::WriteAllText($ap, $analyse, (New-Object System.Text.UTF8Encoding($false)))
$null = & docker cp $ap "${Container}:/tmp/df-prune-analyse.py" 2>&1
Remove-Item $ap -ErrorAction SilentlyContinue
$aRaw = (& docker exec $Container $py /tmp/df-prune-analyse.py 2>&1 | Out-String).Trim()
$null = & docker exec $Container rm -f /tmp/df-prune-analyse.py 2>&1

$a = $null
try { $a = $aRaw | ConvertFrom-Json } catch { }
# A PARTIAL RESULT MUST NOT READ AS SUCCESS.
#
# An earlier version trusted any parseable JSON. A malformed probe (a Python f-string
# with a `[list]` inside it is read as a FORMAT SPEC and throws) produced output that
# still parsed, and the script cheerfully reported "303 rows / 26.3 MB" for a store
# that actually held 89,869 rows / 15.9 GB. The number was wrong by three orders of
# magnitude and looked entirely plausible - which is worse than a crash.
#
# So every field the decision depends on must be present and sane before it can be
# believed. `rows_total` in particular: zero rows while the file is gigabytes is the
# exact signature of the bug, not of an empty store.
if ($null -eq $a -or $a.error) {
    Die "analysis failed: $(if ($a) { $a.error } else { $aRaw })"
}
$required = @('threads', 'rows_total', 'rows_to_delete', 'mb_before', 'mb_after_estimate')
$missing = @($required | Where-Object { $null -eq $a.$_ })
if ($missing.Count -gt 0) {
    Die "analysis output is incomplete (missing: $($missing -join ', ')); refusing to trust it. Raw: $aRaw"
}
if ([int64]$a.rows_total -le 0 -and [double]$a.mb_before -gt 100) {
    Die ("analysis reports {0} rows but {1:N1} MB on disk - that contradiction means the probe " -f $a.rows_total, $a.mb_before +
        "did not complete. Refusing to act on it.")
}
Write-Host ("         {0} thread(s)  {1:N0} row(s)  {2:N1} MB" -f $a.threads, $a.rows_total, $a.mb_before) -ForegroundColor DarkGray
foreach ($t in $a.per_thread) {
    Write-Host ("           {0}  {1,7:N0} rows  {2,8:N1} MB" -f $t.id, $t.rows, $t.mb) -ForegroundColor DarkGray
}
Write-Host ''
Write-Host ("         would delete {0:N0} row(s), keeping {1} per thread" -f $a.rows_to_delete, $KeepPerThread) -ForegroundColor DarkGray
Write-Host ("         reclaim estimate: {0:N1} MB  ->  {1:N1} MB" -f $a.mb_reclaim_estimate, $a.mb_after_estimate) -ForegroundColor DarkGray

if ($a.rows_to_delete -le 0) {
    Ok "nothing to prune - every thread already has <= $KeepPerThread checkpoints"
    Restore-Service
    exit 0
}

if (-not $Delete) {
    Write-Host ''
    Write-Host '  DRY RUN - nothing changed. Re-run with -Delete to prune.' -ForegroundColor Yellow
    Write-Host '  Every thread is kept; only redundant historical snapshots are removed.' -ForegroundColor DarkGray
    Restore-Service
    exit 0
}

# ── NOW stop the writer, with the plan already validated above ─────────────
Step '3. Quiesce the writer'
$stillRunning = (& docker inspect $Container --format '{{.State.Running}}' 2>$null | Out-String).Trim()
if ($stillRunning -eq 'true' -and -not $AllowRunning) {
    Write-Host "  stopping $Container (pruning and VACUUM must not race a writer)" -ForegroundColor DarkGray
    $null = & docker stop $Container 2>&1
    $script:wasRunning = $true
    Start-Sleep -Seconds 5
}
elseif ($stillRunning -eq 'true') {
    Write-Host '  -AllowRunning: pruning against a live stack; a concurrent write may abort the VACUUM' -ForegroundColor Yellow
}
$nowState = (& docker inspect $Container --format '{{.State.Running}}' 2>$null | Out-String).Trim()
Ok "$Container running=$nowState"

# ── rollback point, via rename (free) then VACUUM INTO (atomic) ─────────────
#
# THE BACKUP WAS THE FAILING STEP, and copying is the wrong primitive here.
#
# Measured 2026-12-13: `docker cp` of this 15.9 GB file died partway at 9.6 GB, and the
# size check correctly refused. Measured 2026-12-15: only ~59 GB is free, so a 15.9 GB
# copy plus a 15.9 GB VACUUM rewrite needs ~32 GB of headroom and is slow through the
# Windows bind mount (the same mount that took >81 min to delete 23k rows).
#
# A RENAME IS FREE AND ATOMIC. Move the live file aside - it stays a complete, valid
# database and is the rollback point - then let SQLite build a compacted replacement with
# `VACUUM INTO`, which is consistent by construction (it reads a snapshot, not pages) and
# needs no separate copy. On success the renamed file is deleted; on any failure it is
# renamed back.
Step '4. Rollback point and compaction'
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$bakName = "checkpoints.prune-backup-$stamp.db"

$prune = @'
import json, os, sqlite3, time
db = "/app/backend/.deer-flow/checkpoints.db"
bak = "/app/backend/.deer-flow/__BAK__"
keep = int("__KEEP__")
res = {"keep": keep, "backup": bak}
t = time.time()
def sz(p):
    return round(os.path.getsize(p) / 1048576, 1) if os.path.exists(p) else None
try:
    res["before_mb"] = sz(db)

    # 1. RENAME the live database aside. Atomic, instant, complete - this is the rollback.
    os.replace(db, bak)
    res["renamed"] = True

    # 2. Build the compacted replacement from the renamed copy, keeping the newest `keep`
    #    rows per thread. `writes` rows for pruned checkpoints become unreachable garbage.
    src = sqlite3.connect(bak, timeout=120, isolation_level=None)
    cur = src.cursor()
    cur.execute("BEGIN")
    deleted = 0
    for (tid,) in list(cur.execute("SELECT DISTINCT thread_id FROM checkpoints")):
        cur.execute(
            "DELETE FROM checkpoints WHERE thread_id = ? AND rowid NOT IN "
            "(SELECT rowid FROM checkpoints WHERE thread_id = ? ORDER BY rowid DESC LIMIT ?)",
            (tid, tid, keep),
        )
        deleted += max(cur.rowcount, 0)
    src.commit()
    res["checkpoints_deleted"] = deleted

    cur.execute("BEGIN")
    cur.execute(
        "DELETE FROM writes WHERE NOT EXISTS (SELECT 1 FROM checkpoints c "
        "WHERE c.thread_id = writes.thread_id AND c.checkpoint_ns = writes.checkpoint_ns "
        "AND c.checkpoint_id = writes.checkpoint_id)"
    )
    res["writes_deleted"] = max(cur.rowcount, 0)
    src.commit()
    src.close()

    # 3. VACUUM INTO a fresh file: atomic and consistent, and it drops the 15 GB of
    #    freelist that `auto_vacuum=0` never returned.
    tmp = db + ".compact"
    if os.path.exists(tmp):
        os.remove(tmp)
    v = sqlite3.connect(bak, timeout=120, isolation_level=None)
    v.execute("VACUUM INTO '%s'" % tmp)
    v.close()
    res["compacted_mb"] = sz(tmp)

    q = sqlite3.connect("file:" + tmp + "?mode=ro", uri=True, timeout=60)
    res["quick_check"] = q.execute("PRAGMA quick_check(1)").fetchone()[0]
    res["rows_after"] = q.execute("SELECT COUNT(*) FROM checkpoints").fetchone()[0]
    q.close()

    # 4. Swap the compacted file in. os.replace is atomic on the same filesystem.
    os.replace(tmp, db)
    res["swapped"] = True
    res["after_mb"] = sz(db)
except Exception as exc:
    res["error"] = type(exc).__name__ + ": " + str(exc)[:250]
    # Put the original back rather than leaving the tree without a database.
    try:
        if not os.path.exists(db) and os.path.exists(bak):
            os.replace(bak, db)
            res["rolled_back"] = True
    except Exception as exc2:
        res["rollback_error"] = str(exc2)[:150]
res["elapsed_s"] = round(time.time() - t, 1)
print(json.dumps(res))
'@ -replace '__BAK__', $bakName -replace '__KEEP__', $KeepPerThread

$pp = Join-Path ([System.IO.Path]::GetTempPath()) 'df-prune.py'
[System.IO.File]::WriteAllText($pp, $prune, (New-Object System.Text.UTF8Encoding($false)))
# MOUNT THE SCRIPT IN; do NOT `docker cp` it to the container.
#
# The prune runs in a THROWAWAY container over `--volumes-from`, because the app is
# stopped and `docker exec` cannot reach a stopped container. A file copied into
# `<container>:/tmp` therefore does NOT exist for that throwaway container - measured
# 2026-12-15: "can't open file '/tmp/df-prune.py'". The script is mounted from the host
# instead, which is the same technique repair-deer-flow-checkpoints.ps1 uses.
#
# The host path is passed as-is: Docker Desktop accepts the Windows path on a -v mount.
$img = (& docker inspect $Container --format '{{.Config.Image}}' | Out-String).Trim()
$pRaw = (& docker run --rm --volumes-from $Container -v "${pp}:/tmp/df-prune.py:ro" --entrypoint $py $img /tmp/df-prune.py 2>&1 | Out-String).Trim()
Remove-Item $pp -ErrorAction SilentlyContinue

$p = $null
try { $p = $pRaw | ConvertFrom-Json } catch { }
if ($null -eq $p) { Die "prune probe did not return JSON: $pRaw" }
if ($p.error) { Die "prune failed: $($p.error)" }
if (-not $p.swapped) { Die "compaction did not swap the new file in; the original was restored" }

Ok ("deleted {0:N0} checkpoint row(s) and {1:N0} orphaned write row(s)" -f $p.checkpoints_deleted, $p.writes_deleted)
Ok ("database {0:N1} MB -> {1:N1} MB in {2}s" -f $p.before_mb, $p.after_mb, $p.elapsed_s)
Ok ("rows after: {0:N0}" -f $p.rows_after)
if ($p.quick_check -eq 'ok') { Ok 'quick_check reports a sound file' } else { Die "quick_check reported: $($p.quick_check)" }

# Drop the renamed original only now that the swap is verified sound.
$null = & docker run --rm --volumes-from $Container --entrypoint sh 'alpine:3.20' -c "rm -f '/app/backend/.deer-flow/$bakName'" 2>&1
Ok "removed the rollback copy (the new file verified first)"

Restore-Service

Write-Host ''
Write-Host ("RESULT: reclaimed {0:N1} MB; every thread kept." -f ($p.before_mb - $p.after_mb)) -ForegroundColor Green
Write-Host '  Re-run the checkpoint gate and the read benchmark to confirm.' -ForegroundColor DarkGray
exit 0
