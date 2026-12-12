# Remove matters created by gate runs, which nothing else ever removes.
#
# WHY THIS EXISTS (measured 2026-12-11). 17 matters on this box, and 7 of them are
# gate residue: 4 from `Sanitizer E2E`, 3 `journey`, 1 each `txtnative` / `fmtcoverage`,
# plus the `reviewloop-*` pair that exposed a swallowed cleanup. `smoke-full-stack.ps1`
# only READS /api/matters, so no gate ever reclaimed them. Each one holds real rows in
# documents, sanitizer_jobs and the RAG tables.
#
# WHY IT IS THIS CAREFUL. The thing it deletes is the client's working set, and the
# deployment has exactly one matter it must never lose: the one named by
# PACGATE_MATTER_ID, which is the agent's own matter (`default` on this box). So:
#
#   * dry run by default - deletion needs -Apply;
#   * the pinned matter is excluded BY ID, read from the running deployment;
#   * only names on an explicit allowlist are candidates;
#   * a grace window means a matter a gate is using right now is never touched.
#
# Deleting through the API (not SQL) is deliberate: the API does the row delete, the
# ON DELETE CASCADE into documents/jobs/RAG, and the data-directory removal, in that
# order. A raw `DELETE FROM matters` would leave the bytes on disk.
#
# EXIT: 0 = sweep complete (or dry run), 1 = a delete failed, 2 = cannot check.

[CmdletBinding()]
param(
    [string]$BaseUrl = 'http://localhost:8089/pacgate',
    [string]$EnvFile = '',
    [string]$DbContainer = 'pacgate-db',
    [string]$McpContainer = 'pacgate-mcp',
    # Actually delete. Without this the sweep only reports.
    [switch]$Apply,
    # Never touch a matter younger than this: a gate may be mid-run.
    [int]$GraceMinutes = 120
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $EnvFile) { $EnvFile = Join-Path $repo 'deploy/client-bundle/.env' }

# The only name shapes this sweep will ever consider. A gate that starts naming its
# matters differently is not swept - it is added here deliberately.
$ResiduePrefixes = @(
    'Sanitizer E2E',
    'journey-',
    'reviewloop-',
    'txtnative-',
    'fmtcoverage-',
    'soak-'
)

function CannotCheck($m) {
    Write-Host "CANNOT CHECK: $m" -ForegroundColor Yellow
    exit 2
}

# ── 1. credentials ─────────────────────────────────────────────────────────
if (-not (Test-Path -LiteralPath $EnvFile)) { CannotCheck "no .env at $EnvFile" }
$email = $null; $password = $null
foreach ($line in [System.IO.File]::ReadAllLines($EnvFile)) {
    if     ($line -match '^PACGATE_API_EMAIL=(.+)$')    { $email    = $Matches[1].Trim() }
    elseif ($line -match '^PACGATE_API_PASSWORD=(.+)$') { $password = $Matches[1].Trim() }
}
if (-not $email -or -not $password) { CannotCheck 'PACGATE_API_EMAIL / PACGATE_API_PASSWORD missing from .env' }

$token = $null
foreach ($p in @("$BaseUrl/api/auth/login", "$BaseUrl/auth/login")) {
    try {
        $body = @{ email = $email; password = $password } | ConvertTo-Json -Compress
        $login = Invoke-RestMethod -Uri $p -Method Post -Body $body -ContentType 'application/json' -TimeoutSec 20
        if ($login.token) { $token = $login.token; break }
    }
    catch { }
}
if (-not $token) { CannotCheck "login failed at $BaseUrl - is the stack up?" }
$H = @{ Authorization = "Bearer $token" }

# ── 2. the matter that must never be swept ─────────────────────────────────
$pinned = $null
try {
    $pinned = (& docker exec $McpContainer sh -c 'printf %s "$PACGATE_MATTER_ID"' 2>$null | Out-String).Trim()
}
catch { }
if (-not ($pinned -and $pinned -match '^[0-9a-f-]{36}$')) {
    # Refusing here is the safe direction: without the pinned id we cannot prove we
    # would not delete the agent's own matter.
    CannotCheck "could not read PACGATE_MATTER_ID from $McpContainer; refusing to guess which matter is the working set"
}
Write-Host "  pinned matter (never swept): $pinned" -ForegroundColor DarkGray

# ── 3. candidates: live rows, so a concurrent delete cannot race us ────────
$sql = "select id::text || '|' || name || '|' || extract(epoch from created_at)::bigint || '|' || (select count(*) from documents d where d.matter_id=m.id) from matters m order by created_at"
$rows = @(& docker exec $DbContainer psql -U pacgate -d pacgate -tAc $sql 2>$null | Where-Object { $_ -and $_.Trim() })
if ($rows.Count -eq 0) { CannotCheck "querying matters in $DbContainer returned nothing" }

$now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
$candidates = @()
$skipped = @()

foreach ($r in $rows) {
    $f = $r.Trim() -split '\|'
    if ($f.Count -lt 4) { continue }
    $id = $f[0]; $name = $f[1]; $created = [int64]$f[2]; $docs = [int]$f[3]

    if ($id -eq $pinned)          { $skipped += [pscustomobject]@{ Id=$id; Name=$name; Why='pinned matter' }; continue }
    $matched = $null
    foreach ($p in $ResiduePrefixes) { if ($name -like "$p*") { $matched = $p; break } }
    if (-not $matched)            { continue }
    $ageMin = [math]::Floor(($now - $created) / 60)
    if ($ageMin -lt $GraceMinutes) { $skipped += [pscustomobject]@{ Id=$id; Name=$name; Why="only $ageMin min old (grace $GraceMinutes)" }; continue }

    $candidates += [pscustomobject]@{ Id=$id; Name=$name; Docs=$docs; AgeMin=$ageMin }
}

# ── 4. plan ────────────────────────────────────────────────────────────────
Write-Host ''
Write-Host "=== gate-matter sweep ===" -ForegroundColor Cyan
if ($candidates.Count -eq 0) {
    Write-Host '  no gate residue older than the grace window. Nothing to do.' -ForegroundColor Green
}
else {
    Write-Host ("  {0} candidate(s), {1} document(s) total:" -f $candidates.Count, (($candidates | Measure-Object Docs -Sum).Sum))
    foreach ($c in $candidates) {
        Write-Host ("    {0,-26} {1}  docs={2,-4} age={3}m" -f $c.Name, $c.Id, $c.Docs, $c.AgeMin)
    }
}
if ($skipped.Count -gt 0) {
    Write-Host "  kept ($($skipped.Count)):" -ForegroundColor DarkGray
    foreach ($s in $skipped) { Write-Host ("    {0,-26} {1}" -f $s.Name, $s.Why) -ForegroundColor DarkGray }
}

if (-not $Apply) {
    Write-Host ''
    Write-Host 'DRY RUN - nothing deleted. Re-run with -Apply to remove the candidates above.' -ForegroundColor Yellow
    exit 0
}

# ── 5. delete through the API ──────────────────────────────────────────────
$ok = 0; $failed = 0
foreach ($c in $candidates) {
    try {
        Invoke-RestMethod -Uri "$BaseUrl/api/matters/$($c.Id)" -Method Delete -Headers $H -TimeoutSec 60 | Out-Null
        Write-Host "    deleted $($c.Name)" -ForegroundColor Green
        $ok++
    }
    catch {
        # 404 means it is already gone, which is the outcome we wanted - the
        # live API currently answers 500 for this case instead, so both are
        # treated as "no longer there" only after re-checking the row.
        $still = (& docker exec $DbContainer psql -U pacgate -d pacgate -tAc "select count(*) from matters where id::text='$($c.Id)'" 2>$null | Out-String).Trim()
        if ($still -eq '0') {
            Write-Host "    $($c.Name) was already gone" -ForegroundColor DarkGray
            $ok++
        }
        else {
            Write-Host "    FAILED to delete $($c.Name): $($_.Exception.Message)" -ForegroundColor Red
            $failed++
        }
    }
}

Write-Host ''
if ($failed -gt 0) {
    Write-Host "RESULT: $ok deleted, $failed failed. A matter that exists and cannot be deleted is a pacgate-api defect (DELETE must never answer 500)." -ForegroundColor Red
    exit 1
}
Write-Host "RESULT: $ok matter(s) swept, their documents cascaded, their directories removed." -ForegroundColor Green
exit 0
