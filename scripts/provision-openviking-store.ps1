#Requires -Version 7
<#
Apply the OpenViking Postgres account-store schema.

WHY THIS IS A SEPARATE, EXPLICIT STEP
    The upstream schema file says it plainly: "provisioned by a migration/
    administrator role. Run once in the database used by
    account_store.params.database. ... Runtime startup never creates or migrates
    tables."

    So OpenViking does not create these tables, and it fails STARTUP - correct
    fail-closed direction, container crash-loops - if they are absent. Running the
    DDL from the container entrypoint would race two replicas and is not what
    upstream asks for.

WHAT IT DOES
    Applies deploy/openviking-postgres/init.sql (extracted verbatim from the
    image) to the target database. Idempotent only in the sense that it refuses
    to run twice by checking for one of the tables; init.sql itself is a plain
    BEGIN/COMMIT with CREATE TABLE, so a second run would fail mid-transaction.

USAGE
    pwsh -File scripts/provision-openviking-store.ps1
    pwsh -File scripts/provision-openviking-store.ps1 -Database ov_store_test -DryRun

EXIT CODES
    0 = schema present (already, or applied now)
    1 = could not apply
    2 = CANNOT CHECK (no database container)
#>
[CmdletBinding()]
param(
    [string]$Database = 'pacgate',
    [string]$User = 'pacgate',
    [string]$Container = 'pacgate-db',
    [switch]$DryRun
)

$ErrorActionPreference = 'Continue'

$repoRoot = Split-Path -Parent $PSScriptRoot
$sqlPath = Join-Path $repoRoot 'deploy/openviking-postgres/init.sql'
$migrationsDir = Join-Path $repoRoot 'deploy/openviking-postgres/migrations'
. (Join-Path $PSScriptRoot 'lib/PgQuery.ps1')

# Every statement in migrations/ must be idempotent (IF NOT EXISTS / IF EXISTS).
# There is no ledger table; re-running is the normal path on every install.
function Invoke-Migrations {
    param([string]$Database, [string]$User, [string]$Container, [string]$Dir, [switch]$DryRun)
    $files = @(Get-ChildItem -Path $Dir -Filter '*.sql' -File -ErrorAction SilentlyContinue | Sort-Object Name)
    if ($files.Count -eq 0) {
        Write-Host "  [OK] no account-store migrations in $Dir"
        return 0
    }
    if ($DryRun) {
        foreach ($f in $files) { Write-Host "  [DRY RUN] would apply migration $($f.Name)" -ForegroundColor Yellow }
        return 0
    }
    foreach ($f in $files) {
        $tmp = Join-Path $env:TEMP ("ov-mig-" + $f.BaseName + "-" + [guid]::NewGuid().ToString('n').Substring(0, 6) + '.sql')
        Copy-Item $f.FullName $tmp
        try {
            docker cp $tmp "${Container}:/tmp/$($f.Name)" 2>&1 | Out-Null
            $out = docker exec $Container psql -U $User -d $Database -v ON_ERROR_STOP=1 -f "/tmp/$($f.Name)" 2>&1
            $code = $LASTEXITCODE
            if ($code -ne 0) {
                Write-Host "  [FAIL] migration $($f.Name): $($out | Select-Object -Last 3)" -ForegroundColor Red
                return 1
            }
            Write-Host "  [OK] migration $($f.Name) applied" -ForegroundColor Green
        }
        finally {
            docker exec $Container rm -f "/tmp/$($f.Name)" 2>&1 | Out-Null
            Remove-Item $tmp -Force -ErrorAction SilentlyContinue
        }
    }
    return 0
}

if (-not (Test-Path $sqlPath)) {
    Write-Host "RESULT: FAIL schema file missing at $sqlPath" -ForegroundColor Red
    exit 1
}

$running = docker ps --format '{{.Names}}' 2>&1 | Select-String -Pattern "^$Container$"
if (-not $running) {
    Write-Host "RESULT: CANNOT CHECK - the database container '$Container' is not running" -ForegroundColor Yellow
    exit 2
}

# One table is enough to tell "schema applied" from "not applied": they are all
# created in the same transaction, so a partial state cannot occur.
$probe = "select to_regclass('public.ov_accounts') is not null;"
$present = Invoke-PsqlScalar -Query $probe -Database $Database -User $User -Container $Container

if ($present -eq 't') {
    Write-Host "  [OK] ov_accounts already exists in '$Database'" -ForegroundColor Green
    $rc = Invoke-Migrations -Database $Database -User $User -Container $Container -Dir $migrationsDir -DryRun:$DryRun
    if ($rc -ne 0) { Write-Host "RESULT: FAIL account-store migration failed" -ForegroundColor Red; exit 1 }
    Write-Host 'RESULT: account-store schema already applied; migrations checked'
    exit 0
}

Write-Host "  applying init.sql to '$Database'..." -ForegroundColor Cyan
$tmp = Join-Path $env:TEMP ("ov-init-" + [guid]::NewGuid().ToString('n').Substring(0, 6) + ".sql")
Copy-Item $sqlPath $tmp
try {
    docker cp $tmp "${Container}:/tmp/ov_init.sql" 2>&1 | Out-Null
    if ($DryRun) {
        Write-Host '  [DRY RUN] would apply:' -ForegroundColor Yellow
        Get-Content $sqlPath | Select-Object -First 8 | ForEach-Object { "    $_" }
        Invoke-Migrations -Database $Database -User $User -Container $Container -Dir $migrationsDir -DryRun
        Write-Host 'RESULT: dry run, nothing applied'
        exit 0
    }
    $out = docker exec $Container psql -U $User -d $Database -v ON_ERROR_STOP=1 -f /tmp/ov_init.sql 2>&1
    $code = $LASTEXITCODE
    $out | Select-Object -Last 3 | ForEach-Object { "    $_" }
    if ($code -ne 0) {
        Write-Host "RESULT: FAIL psql exited $code" -ForegroundColor Red
        exit 1
    }
    $after = ((docker exec $Container psql -U $User -d $Database -t -A -c $probe 2>&1) -join '').Trim()
    if ($after -ne 't') {
        Write-Host 'RESULT: FAIL psql reported success but ov_accounts is still absent' -ForegroundColor Red
        exit 1
    }
    Write-Host "  [OK] ov_accounts created in '$Database'" -ForegroundColor Green
    $rc = Invoke-Migrations -Database $Database -User $User -Container $Container -Dir $migrationsDir
    if ($rc -ne 0) { Write-Host "RESULT: FAIL account-store migration failed" -ForegroundColor Red; exit 1 }
    Write-Host 'RESULT: account-store schema applied'
    exit 0
}
finally {
    docker exec $Container rm -f /tmp/ov_init.sql 2>&1 | Out-Null
    Remove-Item $tmp -Force -ErrorAction SilentlyContinue
}
