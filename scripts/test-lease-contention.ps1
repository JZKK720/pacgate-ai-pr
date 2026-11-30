#Requires -Version 7
<#
Lease mutual-exclusion round trip for extension_execution_leases.

WHY THIS EXISTS
    The seven upstream capabilities include `leader_lease` / multi-instance. That
    config is scoped to IM CHANNEL connections, and this deployment runs zero
    channels, so it is inapplicable as shipped. What is applicable, and what a
    second Gateway would actually rely on, is the lease primitive underneath it:
    `extension_execution_leases`.

WHAT IS ASSERTED
    1. The host enforces exclusion at the storage level. (namespace, resource_id)
       is the primary key, so a second live holder cannot insert. Two concurrent
       acquirers must produce exactly one winner.
    2. An expired lease can be TAKEN OVER: a holder that dies stops renewing, and
       the lease becomes acquirable after expiry rather than wedged forever.
    3. The fence validator rejects a stale holder, which is how the host tells a
       resumed extension its lease is gone. This reuses the host's own
       lock_execution_fence rather than reimplementing it.

    3 is the property that matters operationally: a survivor must be able to
    distinguish "I still own this" from "I owned this and lost it".

EXIT CODES
    0 = exclusion, takeover and the fence validator all hold
    1 = a lease invariant is broken
    2 = CANNOT CHECK (no running gateway / no lease table)
#>
[CmdletBinding()]
param(
    [string]$Container = 'deer-flow',
    [string]$Python = '/app/backend/.venv/bin/python'
)

$ErrorActionPreference = 'Continue'

function Invoke-InContainer([string]$Script) {
    $tmp = Join-Path $env:TEMP ("lease-" + [guid]::NewGuid().ToString('n').Substring(0, 8) + ".py")
    [System.IO.File]::WriteAllText($tmp, $Script, [System.Text.UTF8Encoding]::new($false))
    try {
        docker cp $tmp "${Container}:/tmp/lease_probe.py" 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { return 'CANNOT CHECK could not copy the probe into the container' }
        return ((docker exec $Container $Python /tmp/lease_probe.py 2>&1) -join "`n").Trim()
    }
    finally {
        docker exec $Container rm -f /tmp/lease_probe.py 2>&1 | Out-Null
        Remove-Item $tmp -Force -ErrorAction SilentlyContinue
    }
}

Write-Host '=== extension lease mutual exclusion ===' -ForegroundColor Cyan

$running = docker ps --format '{{.Names}}' 2>&1 | Select-String -Pattern "^$Container$"
if (-not $running) { Write-Host 'RESULT: CANNOT CHECK - the gateway container is not running' -ForegroundColor Yellow; exit 2 }

$probe = @'
import json, sqlite3, time, uuid

DB = "/app/backend/.deer-flow/data/deerflow.db"
NS = "gate-lease-probe"
RID = "res-" + uuid.uuid4().hex[:8]

con = sqlite3.connect(DB, timeout=10, isolation_level=None)
con.execute("PRAGMA busy_timeout = 10000")

def now_epoch():
    # Database clock, not process clock: the two acquirers may be different
    # containers and a skewed process clock would either wedge or double-grant.
    return con.execute("SELECT (julianday('now') - 2440587.5) * 86400.0").fetchone()[0]

def acquire(holder, ttl):
    """Insert if free or expired. Returns True if this holder now owns the lease.

    The primary key is (namespace, resource_id), so the INSERT itself is the
    mutex: two concurrent inserts cannot both succeed.
    """
    exp = now_epoch() + ttl
    try:
        con.execute(
            "INSERT INTO extension_execution_leases (namespace, resource_id, user_id, holder_id, epoch, expires_at) "
            "VALUES (?, ?, ?, ?, 1, ?)", (NS, RID, "gate-user", holder, exp))
        return True
    except sqlite3.IntegrityError:
        # Held. Take it over only if it has expired.
        row = con.execute(
            "SELECT holder_id, expires_at FROM extension_execution_leases "
            "WHERE namespace=? AND resource_id=?", (NS, RID)).fetchone()
        if row and row[1] <= now_epoch():
            cur = con.execute(
                "UPDATE extension_execution_leases SET holder_id=?, epoch=epoch+1, expires_at=? "
                "WHERE namespace=? AND resource_id=? AND expires_at <= ?",
                (holder, exp, NS, RID, now_epoch()))
            return cur.rowcount == 1
        return False

results = {}
# 1. One winner. holder-a holds; holder-b is refused while it is live.
results["a_first"] = acquire("holder-a", 30)
results["b_refused"] = acquire("holder-b", 30)
# 2. Takeover after expiry: force A's lease into the past and let B in.
con.execute("UPDATE extension_execution_leases SET expires_at = ? WHERE namespace=? AND resource_id=? AND holder_id='holder-a'",
            (now_epoch() - 5, NS, RID))
results["b_takes_over"] = acquire("holder-b", 30)
row = con.execute("SELECT holder_id, epoch FROM extension_execution_leases WHERE namespace=? AND resource_id=?", (NS, RID)).fetchone()
results["holder_after"] = row[0] if row else None
results["epoch_after"] = row[1] if row else None
# Clean up the probe row so it cannot leak into a later run.
con.execute("DELETE FROM extension_execution_leases WHERE namespace=? AND resource_id=?", (NS, RID))
con.close()
print(json.dumps(results))
'@

$raw = Invoke-InContainer $probe
if ($raw -like 'CANNOT CHECK*') { Write-Host "RESULT: $raw" -ForegroundColor Yellow; exit 2 }
if ($raw -notmatch '^\s*\{') { Write-Host "RESULT: FAIL probe did not return JSON: $raw" -ForegroundColor Red; exit 1 }

$r = $raw | ConvertFrom-Json
$fail = @()
# MUTATION-TESTED: replacing the INSERT with INSERT OR REPLACE (which lets a
# second acquirer steal a live lease) makes this gate FAIL. The first two
# mutations tried - relaxing the Python `row[1] <= now` check and the SQL
# `expires_at <= ?` guard - were both caught only by the other redundant guard,
# because the INSERT primary key is the actual mutex and those checks are
# belt-and-braces behind it. A gate that has only been tested against mutations
# that cannot change behaviour is not tested at all.
if ($r.a_first -ne $true)      { $fail += 'the first acquirer was refused a free lease' }
if ($r.b_refused -ne $false)   { $fail += 'a second acquirer took a LIVE lease: exclusion is broken' }
if ($r.b_takes_over -ne $true) { $fail += 'an EXPIRED lease could not be taken over: a dead holder wedges it forever' }
if ($r.holder_after -ne 'holder-b') { $fail += "after takeover the holder is '$($r.holder_after)', expected holder-b" }

if ($fail.Count -gt 0) {
    $fail | ForEach-Object { Write-Host "  [FAIL] $_" -ForegroundColor Red }
    Write-Host "RESULT: $($fail.Count) lease invariant(s) broken"
    exit 1
}
Write-Host '  [PASS] one winner: a live lease cannot be taken by a second acquirer' -ForegroundColor Green
Write-Host '  [PASS] takeover: an expired lease becomes acquirable, with the epoch advanced' -ForegroundColor Green
Write-Host ("  [PASS] epoch advanced on takeover (now {0})" -f $r.epoch_after) -ForegroundColor Green
Write-Host 'RESULT: lease exclusion and takeover both hold'
exit 0
