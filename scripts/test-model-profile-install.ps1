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
    Check 'explicit Aipc32 selection adopts Nemotron OpenViking VLM (parity across AIPCs)' `
        ($explicit['OPENVIKING_VLM_MODEL'] -eq 'nemotron-3.5-bolt:e4b-q8_0')
    $legacyAipc = Get-ModelProfileEnvValues `
        -Profile 'Aipc32' `
        -Requested $false `
        -ExistingVlmModel 'qwen4:35b-a3b'
    Check 'ordinary Aipc32 update migrates legacy Qwen4 OpenViking VLM to Nemotron' `
        ($legacyAipc['OPENVIKING_VLM_MODEL'] -eq 'nemotron-3.5-bolt:e4b-q8_0')
    Check 'Aipc32 renders the generated DeerFlow config path' `
        ($explicit['DEER_FLOW_CONFIG_FILE'] -eq './deer-flow-config.aipc-32g.yaml')
}

$repoRootFunction = [regex]::Match(
    $install,
    '(?ms)^function Get-ClientBundleRepoRoot\b.*?^\}'
)
Check 'installer safely resolves repository versus bundle layouts' $repoRootFunction.Success
if ($repoRootFunction.Success) {
    . ([scriptblock]::Create($repoRootFunction.Value))
    $rootError = $null
    try {
        $extractedRoot = Get-ClientBundleRepoRoot -BundleRoot 'C:\pacgate'
        $repoRoot = Get-ClientBundleRepoRoot -BundleRoot 'C:\src\pacgate\deploy\client-bundle'
    } catch {
        $rootError = $_.Exception.Message
    }
    Check 'extracted bundle at drive root resolves without throwing' `
        (-not $rootError -and -not $extractedRoot)
    Check 'repository bundle resolves the repository root' `
        ($repoRoot -eq 'C:\src\pacgate')
}
Check 'installer has no unsafe two-level root walks' `
    ($install -notmatch 'Split-Path -Parent \(Split-Path -Parent \$PSScriptRoot\)')

$activationFunction = [regex]::Match(
    $install,
    '(?ms)^function Install-Aipc32ModelProfile\b.*?^\}'
)
Check 'installer defines staged Aipc32 profile activation' $activationFunction.Success
if ($activationFunction.Success) {
    . ([scriptblock]::Create($activationFunction.Value))
    $activationRoot = Join-Path ([IO.Path]::GetTempPath()) ("profile-activation-{0}" -f [guid]::NewGuid().ToString('N'))
    try {
        New-Item -ItemType Directory -Path $activationRoot | Out-Null
        $source = Join-Path $activationRoot 'source.yaml'
        $destination = Join-Path $activationRoot 'active.yaml'
        Set-Content -LiteralPath $source -Value 'models: new' -Encoding ASCII
        Set-Content -LiteralPath $destination -Value 'models: old' -Encoding ASCII
        @'
param(
    [string]$SourceConfig,
    [string]$OutputPath,
    [string]$Profile
)
Copy-Item -LiteralPath $SourceConfig -Destination $OutputPath -Force
'@ | Set-Content -LiteralPath (Join-Path $activationRoot 'render-model-profile.ps1') -Encoding UTF8
        try {
            $null = Install-Aipc32ModelProfile `
                -BundleRoot $activationRoot `
                -SourceConfig $source `
                -DestinationConfig $destination `
                -Preflight { throw 'simulated preflight failure' }
            Check 'failed Aipc32 preflight preserves the active profile' $false 'expected throw'
        } catch {
            Check 'failed Aipc32 preflight preserves the active profile' `
                ((Get-Content -LiteralPath $destination -Raw).Trim() -eq 'models: old')
        }
        $null = Install-Aipc32ModelProfile `
            -BundleRoot $activationRoot `
            -SourceConfig $source `
            -DestinationConfig $destination `
            -Preflight { }
        Check 'successful Aipc32 preflight atomically activates the profile' `
            ((Get-Content -LiteralPath $destination -Raw).Trim() -eq 'models: new')
        Check 'Aipc32 staging leaves no pending profile files' `
            ((@(Get-ChildItem -LiteralPath $activationRoot -Filter '*.pending-*.yaml')).Count -eq 0)
    } catch {
        Check 'successful Aipc32 preflight atomically activates the profile' $false $_.Exception.Message
    } finally {
        Remove-Item -LiteralPath $activationRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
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
            ($pulled -eq 9)
    } catch {
        Check 'Aipc32 accepts pull progress plus exit code zero' $false `
            $_.Exception.Message
    }
}

$activationCall = [regex]::Match(
    $install,
    '(?m)^\s+Install-Aipc32ModelProfile\b'
)
$profilePersistence = [regex]::Match(
    $install,
    '(?m)^\s+foreach \(\$entry in \$profileValues\.GetEnumerator\(\)\)'
)
$activationBlock = if ($activationCall.Success -and $profilePersistence.Success -and
    $activationCall.Index -lt $profilePersistence.Index) {
    $install.Substring($activationCall.Index, $profilePersistence.Index - $activationCall.Index)
} else {
    ''
}
Check 'model preflight runs before profile env is persisted' `
    ($activationBlock -match '-Preflight\s*\{' -and
     $activationBlock -notmatch 'Set-ClientEnvValue')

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

        # 2026-12-27 roster rotation: the installer's REAL call sites move a 1017
        # pin to the 1214 build of the same model (the ':cloud' tag still goes to
        # Inkling). The helper is only half the contract - assert the call sites.
        Check 'installer migrates a 1017 Main pin to the 1214 build' `
            ($install -match "(?s)-Name 'PACGATE_MODEL_MAIN'(?:(?!-Name ').)*?-LegacyValues @\('deepseek-v4\.1-flash:1017-cloud'\)\s*``\s*\r?\n\s*-TargetValue 'deepseek-v4\.1-flash:1214-cloud'")
        Check 'installer migrates a 1017 PI_MODEL pin to the 1214 build' `
            ($install -match "(?s)-Name 'PI_MODEL'(?:(?!-Name ').)*?-LegacyValues @\('deepseek-v4\.1-flash:1017-cloud'\)\s*``\s*\r?\n\s*-TargetValue 'deepseek-v4\.1-flash:1214-cloud'")
        Check '1017 is no longer migrated straight to Inkling' `
            ($install -notmatch "(?s)-Name 'PACGATE_MODEL_MAIN'\s*``\s*\r?\n\s*-LegacyValues @\([^)]*1017[^)]*\)\s*``\s*\r?\n\s*-TargetValue 'inkling-2-small:cloud'")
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
Check 'installer pins AIPC OpenViking VLM to Nemotron (matching ov.conf.template)' `
    ($install -match 'OPENVIKING_VLM_MODEL.*nemotron-3\.5-bolt:e4b-q8_0' -and
     $install -match 'LegacyValues @\(''qwen4:35b-a3b''\)')
Check 'installer hashes via .NET helper (immune to PS7/PS5.1 PSModulePath Get-FileHash collision)' `
    ($install -match 'function Get-PacgateFileSha256' -and $install -notmatch '(?m)^\s*\$[^=]+\s*=\s*\(Get-FileHash') `
    'Get-FileHash fails mid-update when PSModulePath is inherited across PS 7 and PS 5.1 (crashed install.ps1 self-update on line 1537)'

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
$pathResolverFunction = [regex]::Match(
    $package,
    '(?ms)^function Resolve-PackagePath\b.*?^\}'
)
Check 'package path resolver supports host-native separators' `
    ($pathResolverFunction.Success -and
     $package -match "TrimEnd\(\s*\n?\s*\[char\[\]\]@\(.*DirectorySeparatorChar" -and
     $package -notmatch "\.Replace\('/', '\\\\'\)")
if ($pathResolverFunction.Success) {
    . ([scriptblock]::Create($pathResolverFunction.Value))
    $pathProbe = Resolve-PackagePath `
        ([IO.Path]::GetTempPath()) `
        'deploy/client-bundle/workflows/合同审查.yaml'
    Check 'package path resolver preserves nested Unicode package paths' `
        ((Split-Path -Leaf $pathProbe) -eq '合同审查.yaml' -and
         $pathProbe -match 'workflows')
}
$packageProbe = Join-Path ([IO.Path]::GetTempPath()) ("package-version-{0}" -f [guid]::NewGuid().ToString('N'))
try {
    New-Item -ItemType Directory -Path $packageProbe | Out-Null
    $cargo = Get-Content (Join-Path $repo 'pacgate-ai\Cargo.toml') -Raw
    $version = [regex]::Match($cargo, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
    $packageFixture = Join-Path $packageProbe 'fixture'
    & git clone --quiet --no-local $repo $packageFixture
    if ($LASTEXITCODE -ne 0) {
        throw 'could not clone package fixture'
    }
    Copy-Item -LiteralPath $packagePath `
        -Destination (Join-Path $packageFixture 'scripts\package-bundle.ps1') -Force
    $unicodeWorkflow = Join-Path $packageFixture 'deploy\client-bundle\workflows\合同审查.yaml'
    Set-Content -LiteralPath $unicodeWorkflow -Value 'name: Contract review' -Encoding UTF8
    & git -C $packageFixture add scripts/package-bundle.ps1 `
        deploy/client-bundle/workflows/合同审查.yaml
    & git -C $packageFixture `
        -c user.name=Pacgate-Test `
        -c user.email=pacgate-test@invalid `
        commit --quiet --allow-empty -m 'test package provenance'
    if ($LASTEXITCODE -ne 0) {
        throw 'could not commit current package script in fixture'
    }

    $fixtureHead = (& git -C $packageFixture rev-parse --short=12 HEAD).Trim()
    $expectedArtifact = "$version-git-$fixtureHead"
    $releaseLookingZip = Join-Path $packageProbe "pacgate-client-bundle-v$version.zip"
    $releaseLookingLog = Join-Path $packageProbe 'release-looking.log'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass `
        -File (Join-Path $packageFixture 'scripts\package-bundle.ps1') `
        -Version $version -OutFile $releaseLookingZip *> $releaseLookingLog
    $releaseLookingExit = $LASTEXITCODE
    Check 'unreleased package refuses a release-looking output filename' `
        ($releaseLookingExit -ne 0 -and -not (Test-Path $releaseLookingZip)) `
        (Get-Content -LiteralPath $releaseLookingLog -Raw)

    $packageZip = Join-Path $packageProbe "pacgate-client-bundle-v$expectedArtifact.zip"
    $packageLog = Join-Path $packageProbe 'qualified-package.log'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass `
        -File (Join-Path $packageFixture 'scripts\package-bundle.ps1') `
        -Version $version -OutFile $packageZip *> $packageLog
    $packageExit = $LASTEXITCODE
    if ($packageExit -eq 0) {
        $packageExtract = Join-Path $packageProbe 'bundle'
        Expand-Archive -LiteralPath $packageZip -DestinationPath $packageExtract -Force
        $embeddedVersion = (Get-Content -LiteralPath (Join-Path $packageExtract 'VERSION') -Raw).Trim()
        Check 'explicit package version preserves unreleased HEAD provenance' `
            ($embeddedVersion -eq $expectedArtifact) `
            "embedded '$embeddedVersion', expected '$expectedArtifact'"
        Check 'package preserves tracked directory layout at the bundle root' `
            ((Test-Path (Join-Path $packageExtract 'nginx\default.conf')) -and
             (Test-Path (Join-Path $packageExtract 'workflows\archive_collection.yaml')) -and
             (Test-Path (Join-Path $packageExtract 'workflows\合同审查.yaml')))
    } else {
        Check 'explicit package version preserves unreleased HEAD provenance' $false `
            (Get-Content -LiteralPath $packageLog -Raw)
    }

    & git -C $packageFixture tag -f "v$version" HEAD
    Add-Content -LiteralPath (Join-Path $packageFixture 'deploy\client-bundle\.env.example') `
        '# tagged-dirty package regression probe'
    $taggedZip = Join-Path $packageProbe "pacgate-client-bundle-v$version.zip"
    $dirtyLog = Join-Path $packageProbe 'tagged-dirty.log'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass `
        -File (Join-Path $packageFixture 'scripts\package-bundle.ps1') `
        -Version $version -OutFile $taggedZip *> $dirtyLog
    $dirtyExit = $LASTEXITCODE
    Check 'tagged package refuses dirty packaged inputs' `
        ($dirtyExit -ne 0 -and -not (Test-Path $taggedZip)) `
        (Get-Content -LiteralPath $dirtyLog -Raw)

    & git -C $packageFixture checkout -- deploy/client-bundle/.env.example
    $ignoredSecret = Join-Path $packageFixture 'deploy\client-bundle\workflows\.env'
    Set-Content -LiteralPath $ignoredSecret -Value 'PAG_GATE_SHOULD_NOT_SHIP=secret' -Encoding ASCII
    $ignoredLog = Join-Path $packageProbe 'ignored-nested.log'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass `
        -File (Join-Path $packageFixture 'scripts\package-bundle.ps1') `
        -Version $version -OutFile $taggedZip *> $ignoredLog
    $ignoredExit = $LASTEXITCODE
    $ignoredExtract = Join-Path $packageProbe 'ignored-bundle'
    if ($ignoredExit -eq 0 -and (Test-Path $taggedZip)) {
        Expand-Archive -LiteralPath $taggedZip -DestinationPath $ignoredExtract -Force
    }
    $shippedIgnoredEnv = if (Test-Path $ignoredExtract) {
        @(Get-ChildItem -LiteralPath $ignoredExtract -Recurse -Force -File |
            Where-Object { $_.Name -eq '.env' })
    } else {
        @()
    }
    Check 'tagged package excludes ignored nested secrets' `
        ($ignoredExit -eq 0 -and $shippedIgnoredEnv.Count -eq 0) `
        (Get-Content -LiteralPath $ignoredLog -Raw)
} catch {
    Check 'explicit package version preserves unreleased HEAD provenance' $false $_.Exception.Message
} finally {
    Remove-Item -LiteralPath $packageProbe -Recurse -Force -ErrorAction SilentlyContinue
}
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
