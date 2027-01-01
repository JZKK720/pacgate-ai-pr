# Release gate: the agent must choose the real Pacgate MCP tool on consecutive
# runs. A single pass is not proof when a model can instead improvise API calls
# through the sandbox shell.
[CmdletBinding()]
param(
    [ValidateRange(1, 100)]
    [int]$Attempts = 3,
    [int]$TimeoutSec = 300
)

$ErrorActionPreference = 'Continue'
$gate = Join-Path $PSScriptRoot 'test-agent-mcp-e2e.ps1'
$engine = if ($PSVersionTable.PSEdition -eq 'Core') {
    Join-Path $PSHOME 'pwsh.exe'
} else {
    Join-Path $PSHOME 'powershell.exe'
}
if (-not (Test-Path -LiteralPath $engine)) {
    $engine = if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'powershell' }
}

Write-Host "=== agent -> MCP end to end: $Attempts consecutive runs ===" -ForegroundColor Cyan
for ($attempt = 1; $attempt -le $Attempts; $attempt++) {
    Write-Host "`n-- attempt $attempt of $Attempts" -ForegroundColor Cyan
    $output = & $engine -NoProfile -ExecutionPolicy Bypass -File $gate `
        -TimeoutSec $TimeoutSec 2>&1
    $exitCode = $LASTEXITCODE
    Write-Host (($output | Select-Object -Last 4) -join "`n")
    if ($exitCode -eq 2) {
        Write-Host "RESULT: CANNOT CHECK on attempt $attempt." -ForegroundColor Yellow
        exit 2
    }
    if ($exitCode -ne 0) {
        Write-Host "RESULT: FAILED on attempt $attempt - not $Attempts consecutive MCP calls." -ForegroundColor Red
        exit 1
    }
}

Write-Host "`nRESULT: $Attempts of $Attempts consecutive agent runs invoked MCP." -ForegroundColor Green
exit 0
