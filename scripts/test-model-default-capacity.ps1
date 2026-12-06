# Proves the models[0] capacity stop in deploy/client-bundle/install.ps1 works.
#
# WHY THIS IS A GATE AND NOT A HARNESS
#
# The install-time check is the ONLY thing that turns "this host cannot load the
# default model" into a stop. B0 in test-aipc-capacity-fit.ps1 makes it visible,
# but a warning does not stop an install, and a client never reads the suite.
#
# The failure it prevents, measured 2026-10-05 on a 4 GB Radeon 8060S: the shipped
# `models[0]` was nemotron-3.5-bolt:e4b-q8_0 at 9.8 GB. `ollama pull` succeeded,
# `ollama list` showed it, every install step printed [OK], and the stack failed
# three stages later on the first agent run. `ollama ps` was never consulted, and
# the tracked config does not read PACGATE_MODEL_*, so `.env` could not retarget it.
#
# WHAT IS ASSERTED
#   1. a host that FITS proceeds                   (no false alarm on good hardware)
#   2. a host that does NOT fit STOPS with exit 1  (options C, the shipped posture)
#   3. -AllowCloudDefault promotes an ACTIVE :cloud entry and proceeds (options B,
#      explicitly opt-in - a client never starts sending prompts off-machine by
#      default)
#   4. -AllowCloudDefault with no promotable entry FAILS rather than pretending
#
# The functions are LOADED FROM install.ps1, not restated here, so this cannot
# drift from what runs on a client machine.
#
# Exit codes: 0 = all paths behave; 1 = a path is wrong; 2 = cannot check.

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

$installer = 'deploy/client-bundle/install.ps1'
if (-not (Test-Path $installer)) {
    Write-Host "SKIP: $installer not found" -ForegroundColor Yellow
    exit 2
}

$PowerShellLauncher = if (Get-Command pwsh -ErrorAction SilentlyContinue) {
    (Get-Command pwsh -ErrorAction Stop).Source
} else {
    (Get-Command powershell.exe -ErrorAction Stop).Source
}
$QmPowerShell = $PowerShellLauncher

$script:passed = 0
$script:failed = 0
function Check($n, $ok, $d) {
    if ($ok) { $script:passed++; Write-Host "  [PASS] $n" -ForegroundColor Green }
    else { $script:failed++; Write-Host "  [FAIL] $n" -ForegroundColor Red; if ($d) { Write-Host "         $d" -ForegroundColor DarkGray } }
}

Write-Host '=== models[0] capacity gate (install-time stop) ==='

$src = Get-Content $installer -Raw
$capacityGate = Join-Path (Resolve-Path 'scripts') 'test-aipc-capacity-fit.ps1'
$profileRenderer = Join-Path (Resolve-Path 'deploy/client-bundle') 'render-model-profile.ps1'
$profileConfig = Join-Path ([System.IO.Path]::GetTempPath()) ("capacity-aipc32-{0}.yaml" -f [guid]::NewGuid().ToString('N'))

Check 'capacity script records Qwen4 36 GB' `
    ((Get-Content $capacityGate -Raw) -match "'qwen4:35b-a3b'\s*=\s*36(\.0)?")
Check 'capacity script records Inkling Mini 19 GB' `
    ((Get-Content $capacityGate -Raw) -match "'inkling-2-mini:26b-a5b'\s*=\s*19(\.0)?")

try {
    & $PowerShellLauncher `
        -NoProfile -File $profileRenderer `
        -Profile Aipc32 `
        -SourceConfig 'deploy/client-bundle/deer-flow-config.yaml' `
        -OutputPath $profileConfig
    if (-not (Test-Path $profileConfig)) {
        throw 'Aipc32 profile was not rendered'
    }

    $mixedCases = @(
        @{ Name = '32 GB RAM + 16 GB VRAM accepts Qwen4 with explicit offload';
           Ram = 32; AllowMixed = $true; Verdict = 'FITS_WITH_OFFLOAD' },
        @{ Name = '16 GB RAM + 16 GB VRAM rejects Qwen4 even with offload enabled';
           Ram = 16; AllowMixed = $true; Verdict = 'OVER_CAP' },
        @{ Name = '32 GB RAM + 16 GB VRAM rejects Qwen4 when offload is not enabled';
           Ram = 32; AllowMixed = $false; Verdict = 'OVER_CAP' }
    )
    foreach ($case in $mixedCases) {
        $capacityArgs = @(
            '-NoProfile', '-File', $capacityGate,
            '-Config', $profileConfig,
            '-VramGB', '16',
            '-SystemRamGB', "$($case.Ram)",
            '-ReservedSystemRamGB', '8'
        )
        if ($case.AllowMixed) { $capacityArgs += '-AllowMixedResidency' }
        $capacityOutput = & $PowerShellLauncher `
            @capacityArgs 2>&1 | Out-String
        Check $case.Name `
            ($capacityOutput -match ("models\[0\].*" + [regex]::Escape($case.Verdict))) `
            (($capacityOutput -split "`n" | Where-Object { $_.Trim() } | Select-Object -Last 4) -join ' | ')
    }
}
catch {
    Check 'mixed-residency capacity scenarios execute' $false $_.Exception.Message
}
finally {
    if (Test-Path $profileConfig) { Remove-Item $profileConfig -Force }
}

# An extracted scriptblock does not inherit install.ps1's $PSScriptRoot (it is an
# automatic variable, empty inside ::Create), so substitute the real path as a
# literal. The shipped path arithmetic is therefore still what gets exercised.
$bundleDir = (Resolve-Path 'deploy/client-bundle').Path.Replace("'", "''")
$aipcProfilePath = Join-Path (Resolve-Path 'deploy/client-bundle') 'deer-flow-config.aipc-32g.yaml'
$aipcProfileCreated = $false
if (-not (Test-Path $aipcProfilePath)) {
    & $PowerShellLauncher `
        -NoProfile -File (Join-Path $bundleDir 'render-model-profile.ps1') `
        -Profile Aipc32 `
        -SourceConfig (Join-Path $bundleDir 'deer-flow-config.yaml') `
        -OutputPath $aipcProfilePath
    $aipcProfileCreated = $true
}
foreach ($n in @('Get-ClientBundleRepoRoot', 'Get-DiscreteVramGiB', 'Get-TotalPhysicalMemoryGiB', 'Invoke-WithNativeStderr', 'Confirm-ModelCapacityGate')) {
    $m = [regex]::Match($src, "(?ms)^function $n\b.*?^\}")
    if (-not $m.Success) { Check "function $n is present in install.ps1" $false 'cannot load the shipped function'; continue }
    . ([scriptblock]::Create($m.Value.Replace('$PSScriptRoot', "'$bundleDir'")))
}

$driveRootBundle = Join-Path 'C:\' ("pacgate-capacity-{0}" -f [guid]::NewGuid().ToString('N'))
try {
    $driveRootScripts = Join-Path $driveRootBundle 'scripts'
    New-Item -ItemType Directory -Path $driveRootScripts -Force | Out-Null
    @'
param([int]$VramGB, [string]$Config)
"  [PASS] models[0] -> nemotron-3.5-bolt:e4b-q8_0 (9.8 GB) : FITS_VRAM"
Set-Content -LiteralPath (Join-Path (Split-Path -Parent $Config) 'gate-ran.txt') -Value 'yes'
'@ | Set-Content -LiteralPath (Join-Path $driveRootScripts 'test-aipc-capacity-fit.ps1') -Encoding UTF8
    Set-Content -LiteralPath (Join-Path $driveRootBundle 'deer-flow-config.yaml') `
        -Value 'models: []' -Encoding UTF8
    $EffectiveModelProfile = 'Compact'
    $AllowCloudDefault = $false
    function Get-DiscreteVramGiB { return 16 }
    Confirm-ModelCapacityGate `
        -BundleRoot $driveRootBundle `
        -ConfigPath (Join-Path $driveRootBundle 'deer-flow-config.yaml')
    Check 'installer capacity gate runs from a bundle directly below a drive root' `
        (Test-Path (Join-Path $driveRootBundle 'gate-ran.txt'))
} catch {
    Check 'installer capacity gate runs from a bundle directly below a drive root' $false `
        $_.Exception.Message
} finally {
    Remove-Item -LiteralPath $driveRootBundle -Recurse -Force -ErrorAction SilentlyContinue
}

# The functions exit the process on failure, so each scenario runs in its own
# child. That is deliberate: the shipped behaviour IS "stop the install", and
# simulating it in-process would test a copy rather than the thing that ships.
$scenarios = @(
    @{ N = 'a host that fits proceeds';                         Profile='Compact'; Vram = 16; Ram = 32; Allow = $false; Expect = 0
       Want = 'default model fits' }
    @{ N = 'a host that cannot fit the default model STOPS';    Profile='Compact'; Vram = 4;  Ram = 32; Allow = $false; Expect = 1
       Want = 'the shipped default model cannot load on this host' }
    @{ N = '-AllowCloudDefault promotes an active :cloud entry'; Profile='Compact'; Vram = 4; Ram = 32; Allow = $true;  Expect = 0
       Want = 'default promoted to' }
    @{ N = 'Aipc32 on 32 GB RAM accepts Qwen4 offload';         Profile='Aipc32'; Vram = 16; Ram = 32; Allow = $false; Expect = 0
       Want = 'explicit mixed-residency budget' }
    @{ N = 'Aipc32 on 16 GB RAM refuses Qwen4';                 Profile='Aipc32'; Vram = 16; Ram = 16; Allow = $false; Expect = 1
       Want = 'local master cannot fit' }
)

$scratch = Join-Path ([System.IO.Path]::GetTempPath()) ("capgate-{0}.ps1" -f [guid]::NewGuid().ToString('N'))
try {
    foreach ($s in $scenarios) {
        $vram = $s.Vram
        $ram = $s.Ram
        $allow = if ($s.Allow) { '$true' } else { '$false' }
        $body = @"
`$ErrorActionPreference = 'Stop'
Set-Location '$((Get-Location).Path.Replace("'", "''"))'
`$src = Get-Content '$($installer.Replace("'", "''"))' -Raw
foreach (`$n in @('Get-ClientBundleRepoRoot','Get-DiscreteVramGiB','Get-TotalPhysicalMemoryGiB','Invoke-WithNativeStderr','Confirm-ModelCapacityGate')) {
    `$m = [regex]::Match(`$src, "(?ms)^function `$n\b.*?^\}")
    . ([scriptblock]::Create(`$m.Value.Replace('`$PSScriptRoot', "'$bundleDir'")))
}
`$QmPowerShell = '$QmPowerShell'
`$AllowCloudDefault = $allow
`$EffectiveModelProfile = '$($s.Profile)'
function Get-DiscreteVramGiB { return $vram }
function Get-TotalPhysicalMemoryGiB { return $ram }
Confirm-ModelCapacityGate
exit 0
"@
        Set-Content -LiteralPath $scratch -Value $body -Encoding UTF8
        $previousErrorActionPreference = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            $out = & $QmPowerShell -NoProfile -ExecutionPolicy Bypass -File $scratch 2>&1 | Out-String
            $exit = $LASTEXITCODE
        } finally {
            $ErrorActionPreference = $previousErrorActionPreference
        }
        Check $s.N ($exit -eq $s.Expect -and $out -match [regex]::Escape($s.Want)) `
            "expected exit $($s.Expect) and '$($s.Want)'; got exit $exit. output: $(($out -split "`n" | Where-Object { $_.Trim() } | Select-Object -Last 2) -join ' | ')"
    }
}
finally {
    if (Test-Path $scratch) { Remove-Item $scratch -Force }
    if ($aipcProfileCreated -and (Test-Path $aipcProfilePath)) {
        Remove-Item $aipcProfilePath -Force
    }
}

# 4. The opt-in must not silently succeed when there is nothing to promote. A
#    generator that answers "not promotable" has to become a STOP, or the install
#    continues with a default that still cannot load - the original defect.
Check '-AllowCloudDefault does not claim success without a promotable entry' `
    ($src -match 'no active :cloud entry could be promoted' -and
     $src -match "throw '-AllowCloudDefault") `
    'the no-promotable-entry branch must throw instead of printing success and continuing'

# The flag must be OPT-IN. If it defaulted on, every small-GPU client would start
# sending prompts to ollama.com without anyone deciding that.
Check '-AllowCloudDefault is opt-in, not the default posture' `
    ($src -match '(?ms)param\(.*?\[switch\]\$AllowCloudDefault') `
    'the switch must be declared in param() and default to false'

Check 'Aipc32 capacity check passes its generated config' `
    ($src -match "deer-flow-config\.aipc-32g\.yaml" -and $src -match '-Config')
Check 'Aipc32 capacity check passes total system RAM' `
    ($src -match 'Get-TotalPhysicalMemoryGiB' -and $src -match '-SystemRamGB')
Check 'Aipc32 capacity check explicitly enables mixed residency' `
    ($src -match '-AllowMixedResidency')
Check 'packaged installer has a bundle-local capacity gate fallback' `
    ($src -match 'test-aipc-capacity-fit\.ps1' -and
     $src -match '\$BundleRoot.*scripts.*test-aipc-capacity-fit\.ps1')
Check 'client bundle packages the capacity gate' `
    ((Get-Content 'scripts/package-bundle.ps1' -Raw) -match 'scripts[/\\]test-aipc-capacity-fit\.ps1')

$thinkingProbe = Get-Content 'scripts/probe-thinking-suppression.ps1' -Raw
Check 'thinking probe supports explicit mixed residency' `
    ($thinkingProbe -match '\[switch\]\$AllowMixedResidency')
Check 'thinking probe does not refuse offload-fit models in mixed mode' `
    ($thinkingProbe -match '\$AllowMixedResidency.*\$needGB\s*-gt\s*\$free|!\$AllowMixedResidency.*\$needGB\s*-gt\s*\$free')

$bundleRoot = Join-Path ([IO.Path]::GetTempPath()) ("capacity-bundle-layout-{0}" -f [guid]::NewGuid().ToString('N'))
try {
    $bundleScripts = Join-Path $bundleRoot 'scripts'
    New-Item -ItemType Directory -Path $bundleScripts -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $bundleRoot 'openviking') -Force | Out-Null
    Copy-Item $capacityGate (Join-Path $bundleScripts 'test-aipc-capacity-fit.ps1') -Force
    foreach ($file in @(
        'deer-flow-config.yaml',
        'compose.prod.yaml',
        'compose.bundle.yaml',
        'ollama-models.txt'
    )) {
        Copy-Item (Join-Path 'deploy/client-bundle' $file) (Join-Path $bundleRoot $file) -Force
    }
    Copy-Item 'deploy/client-bundle/openviking/ov.conf.template' `
        (Join-Path $bundleRoot 'openviking/ov.conf.template') -Force
    $bundleCapacity = & $PowerShellLauncher -NoProfile -File `
        (Join-Path $bundleScripts 'test-aipc-capacity-fit.ps1') `
        -VramGB 16 -Strict -Report 2>&1 | Out-String
    Check 'packaged capacity gate parses models[0] from extracted bundle layout' `
        ($bundleCapacity -match 'models\[0\].*FITS_VRAM' -and
         $bundleCapacity -notmatch 'no active models\[0\] parsed')
    Check 'packaged capacity gate reads compose/prepull/OpenViking from bundle root' `
        ($bundleCapacity -notmatch 'not found - cannot check B3' -and
         $bundleCapacity -notmatch 'ov\.conf\.template not found')
}
finally {
    Remove-Item $bundleRoot -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
Write-Host ("{0} passed, {1} failed" -f $script:passed, $script:failed)
if ($script:failed -gt 0) { exit 1 }
exit 0
