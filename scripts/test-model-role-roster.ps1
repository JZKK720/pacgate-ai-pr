# Verifies the 2026-12 cloud model roles without changing the local Nemotron
# Mid/Low workflow tiers.

$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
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

$core = Get-Content (Join-Path $repo 'pacgate-ai\crates\pacgate-core\src\lib.rs') -Raw
$prod = Get-Content (Join-Path $repo 'deploy\client-bundle\compose.prod.yaml') -Raw
$bundle = Get-Content (Join-Path $repo 'deploy\client-bundle\compose.bundle.yaml') -Raw
$qmConfig = Get-Content (Join-Path $repo 'deploy\qm-pacgate\qm.config.jsonc') -Raw
$qmCompose = Get-Content (Join-Path $repo 'deploy\qm-pacgate\compose.qm.yaml') -Raw
$provider = Get-Content (Join-Path $repo 'deploy\qm-pacgate\register-ollama-provider.ps1') -Raw
$installer = Get-Content (Join-Path $repo 'deploy\client-bundle\install.ps1') -Raw

Check 'Rust Main fallback is Inkling Small' `
    ($core -match 'pub const DEFAULT_MAIN_TAG:[^=]*=\s*"inkling-2-small:cloud"')
Check 'production compose Main fallback is Inkling Small' `
    ($prod -match 'PACGATE_MODEL_MAIN:\s*\$\{PACGATE_MODEL_MAIN:-inkling-2-small:cloud\}')
Check 'bundle compose Main fallback is Inkling Small' `
    ($bundle -match 'PACGATE_MODEL_MAIN:\s*\$\{PACGATE_MODEL_MAIN:-inkling-2-small:cloud\}')

Check 'QM primary model is Inkling Small in config' `
    ($qmConfig -match '"PI_MODEL"\s*:\s*"inkling-2-small:cloud"')
Check 'QM primary model is Inkling Small in compose' `
    ($qmCompose -match 'PI_MODEL:\s*\$\{PI_MODEL:-inkling-2-small:cloud\}')

foreach ($key in @('PI_DETECT_MODEL', 'PI_TITLE_MODEL', 'PI_JUDGE_MODEL')) {
    Check "QM $key uses MiniMax utility in config" `
        ($qmConfig -match ('"' + [regex]::Escape($key) + '"\s*:\s*"minimax-m3\.1-flash:cloud"'))
    Check "QM $key uses MiniMax utility in compose" `
        ($qmCompose -match ([regex]::Escape($key) + ':\s*\$\{' + [regex]::Escape($key) + ':-minimax-m3\.1-flash:cloud\}'))
}

Check 'QM provider default/base model is Inkling Small' `
    ($provider -match '\[string\]\$Model\s*=\s*''inkling-2-small:cloud''')

$registered = @('inkling-2-small:cloud', 'minimax-m3.1-flash:cloud', 'deepseek-v4.1-flash:1214-cloud', 'glm-5.4:cloud', 'kimi-k3.2-flash:cloud')
foreach ($tag in $registered) {
    Check "QM provider keeps $tag registered" `
        ($provider -match [regex]::Escape($tag))
}

# 2027-01-01: Kimi K3.2 Flash picker entry must carry the reasoning-off guard and
# be pre-pulled (cloud :cloud tags cost 0 local GB; unlisted tags 404 on fresh
# machines if install.ps1 does not pull them).
$dfCfg = Get-Content (Join-Path $repo 'deploy\client-bundle\deer-flow-config.yaml') -Raw
$bakedCfg = Get-Content (Join-Path $repo 'deploy\deer-flow-pacgate\config.yaml') -Raw
$testProfileCfg = Get-Content (Join-Path $repo 'deploy\client-bundle\deer-flow-config.test-profile.yaml') -Raw
$prepull = Get-Content (Join-Path $repo 'deploy\client-bundle\ollama-models.txt') -Raw
foreach ($pair in @(@('compact', $dfCfg), @('test-profile', $testProfileCfg), @('image-baked', $bakedCfg))) {
    $label = $pair[0]; $cfgText = $pair[1]
    Check "deer-flow $label config offers kimi-k3.2-flash-cloud" `
        ($cfgText -match '(?m)^  - name: kimi-k3\.2-flash-cloud\s*$')
    $kimiBlock = [regex]::Match($cfgText, '(?ms)^  - name: kimi-k3\.2-flash-cloud\s*$.*?(?=^  - name:|^[A-Za-z_]+:|\z)').Value
    Check "deer-flow $label kimi entry binds kimi-k3.2-flash:cloud" `
        ($kimiBlock -match '(?m)^    model: kimi-k3\.2-flash:cloud\s*$')
    Check "deer-flow $label kimi entry suppresses thinking when disabled" `
        ($kimiBlock -match '(?m)^      reasoning_effort: none\s*$')
}
Check 'ollama-models.txt pre-pulls kimi-k3.2-flash:cloud' `
    ($prepull -match '(?m)^kimi-k3\.2-flash:cloud\s*$')

Check 'legacy update reconciles the live QM provider registry' `
    ($installer -match 'register-ollama-provider\.ps1')
Check 'legacy update selects Inkling as the QM org base model' `
    ($installer -match 'register-ollama-provider\.ps1' -and
     $installer -match '-Model\s+''inkling-2-small:cloud''')

Check 'QM provider script also syncs the Web UI picker allowlist (webui-models)' `
    ($provider -match '/webui-models' -and $provider -match '\$pickerIds')

Check 'Nemotron remains pacgate-api Mid' `
    ($core -match 'pub const DEFAULT_MID_TAG:[^=]*=\s*"nemotron-3\.5-bolt:e4b-q8_0"')
Check 'Nemotron remains pacgate-api Low' `
    ($core -match 'pub const DEFAULT_LOW_TAG:[^=]*=\s*"nemotron-3\.5-bolt:e4b-q8_0"')

Write-Host ("RESULT: {0} failure(s)" -f $failures)
if ($failures -ne 0) { exit 1 }
