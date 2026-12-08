[CmdletBinding()]
param()

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot

Push-Location (Join-Path $repoRoot "pacgate-ai")
try {
    $output = & cargo test --locked -p pacgate-api --test run_plane deerflow_engine_ -- --ignored --nocapture --test-threads=1 2>&1
    $exitCode = $LASTEXITCODE
    $text = ($output | ForEach-Object { $_.ToString() }) -join "`n"
    $output | ForEach-Object { Write-Host $_ }

    if ($exitCode -eq 0) {
        if ($text -match "running 0 tests") {
            Write-Host "FAIL: focused DeerFlow adapter tests were not discovered." -ForegroundColor Red
            exit 1
        }

        Write-Host "PASS: DeerFlow run-plane adapter API tests passed." -ForegroundColor Green
        exit 0
    }

    $databaseUnavailable = @(
        "failed to connect to test Postgres",
        "failed to connect to bounded test Postgres pool",
        "Connection refused",
        "pool timed out while waiting for an open connection",
        "error communicating with database"
    ) | Where-Object { $text -like "*$_*" }

    if ($databaseUnavailable.Count -gt 0) {
        Write-Host "CANNOT CHECK: the existing test Postgres is unavailable." -ForegroundColor Yellow
        exit 2
    }

    Write-Host "FAIL: focused DeerFlow adapter tests failed." -ForegroundColor Red
    exit 1
}
finally {
    Pop-Location
}
