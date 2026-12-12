# Run the #[ignore]d pacgate-api integration tests, which need a migrated Postgres.
#
# WHY THIS EXISTS (measured 2026-12-11). 108 tests in crates/pacgate-api/tests were
# `#[ignore = "requires a migrated Postgres test database"]` and NOTHING ran them.
# `cargo test` skipped them, no gate invoked them, and the suite reported green. That
# is how a real defect (DELETE answering 500 for a missing matter) lived in source
# undetected: the one test that described it never executed.
#
# Two traps this script exists to handle, both learned the hard way:
#
#  1. TEST-THREADS=1 IS REQUIRED. Each test builds its own PgPool (max_connections 5)
#     against ONE shared database. Run in parallel, 108 tests exhaust the server's
#     connection slots and the run BLOCKS - it does not fail, it hangs indefinitely
#     with the process alive and almost no CPU. That looks like a slow suite and is
#     actually a deadlock.
#
#  2. THE CONTAINER MUST HAVE A FIXED template1 COLLATION. If the test Postgres
#     image was upgraded under an existing volume, `CREATE DATABASE` fails with
#     "template database template1 has a collation version mismatch" and the suite
#     dies on setup. Fix with ALTER DATABASE template1 REFRESH COLLATION VERSION.
#
# EXIT: 0 = the ignored suite passed, 1 = a test failed, 2 = cannot check.

[CmdletBinding()]
param(
    [string]$Container = 'pacgate-test-postgres',
    [string]$Port = '5435',
    [string]$TestDb = 'pacgate_test',
    [switch]$RecreateDb
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$crateRoot = Join-Path $repo 'pacgate-ai'

function CannotCheck($m) {
    Write-Host "CANNOT CHECK: $m" -ForegroundColor Yellow
    exit 2
}

Write-Host '=== pacgate-api integration tests (the #[ignore]d suite) ==='

$state = (& docker inspect $Container --format '{{.State.Status}}' 2>$null | Out-String).Trim()
if (-not $state) { CannotCheck "container $Container does not exist" }
if ($state -ne 'running') {
    Write-Host "  starting $Container (was $state)" -ForegroundColor DarkGray
    & docker start $Container | Out-Null
    $deadline = (Get-Date).AddSeconds(60)
    do {
        Start-Sleep -Seconds 2
        $ready = (& docker exec $Container pg_isready -U hermes 2>&1 | Out-String)
    } while ($ready -notmatch 'accepting connections' -and (Get-Date) -lt $deadline)
    if ($ready -notmatch 'accepting connections') { CannotCheck "$Container did not become ready" }
}

# Repair the collation on template1, without which CREATE DATABASE fails outright.
& docker exec $Container psql -U hermes -d postgres -c 'ALTER DATABASE template1 REFRESH COLLATION VERSION' 2>$null | Out-Null

if ($RecreateDb) {
    Write-Host "  recreating $TestDb" -ForegroundColor DarkGray
    & docker exec $Container psql -U hermes -d postgres -c "select pg_terminate_backend(pid) from pg_stat_activity where datname='$TestDb'" 2>$null | Out-Null
    & docker exec $Container psql -U hermes -d postgres -c "drop database if exists $TestDb" 2>$null | Out-Null
    & docker exec $Container psql -U hermes -d postgres -c "create database $TestDb owner hermes" 2>$null | Out-Null
}

$env:PACGATE_TEST_DATABASE_URL = "postgres://hermes:changeme@localhost:$Port/$TestDb"

Push-Location $crateRoot
try {
    # --test-threads=1 is load-bearing, not a preference. See the header.
    & cargo test -p pacgate-api --test run_plane -- --ignored --test-threads=1
    $code = $LASTEXITCODE
}
finally {
    Pop-Location
}

Write-Host ''
if ($code -eq 0) {
    Write-Host 'RESULT: the ignored integration suite passed.' -ForegroundColor Green
    exit 0
}
Write-Host 'RESULT: the ignored integration suite FAILED. These tests never ran in CI before this script existed.' -ForegroundColor Red
exit 1
