# Proves the AIPC profile changes OpenViking's VLM role without replacing its
# dedicated Nomic embedding role or overwriting runtime-owned root credentials.

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$installer = Join-Path $repo 'deploy\client-bundle\install.ps1'
$template = Join-Path $repo 'deploy\client-bundle\openviking\ov.conf.template'
$failures = 0

function Check([string]$Name, [bool]$Condition, [string]$Detail = '') {
    if ($Condition) {
        Write-Host "  [PASS] $Name" -ForegroundColor Green
    } else {
        $script:failures++
        Write-Host "  [FAIL] $Name" -ForegroundColor Red
        if ($Detail) { Write-Host "         $Detail" -ForegroundColor DarkGray }
    }
}

try {
    $src = Get-Content $installer -Raw
    $renderFunction = [regex]::Match(
        $src,
        '(?ms)^function Get-OpenVikingDesiredConfig\b.*?^\}'
    )
    $mergeFunction = [regex]::Match(
        $src,
        '(?ms)^function Merge-OpenVikingConfig\b.*?^\}'
    )
    $profileFunction = [regex]::Match(
        $src,
        '(?ms)^function Get-ModelProfileEnvValues\b.*?^\}'
    )

    Check 'installer exposes shared OpenViking render helper' $renderFunction.Success
    Check 'installer exposes shared OpenViking merge helper' $mergeFunction.Success
    Check 'installer exposes shared model-profile value helper' $profileFunction.Success
    if (-not $renderFunction.Success -or
        -not $mergeFunction.Success -or
        -not $profileFunction.Success) {
        throw 'OpenViking or model-profile helper functions are missing'
    }

    . ([scriptblock]::Create($renderFunction.Value))
    . ([scriptblock]::Create($mergeFunction.Value))
    . ([scriptblock]::Create($profileFunction.Value))

    $compactRaw = Get-OpenVikingDesiredConfig `
        -TemplatePath $template `
        -RootApiKey 'compact-root' `
        -PostgresPassword 'compact-db' `
        -VlmModel ''
    $compact = $compactRaw | ConvertFrom-Json
    Check 'compact profile keeps Nemotron VLM' `
        ($compact.vlm.model -eq 'nemotron-3.5-bolt:e4b-q8_0')
    Check 'compact profile disables VLM reasoning for extraction' `
        ($compact.vlm.reasoning_effort -eq 'none')
    Check 'compact profile requests raw JSON through Ollama' `
        ($compact.vlm.extra_request_body.format -eq 'json')

    $aipcRaw = Get-OpenVikingDesiredConfig `
        -TemplatePath $template `
        -RootApiKey 'new-root' `
        -PostgresPassword 'aipc-db' `
        -VlmModel 'nemotron-3.5-bolt:e4b-q8_0'
    $aipc = $aipcRaw | ConvertFrom-Json
    Check 'Aipc32 fresh render uses Nemotron VLM (same as template and Compact)' `
        ($aipc.vlm.model -eq 'nemotron-3.5-bolt:e4b-q8_0')
    Check 'Aipc32 render disables thinking for extraction' `
        ($aipc.vlm.reasoning_effort -eq 'none')
    Check 'Aipc32 render requests raw JSON through Ollama' `
        ($aipc.vlm.extra_request_body.format -eq 'json')
    Check 'fresh render keeps Nomic embedding model' `
        ($aipc.embedding.dense.model -eq 'nomic-embed-text')
    Check 'fresh render keeps 768-dimensional embeddings' `
        ([int]$aipc.embedding.dense.dimension -eq 768)

    $existing = ($compactRaw | ConvertFrom-Json)
    $existing.server.root_api_key = 'runtime-owned-root'
    $merged = Merge-OpenVikingConfig -Existing $existing -Desired $aipc
    Check 'existing runtime config upgrades to Nemotron VLM' `
        ($merged.vlm.model -eq 'nemotron-3.5-bolt:e4b-q8_0')
    Check 'existing runtime config keeps Nomic embedding model' `
        ($merged.embedding.dense.model -eq 'nomic-embed-text')
    Check 'existing runtime config keeps 768-dimensional embeddings' `
        ([int]$merged.embedding.dense.dimension -eq 768)
    Check 'merge preserves runtime-owned root API key' `
        ($merged.server.root_api_key -eq 'runtime-owned-root')

    $profileValues = Get-ModelProfileEnvValues `
        -Profile 'Aipc32' `
        -Requested $true `
        -ExistingVlmModel 'custom-vlm:latest'
    Check 'Aipc32 installer profile persists the Nemotron VLM override' `
        ($profileValues['OPENVIKING_VLM_MODEL'] -eq 'nemotron-3.5-bolt:e4b-q8_0')
}
catch {
    $script:failures++
    Write-Host "  [FAIL] $($_.Exception.Message)" -ForegroundColor Red
}

Write-Host ("RESULT: {0} failure(s)" -f $failures)
if ($failures -ne 0) { exit 1 }
