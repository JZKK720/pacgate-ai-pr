# Store IMA OpenAPI credentials for the bundled ima-skill (plan 043).
#
# WHY FILES AND NOT ENV VARS:
#   DeerFlow's bash subprocess env policy scrubs every env var name matching
#   *KEY* / *SECRET* / *TOKEN* (sandbox/env_policy.py). `IMA_OPENAPI_APIKEY`
#   contains KEY and is scrubbed, so an env-var credential never reaches the
#   skill's node script. ima_api.cjs also reads `~/.config/ima/client_id` and
#   `~/.config/ima/api_key` — and deer-flow's HOME is /root. Compose mounts
#   ./data/ima at /root/.config/ima, so the files survive container recreation.
#
# The values are written to the deployment's untracked data directory
# (deploy/client-bundle/data/ is gitignored), never to .env or the repo.
#
# Usage:
#   pwsh -File scripts/set-ima-credentials.ps1
#   pwsh -File scripts/set-ima-credentials.ps1 -DataDir <path> -WhatIf
#
# The prompt is the supported form: the API Key is read as a secure string and
# never echoed. -ClientId/-ApiKey parameters exist for automation only - a key
# passed on the command line lands in shell history and the process list.
#
# Exit: 0 = stored (or would store); 1 = could not write.

[CmdletBinding()]
param(
    [string]$ClientId = '',
    [string]$ApiKey = '',
    [string]$DataDir = '',
    [switch]$WhatIf
)

$ErrorActionPreference = 'Stop'
# Repo checkout (deploy/client-bundle/) or extracted client bundle (scripts/
# beside install.ps1). Same probe as test-aipc-capacity-fit.ps1.
$repoRoot = Split-Path -Parent $PSScriptRoot
$bundleRoot = Join-Path $repoRoot 'deploy/client-bundle'
if (-not (Test-Path -LiteralPath (Join-Path $bundleRoot 'deer-flow-config.yaml'))) {
    if (Test-Path -LiteralPath (Join-Path $repoRoot 'deer-flow-config.yaml')) { $bundleRoot = $repoRoot }
}
if (-not $DataDir) { $DataDir = Join-Path $bundleRoot 'data/ima' }

# -WhatIf must not block on interactive prompts; report the plan and exit.
if ($WhatIf -and (-not $ClientId -or -not $ApiKey)) {
    Write-Host "  [whatif] would prompt for IMA Client ID + API Key, then write $DataDir\client_id and $DataDir\api_key (values not printed)" -ForegroundColor Yellow
    exit 0
}

if (-not $ClientId) {
    $ClientId = Read-Host 'IMA Client ID (ima.qq.com/agent-interface)'
}
if (-not $ApiKey) {
    $secure = Read-Host 'IMA API Key' -AsSecureString
    $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure)
    try { $ApiKey = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr) }
    finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr) }
}

$ClientId = $ClientId.Trim()
$ApiKey = $ApiKey.Trim()
if (-not $ClientId -or -not $ApiKey) {
    Write-Host '  [FAIL] both Client ID and API Key are required' -ForegroundColor Red
    exit 1
}

# IMA keys are opaque tokens; reject control characters / newlines only.
if ($ClientId -match '[\r\n]' -or $ApiKey -match '[\r\n]') {
    Write-Host '  [FAIL] credential contains a newline - refusing to write' -ForegroundColor Red
    exit 1
}

if ($WhatIf) {
    Write-Host "  [whatif] would write $DataDir\client_id and $DataDir\api_key (values not printed)" -ForegroundColor Yellow
    exit 0
}

try {
    New-Item -ItemType Directory -Path $DataDir -Force | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $DataDir 'client_id'), $ClientId, [System.Text.UTF8Encoding]::new($false))
    [System.IO.File]::WriteAllText((Join-Path $DataDir 'api_key'), $ApiKey, [System.Text.UTF8Encoding]::new($false))
    # Tighten permissions where the platform supports it (no-op on Windows ACLs).
    if (-not $IsWindows) {
        try { chmod 700 $DataDir 2>$null; chmod 600 (Join-Path $DataDir 'client_id') 2>$null; chmod 600 (Join-Path $DataDir 'api_key') 2>$null } catch { }
    }
    Write-Host "  [PASS] IMA credentials written to $DataDir (values not printed)" -ForegroundColor Green
    Write-Host '         recreate deer-flow once if ./data/ima was not yet mounted: docker compose -f compose.prod.yaml up -d deer-flow' -ForegroundColor DarkGray
    exit 0
}
catch {
    Write-Host "  [FAIL] $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
