# Proves the installer selects and packages the AIPC model profile without
# changing pacgate-api's compact Nemotron Mid/Low workflow roles.

$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
$bundle = Join-Path $repo 'deploy\client-bundle'
$installPath = Join-Path $bundle 'install.ps1'
$prodPath = Join-Path $bundle 'compose.prod.yaml'
$bundleComposePath = Join-Path $bundle 'compose.bundle.yaml'
$envExamplePath = Join-Path $bundle '.env.example'
$extraModelsPath = Join-Path $bundle 'ollama-models.aipc-32g.txt'
$packagePath = Join-Path $repo 'scripts\package-bundle.ps1'
$qmSetupPath = Join-Path $bundle 'setup-qm.ps1'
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

Check 'installer exists' (Test-Path $installPath) $installPath
Check 'production compose exists' (Test-Path $prodPath) $prodPath
Check 'bundle compose exists' (Test-Path $bundleComposePath) $bundleComposePath

$install = if (Test-Path $installPath) { Get-Content $installPath -Raw } else { '' }
$prodCompose = if (Test-Path $prodPath) { Get-Content $prodPath -Raw } else { '' }
$bundleCompose = if (Test-Path $bundleComposePath) { Get-Content $bundleComposePath -Raw } else { '' }
$envExample = if (Test-Path $envExamplePath) { Get-Content $envExamplePath -Raw } else { '' }
$package = if (Test-Path $packagePath) { Get-Content $packagePath -Raw } else { '' }
$qmSetup = if (Test-Path $qmSetupPath) { Get-Content $qmSetupPath -Raw } else { '' }

Check 'installer declares ModelProfile' ($install -match '(?m)^\s*\[ValidateSet\(''Compact'',\s*''Aipc32''\)\]\s*$') `
    'missing validated Compact/Aipc32 parameter'

$resolver = [regex]::Match(
    $install,
    '(?ms)^function Get-EffectiveModelProfile\b.*?^\}'
)
Check 'installer defines profile resolution behavior' $resolver.Success
if ($resolver.Success) {
    . ([scriptblock]::Create($resolver.Value))
    Check 'explicit Aipc32 wins' `
        ((Get-EffectiveModelProfile -Requested Aipc32 -PersistedConfig './deer-flow-config.yaml') -eq 'Aipc32')
    Check 'explicit Compact wins over persisted Aipc32' `
        ((Get-EffectiveModelProfile -Requested Compact -PersistedConfig './deer-flow-config.aipc-32g.yaml') -eq 'Compact')
    Check 'omitted profile preserves persisted Aipc32' `
        ((Get-EffectiveModelProfile -Requested '' -PersistedConfig './deer-flow-config.aipc-32g.yaml') -eq 'Aipc32')
    Check 'omitted profile defaults to Compact' `
        ((Get-EffectiveModelProfile -Requested '' -PersistedConfig './deer-flow-config.yaml') -eq 'Compact')
}

$profileValuesFunction = [regex]::Match(
    $install,
    '(?ms)^function Get-ModelProfileEnvValues\b.*?^\}'
)
Check 'installer defines profile-owned env values' $profileValuesFunction.Success
if ($profileValuesFunction.Success) {
    . ([scriptblock]::Create($profileValuesFunction.Value))
    $preserved = Get-ModelProfileEnvValues `
        -Profile 'Aipc32' `
        -Requested $false `
        -ExistingVlmModel 'custom-vlm:latest'
    Check 'ordinary Aipc32 update preserves a custom OpenViking VLM' `
        (-not $preserved.Contains('OPENVIKING_VLM_MODEL'))
    $explicit = Get-ModelProfileEnvValues `
        -Profile 'Aipc32' `
        -Requested $true `
        -ExistingVlmModel 'custom-vlm:latest'
    Check 'explicit Aipc32 selection adopts Qwen4 VLM' `
        ($explicit['OPENVIKING_VLM_MODEL'] -eq 'qwen4:35b-a3b')
    Check 'Aipc32 renders the generated DeerFlow config path' `
        ($explicit['DEER_FLOW_CONFIG_FILE'] -eq './deer-flow-config.aipc-32g.yaml')
}

$preflightFunction = [regex]::Match(
    $install,
    '(?ms)^function Invoke-OllamaModelPreflight\b.*?^\}'
)
Check 'installer defines Ollama preflight transaction' $preflightFunction.Success
if ($preflightFunction.Success) {
    . ([scriptblock]::Create(
        $preflightFunction.Value.Replace('$PSScriptRoot', "'$((Resolve-Path $bundle).Path.Replace("'", "''"))'")
    ))
    try {
        Invoke-OllamaModelPreflight `
            -Profile 'Aipc32' `
            -ListModels { throw 'simulated tag enumeration failure' } `
            -PullModel { param($Tag) 0 } `
            -CapacityCheck {}
        Check 'Aipc32 rejects unreadable model inventory' $false 'expected throw'
    } catch {
        Check 'Aipc32 rejects unreadable model inventory' `
            ($_.Exception.Message -match 'model inventory')
    }

    try {
        Invoke-OllamaModelPreflight `
            -Profile 'Aipc32' `
            -ListModels { @() } `
            -PullModel { param($Tag) 1 } `
            -CapacityCheck {}
        Check 'Aipc32 rejects a failed required pull' $false 'expected throw'
    } catch {
        Check 'Aipc32 rejects a failed required pull' `
            ($_.Exception.Message -match 'could not pull')
    }

    $pulled = 0
    try {
        Invoke-OllamaModelPreflight `
            -Profile 'Aipc32' `
            -ListModels { @() } `
            -PullModel {
                param($Tag)
                $script:pulled++
                "progress: $Tag"
                0
            } `
            -CapacityCheck {}
        Check 'Aipc32 accepts pull progress plus exit code zero' `
            ($pulled -eq 7)
    } catch {
        Check 'Aipc32 accepts pull progress plus exit code zero' $false `
            $_.Exception.Message
    }
}

Check 'model preflight runs before profile env is persisted' `
    ($install.IndexOf('Invoke-OllamaModelPreflight') -ge 0 -and
     $install.IndexOf('Invoke-OllamaModelPreflight') -lt $install.IndexOf('foreach ($entry in $profileValues.GetEnumerator())'))

$envSetter = [regex]::Match(
    $install,
    '(?ms)^function Set-ClientEnvValue\b.*?^\}'
)
$legacyMigrator = [regex]::Match(
    $install,
    '(?ms)^function Update-KnownLegacyModelPin\b.*?^\}'
)
Check 'installer defines exact legacy-pin migration' $legacyMigrator.Success
if ($legacyMigrator.Success -and $envSetter.Success) {
    . ([scriptblock]::Create($envSetter.Value))
    . ([scriptblock]::Create($legacyMigrator.Value))
    $legacyEnv = Join-Path ([IO.Path]::GetTempPath()) ("legacy-model-pins-{0}.env" -f [guid]::NewGuid().ToString('N'))
    try {
        [IO.File]::WriteAllText(
            $legacyEnv,
            "PACGATE_MODEL_MAIN=deepseek-v4.1-flash:1017-cloud`nPI_MODEL=minimax-m3.1-flash:cloud`nPI_TITLE_MODEL=glm-5.3-flash:cloud`nCUSTOM_MODEL=custom:tag`n",
            [Text.UTF8Encoding]::new($false)
        )
        Check 'known legacy Main pin migrates to Inkling' `
            (Update-KnownLegacyModelPin -Path $legacyEnv -Name 'PACGATE_MODEL_MAIN' `
                -LegacyValues @('deepseek-v4.1-flash:cloud', 'deepseek-v4.1-flash:1017-cloud') `
                -TargetValue 'inkling-2-small:cloud')
        Check 'known legacy QM primary pin migrates to Inkling' `
            (Update-KnownLegacyModelPin -Path $legacyEnv -Name 'PI_MODEL' `
                -LegacyValues @('minimax-m3.1-flash:cloud', 'glm-5.3-flash:cloud') `
                -TargetValue 'inkling-2-small:cloud')
        Check 'known legacy QM utility pin migrates to MiniMax' `
            (Update-KnownLegacyModelPin -Path $legacyEnv -Name 'PI_TITLE_MODEL' `
                -LegacyValues @('glm-5.3-flash:cloud') `
                -TargetValue 'minimax-m3.1-flash:cloud')
        Check 'custom model pins are preserved' `
            (-not (Update-KnownLegacyModelPin -Path $legacyEnv -Name 'CUSTOM_MODEL' `
                -LegacyValues @('glm-5.3-flash:cloud') `
                -TargetValue 'minimax-m3.1-flash:cloud'))
        $migrated = @(Get-Content $legacyEnv)
        Check 'migration writes only known legacy values' `
            ($migrated -contains 'PACGATE_MODEL_MAIN=inkling-2-small:cloud' -and
             $migrated -contains 'PI_MODEL=inkling-2-small:cloud' -and
             $migrated -contains 'PI_TITLE_MODEL=minimax-m3.1-flash:cloud' -and
             $migrated -contains 'CUSTOM_MODEL=custom:tag')
    }
    finally {
        Remove-Item $legacyEnv -Force -ErrorAction SilentlyContinue
    }
}

Check 'AIPC pre-pull list exists' (Test-Path $extraModelsPath) $extraModelsPath
if (Test-Path $extraModelsPath) {
    $extra = @(Get-Content $extraModelsPath |
        ForEach-Object { $_.Trim() } |
        Where-Object { $_ -and -not $_.StartsWith('#') })
    Check 'AIPC list contains only Qwen4 and Inkling Mini' `
        (($extra -join '|') -eq 'qwen4:35b-a3b|inkling-2-mini:26b-a5b') `
        "found: $($extra -join ', ')"
}

Check 'installer reads the AIPC pre-pull list for Aipc32' `
    ($install -match 'ollama-models\.aipc-32g\.txt')
Check 'installer pins AIPC OpenViking VLM to Qwen4' `
    ($install -match 'OPENVIKING_VLM_MODEL.*qwen4:35b-a3b' -and
     $install -match 'qwen4:35b-a3b')
Check 'installer does not write a generic process environment variable' `
    (-not ($install -match '\[Environment\]::SetEnvironmentVariable'))
Check 'installer does not retarget pacgate-api Mid to Qwen4' `
    (-not ($install -match 'PACGATE_MODEL_MID\s*=\s*qwen4:35b-a3b'))
Check 'installer does not retarget pacgate-api Low to Qwen4' `
    (-not ($install -match 'PACGATE_MODEL_LOW\s*=\s*qwen4:35b-a3b'))
Check 'self-update handoff preserves explicit profile' `
    ($install -match '(?s)\$childArgs.*?\$ModelProfile')

$composePattern = '\$\{DEER_FLOW_CONFIG_FILE:-\./deer-flow-config\.yaml\}:/app/backend/config\.yaml:ro'
Check 'production compose parameterizes DeerFlow config mount' `
    ($prodCompose -match $composePattern)
Check 'bundle compose parameterizes DeerFlow config mount' `
    ($bundleCompose -match $composePattern)
Check '.env.example persists the compact mount by default' `
    ($envExample -match '(?m)^DEER_FLOW_CONFIG_FILE=\./deer-flow-config\.yaml\s*$')

Check 'package allowlist includes profile renderer' `
    ($package -match "(?m)^\s*'render-model-profile\.ps1'\s*$")
Check 'package allowlist includes AIPC pre-pull list' `
    ($package -match "(?m)^\s*'ollama-models\.aipc-32g\.txt'\s*$")
Check 'package allowlist includes OpenViking template' `
    ($package -match "(?m)^\s*'openviking[/\\]ov\.conf\.template'\s*$")
Check 'package output tells legacy AIPCs to select Aipc32 once' `
    ($package -match 'install\.ps1 -Update -ModelProfile Aipc32')
Check 'package output uses a distinct unreleased artifact identity' `
    ($package -match '\$ArtifactVersion' -and
     $package -match 'git rev-parse --short')
Check 'generated AIPC config remains ignored' `
    ((Get-Content (Join-Path $repo '.gitignore') -Raw) -match 'deer-flow-config\.aipc-32g\.yaml')

Check 'in-place update fast-forwards origin/main before render' `
    ($install -match 'git pull --ff-only')
Check 'in-place update pulls the full GHCR compose stack' `
    ($install -match 'docker compose -f compose\.prod\.yaml @composeProfileArgs pull')
Check 'in-place update recreates DeerFlow for bind-mounted profile changes' `
    ($install -match 'docker compose -f compose\.prod\.yaml @composeProfileArgs up -d')
Check 'in-place update restarts DeerFlow bind-mounted config' `
    ($install -match '(?s)Restarting services with bind-mounted code.*restart deer-flow')
Check 'in-place update restarts existing OpenViking after ov.conf merge' `
    ($install -match 'if \(\$script:ovConfChanged\)' -and
     $install -match 'restart openviking')
Check 'QM re-stage refreshes tracked definitions while preserving runtime .env' `
    ($qmSetup -match '\$exclude\s*=\s*@\(''\.env'',\s*''node_modules'',\s*''\.generated''\)' -and
     $qmSetup -match '\.env holds the generated secrets and must never be overwritten')

Write-Host ("RESULT: {0} failure(s)" -f $failures)
if ($failures -ne 0) { exit 1 }
