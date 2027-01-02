# Pacgate-ai client installer
# Usage: .\install.ps1                (first install)
#        .\install.ps1 -Update         (refresh repo, pull new images, restart)
#        .\install.ps1 -Update -SkipRepoPull
#                                      (update images only; leave the repo alone)
#
# -Update refreshes the repo working tree first (fast-forward only), because
# much of the runtime is bind-mounted from the repo. See deploy/AIPC-UPDATE-GAP-ANALYSIS.md.

param(
    [switch]$Update,
    [switch]$SkipRepoPull,
    # Proceed even when this host cannot load the shipped default model, by
    # promoting an already-active :cloud entry to models[0] (machine-local
    # override; the tracked config is not modified).
    #
    # This is deliberately opt-in. deer-flow's chat models are :cloud by accepted
    # decision, but a client install should never START sending prompts off the
    # machine by default - that is a decision the firm or its client signs off on,
    # not a fallback an installer picks because a GPU is small. Without this flag
    # an under-capacity host STOPS, with the fix printed.
    #
    # See deploy/AIPC-0.2.37-E2E-VERIFICATION.md 7.1 (options A/B/C).
    [switch]$AllowCloudDefault,
    # Select an explicit DeerFlow/OpenViking model profile. Omitted on -Update
    # preserves the profile already recorded in .env; a fresh omitted install
    # uses Compact.
    [ValidateSet('Compact', 'Aipc32')]
    [string]$ModelProfile,
    # Generate fresh PACGATE_JWT_SECRET / PACGATE_SANITIZER_KEY in an existing
    # .env that holds placeholder or weak values. Off by default: rotating JWT
    # invalidates every session, rotating the sanitizer key breaks cross-document
    # correlation of pseudonymised entities. On a fresh install (no .env) every
    # secret is generated without this flag - nothing exists to break.
    # PACGATE_API_PASSWORD, PACGATE_DB_PASSWORD and OPENVIKING_ROOT_API_KEY are
    # never auto-rotated (admin login hash in Postgres / Postgres role / ov.conf).
    [switch]$RotateSecrets,
    # Install the optional local decision engine (laya) as well. Off by default:
    # the image carries a 1.2 GB checkpoint and loads both English and Chinese
    # checkpoints at runtime, so it is a deliberate machine-sizing choice.
    #
    # ADDED 2026-11-29 because there was NO way to opt in. The logic below only
    # passed `--profile laya` when a laya container ALREADY existed, which on a
    # fresh machine it never does - so the flag was reachable only on a machine
    # that had already been given the flag. `pacgate_clause_risk` and
    # `pacgate_clause_flags` were permanently `available: false` on every clean
    # install, and the printed repair hint ("docker compose --profile laya up -d
    # laya") is the only path that worked.
    [switch]$WithLaya
)

$ErrorActionPreference = "Stop"

# Run a native command that may write to stderr WITHOUT the Windows built-in
# PowerShell 5.1 turning that stderr into a terminating error.
#
# THE DEFECT THIS EXISTS FOR (measured on this box, not theorised):
#   This script sets $ErrorActionPreference = "Stop" (above). On PowerShell 5.1,
#   ANY native command that writes to stderr becomes a TERMINATING error when a
#   redirection is attached - `2>&1`, `2>$null` and `*>` are ALL affected.
#   `docker compose up -d` writes its progress ("Volume ... Creating",
#   "Container ... Running") to stderr on EVERY run, so the installer died at
#   the compose-up step with a NativeCommandError and never reached the tenant
#   or admin bootstrap. PowerShell 7 does not do this, which is why a dev box
#   running pwsh never saw it and a client AIPC running the built-in shell did.
#
#   try/catch does NOT help: the error is caught, but the remainder of the try
#   block is skipped and any assignment in flight is silently lost. Verified.
#
# WHAT THIS DOES: lowers the preference to "Continue" for the duration of the
#   scriptblock so stderr is non-terminating, then restores it. $LASTEXITCODE is
#   preserved across the boundary, so the explicit exit-code checks that follow
#   still work. A `2>$null` capture is byte-identical to PowerShell 7's.
#
# WHAT THIS DOES NOT DO: it does not make a `2>&1 | Out-String` capture match
#   PowerShell 7 - PS 5.1 still injects NativeCommandError decoration into that
#   text. That is why the capture sites below use `2>$null`, never `2>&1`.
function Invoke-WithNativeStderr {
    param([Parameter(Mandatory = $true)][scriptblock]$Script)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try { & $Script } finally { $ErrorActionPreference = $previous }
}
$DataDir = ".\data"
$ModelProfileWasRequested = $PSBoundParameters.ContainsKey('ModelProfile')

# Resolve the PowerShell to run the two qm helper scripts with. pwsh 7 is
# PREFERRED (this dev box and the docs assume it), but a client AIPC is not
# guaranteed to have it and forcing an install just to stage qm was the wrong
# trade: all three scripts involved parse and run clean under built-in
# PowerShell 5.1 (verified with the language parser + the Out-File BOM fix in
# setup-qm.ps1). Fall back to whatever the host is already running.
#
# Get-Command pwsh also finds the WindowsApps ALIAS on a machine where PS7 is
# not actually installed; invoking that alias silently opens the Store. A
# version check cannot distinguish (a Store-installed PS7 reports 0.0.0.0
# through the alias), so the discriminator is the install shape itself: only a
# pwsh OUTSIDE WindowsApps is trusted; anything else falls back - and the
# fallback is verified-compatible, so a mis-detected PS7 costs nothing but the
# shell it would have used.
function Get-QmPowerShell {
    $pwsh = Get-Command pwsh -ErrorAction SilentlyContinue |
        Where-Object { $_.Source -notlike '*\WindowsApps\*' } |
        Select-Object -First 1
    if ($pwsh) { return 'pwsh' }
    return 'powershell'
}

function Get-EffectiveModelProfile {
    param(
        [string]$Requested,
        [string]$PersistedConfig
    )

    if ($Requested) { return $Requested }
    if ($PersistedConfig -match 'deer-flow-config\.aipc-32g\.yaml') {
        return 'Aipc32'
    }
    return 'Compact'
}

# Compute SHA-256 via .NET streaming rather than Get-FileHash: on Windows
# PowerShell 5.1 machines that also have PowerShell 7 installed, PSModulePath can
# point Get-FileHash's module autoload at PS 7's Microsoft.PowerShell.Utility,
# throwing "Get-FileHash is not recognized" mid-install (observed live on this
# machine during install.ps1 -Update at line 1537). Streaming also avoids loading
# multi-MB files into memory.
function Get-PacgateFileSha256 {
    param([Parameter(Mandatory = $true)][string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $fs = New-Object System.IO.FileStream((Resolve-Path -LiteralPath $Path).Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        return ([System.BitConverter]::ToString($sha.ComputeHash($fs)) -replace '-', '').ToUpperInvariant()
    } finally {
        $fs.Dispose()
        $sha.Dispose()
    }
}

function Get-ModelProfileEnvValues {
    param(
        [ValidateSet('Compact', 'Aipc32')]
        [string]$Profile,
        [bool]$Requested,
        [AllowEmptyString()]
        [string]$ExistingVlmModel = ''
    )

    $values = [ordered]@{}
    if ($Profile -eq 'Aipc32') {
        $values['DEER_FLOW_CONFIG_FILE'] = './deer-flow-config.aipc-32g.yaml'
        # OpenViking extraction VLM is Nemotron (9.8 GB) - the SAME tag as
        # ov.conf.template and Compact, so every machine renders the SAME ov.conf.
        # Qwen4 (36 GB) spilled across 16 GB AIPC dGPUs and stalled OpenViking
        # session_commit for 400-1500 s (measured on AIPC1 2026-12-31). Owner
        # decision 2027-01-01: both AIPCs get identical VLM/configs, not an
        # AIPC1-only override. Legacy qwen4 pins migrate here; a custom operator
        # VLM (e.g. a vision model other than qwen4:35b-a3b) is preserved on
        # ordinary -Update and only reset by an explicit -ModelProfile request.
        if ($Requested -or
            [string]::IsNullOrWhiteSpace($ExistingVlmModel) -or
            $ExistingVlmModel -eq 'qwen4:35b-a3b') {
            $values['OPENVIKING_VLM_MODEL'] = 'nemotron-3.5-bolt:e4b-q8_0'
        }
    }
    elseif ($Requested) {
        $values['DEER_FLOW_CONFIG_FILE'] = './deer-flow-config.yaml'
        $values['OPENVIKING_VLM_MODEL'] = ''
    }
    return $values
}

function Set-ClientEnvValue {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,
        [Parameter(Mandatory = $true)]
        [string]$Name,
        [AllowEmptyString()]
        [string]$Value
    )

    $sourceLines = [System.Collections.Generic.List[string]]::new()
    $sourceLines.AddRange([System.IO.File]::ReadAllLines((Resolve-Path $Path)))
    $outputLines = [System.Collections.Generic.List[string]]::new()
    $found = $false

    foreach ($line in $sourceLines) {
        if ($line -match ("^\s*" + [regex]::Escape($Name) + "\s*=")) {
            if (-not $found) {
                $outputLines.Add("$Name=$Value")
                $found = $true
            }
            continue
        }
        $outputLines.Add($line)
    }
    if (-not $found) { $outputLines.Add("$Name=$Value") }

    [System.IO.File]::WriteAllLines(
        (Resolve-Path $Path),
        $outputLines,
        [System.Text.UTF8Encoding]::new($false)
    )
}

function Update-KnownLegacyModelPin {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,
        [Parameter(Mandatory = $true)]
        [string]$Name,
        [Parameter(Mandatory = $true)]
        [string[]]$LegacyValues,
        [Parameter(Mandatory = $true)]
        [string]$TargetValue
    )

    if (-not (Test-Path -LiteralPath $Path)) { return $false }
    $text = [System.IO.File]::ReadAllText((Resolve-Path $Path))
    $match = [regex]::Match(
        $text,
        "(?m)^\s*$([regex]::Escape($Name))\s*=\s*(.*?)\s*$"
    )
    if (-not $match.Success) { return $false }

    $current = $match.Groups[1].Value.Trim().Trim('"').Trim("'")
    if ($LegacyValues -notcontains $current) { return $false }

    Set-ClientEnvValue -Path $Path -Name $Name -Value $TargetValue
    return $true
}

function Get-OpenVikingDesiredConfig {
    param(
        [Parameter(Mandatory = $true)]
        [string]$TemplatePath,
        [AllowEmptyString()]
        [string]$RootApiKey = '',
        [AllowEmptyString()]
        [string]$PostgresPassword = '',
        [AllowEmptyString()]
        [string]$VlmModel = ''
    )

    $conf = Get-Content $TemplatePath -Raw -Encoding UTF8
    if ($RootApiKey) {
        $conf = $conf.Replace('${OPENVIKING_ROOT_API_KEY}', $RootApiKey)
    }
    if ($PostgresPassword) {
        $conf = $conf.Replace('${POSTGRES_PASSWORD}', $PostgresPassword)
    }
    if ($VlmModel -and $VlmModel -notmatch '^change-me') {
        $conf = [regex]::Replace(
            $conf,
            '("vlm"\s*:\s*\{[^}]*?"model"\s*:\s*)"[^"]+"',
            '${1}"' + $VlmModel + '"',
            [System.Text.RegularExpressions.RegexOptions]::Singleline
        )
    }
    return $conf
}

function Merge-OpenVikingConfig {
    param(
        [Parameter(Mandatory)] [psobject] $Existing,
        [Parameter(Mandatory)] [psobject] $Desired,
        [string] $Path = ''
    )

    foreach ($property in $Desired.PSObject.Properties) {
        $childPath = if ($Path) { "$Path.$($property.Name)" } else { $property.Name }
        if ($childPath -eq 'server.root_api_key' -and
            $Existing.PSObject.Properties[$property.Name]) {
            continue
        }

        $existingProperty = $Existing.PSObject.Properties[$property.Name]
        if ($property.Value -is [psobject] -and
            $property.Value.PSObject.Properties.Count -gt 0 -and
            $existingProperty -and
            $existingProperty.Value -is [psobject]) {
            $null = Merge-OpenVikingConfig `
                -Existing $existingProperty.Value `
                -Desired $property.Value `
                -Path $childPath
        }
        elseif ($existingProperty) {
            $existingProperty.Value = $property.Value
        }
        else {
            Add-Member -InputObject $Existing -MemberType NoteProperty `
                -Name $property.Name -Value $property.Value
        }
    }
    return $Existing
}
$QmPowerShell = Get-QmPowerShell

# Discrete VRAM in GiB for THIS host, or 0 when the registry cannot answer.
#
# Extracted from the tier resolver below so that the model-capacity gate and the
# tier decision read the SAME number. Two detectors that disagree is how a stack
# earns a tier it cannot run - the exact class of defect the capacity gate exists
# for, so this must stay one implementation.
#
# The registry key is used, NOT Win32_VideoController.AdapterRAM: AdapterRAM is a
# 32-bit field and saturates at 4 GiB, so an 8 GB or 16 GB card reports the same
# 4 GiB a small one does.
#
# A unified-memory iGPU reports an enormous value here (96 GiB on the dev box)
# that is NOT usable for co-residency. Above 64 GiB it is a carve-out, not a
# card, so it is ignored - the tier logic then falls back to system memory. That
# keeps the dev box working without pretending its iGPU is a 96 GB accelerator.
function Get-DiscreteVramGiB {
    $vram = 0
    $ignored = @()
    try {
        $cls = 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
        Get-ChildItem $cls -ErrorAction SilentlyContinue |
            Where-Object { $_.PSChildName -match '^\d{4}$' } |
            ForEach-Object {
                $p = Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue
                $raw = $p.'HardwareInformation.qwMemorySize'
                if ($raw -and [int64]$raw -gt 0) {
                    $g = [math]::Round([int64]$raw / 1GB, 1)
                    # Ignore UMA carve-outs, which report a slice of system RAM rather
                    # than dedicated VRAM.
                    #
                    # WAS `-lt 64`, a strict upper bound, and this machine is exactly
                    # the case it broke: an AMD Radeon 8060S reports qwMemorySize =
                    # 68719476736 = 64.0 GiB exactly, so `64.0 -lt 64` is false and the
                    # card was DISCARDED as a carve-out. The caller then failed with
                    # "no discrete VRAM was detected" - a message that asserts nothing
                    # was found when in fact something was found and thrown away. An
                    # installer that cannot tell "no GPU" from "GPU I rejected" sends
                    # the operator looking for hardware that is already there.
                    #
                    # The boundary is now inclusive: a carve-out reports a slice of
                    # system RAM, and no client box has 64 GiB of it to carve. Rejected
                    # values are reported by the caller rather than silently dropped.
                    if ($g -le 64) {
                        $vram = [math]::Max($vram, $g)
                    } else {
                        $ignored += [pscustomobject]@{ Adapter = $p.DriverDesc; GiB = $g }
                    }
                }
            }
    } catch { }
    if ($ignored.Count -gt 0 -and $vram -le 0) {
        Write-Host ("[WARN] ignored VRAM reading(s) too large to be dedicated: " +
            (($ignored | ForEach-Object { "$($_.Adapter) = $($_.GiB) GiB" }) -join '; ')) -ForegroundColor Yellow
    }
    return $vram
}

function Get-TotalPhysicalMemoryGiB {
    try {
        $computer = Get-CimInstance Win32_ComputerSystem -ErrorAction Stop
        if ($computer.TotalPhysicalMemory -gt 0) {
            return [math]::Round([double]$computer.TotalPhysicalMemory / 1GB, 1)
        }
    } catch { }
    return 0
}

function Get-ClientBundleRepoRoot {
    param([string]$BundleRoot = $PSScriptRoot)

    if ([string]::IsNullOrWhiteSpace($BundleRoot)) { return $null }
    $deployRoot = Split-Path -Parent $BundleRoot
    if ([string]::IsNullOrWhiteSpace($deployRoot) -or
        (Split-Path -Leaf $deployRoot) -ine 'deploy') {
        return $null
    }
    return (Split-Path -Parent $deployRoot)
}

# Resolve the selected model's hardware fit before any profile value is persisted.
function Confirm-ModelCapacityGate {
    param(
        [string]$BundleRoot = $PSScriptRoot,
        [string]$ConfigPath
    )

    $isAipcProfile = $EffectiveModelProfile -eq 'Aipc32'
    $gateCandidates = @((Join-Path $BundleRoot 'scripts/test-aipc-capacity-fit.ps1'))
    $repoRoot = Get-ClientBundleRepoRoot -BundleRoot $BundleRoot
    if ($repoRoot) {
        $gateCandidates += (Join-Path $repoRoot 'scripts/test-aipc-capacity-fit.ps1')
    }
    $gate = $gateCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $gate) {
        if ($isAipcProfile) {
            throw 'Aipc32 requires test-aipc-capacity-fit.ps1, but neither the repo nor bundle copy exists.'
        }
        Write-Host '[WARN] capacity gate not found - skipping the models[0] check' -ForegroundColor Yellow
        return
    }

    $vram = Get-DiscreteVramGiB
    if ($vram -le 0) {
        if ($isAipcProfile) {
            throw 'Aipc32 requires a readable discrete dGPU capacity, but no discrete VRAM was detected.'
        }
        Write-Host '[WARN] could not read discrete VRAM - skipping the models[0] check' -ForegroundColor Yellow
        return
    }

    if (-not $ConfigPath) {
        $ConfigPath = if ($isAipcProfile) {
            Join-Path $BundleRoot 'deer-flow-config.aipc-32g.yaml'
        } else {
            Join-Path $BundleRoot 'deer-flow-config.yaml'
        }
    }
    $gateArgs = @('-VramGB', ([int][math]::Ceiling($vram)), '-Config', $ConfigPath)
    $systemRam = 0
    if ($isAipcProfile) {
        $systemRam = Get-TotalPhysicalMemoryGiB
        if ($systemRam -le 0) {
            throw 'Aipc32 requires OS-visible system RAM for the mixed-residency check, but it could not be read.'
        }
        $gateArgs += @(
            '-SystemRamGB', ([int][math]::Floor($systemRam)),
            '-AllowMixedResidency'
        )
    }

    $out = (Invoke-WithNativeStderr {
        & $QmPowerShell -NoProfile -ExecutionPolicy Bypass -File $gate @gateArgs 2>$null
    } | Out-String)
    $gateExit = $LASTEXITCODE
    if ($gateExit -ne 0 -or [string]::IsNullOrWhiteSpace($out)) {
        if ($isAipcProfile) {
            throw "Aipc32 capacity could not be verified (exit $gateExit)."
        }
        Write-Host "[WARN] the capacity gate did not answer (exit $gateExit) - models[0] fit is UNVERIFIED on this host" -ForegroundColor Yellow
        return
    }

    $b0 = @($out -split "`n" | Where-Object { $_ -match 'models\[0\].*OVER_CAP' })
    if ($b0.Count -eq 0) {
        if ($isAipcProfile) {
            Write-Host "[OK] default model fits this $vram GB dGPU + $systemRam GB RAM host via the explicit mixed-residency budget" -ForegroundColor Green
        } else {
            Write-Host "[OK] default model fits this $vram GB host" -ForegroundColor Green
        }
        return
    }

    $detail = ($b0 -join ' ').Trim()
    if ($isAipcProfile) {
        throw "the Aipc32 local master cannot fit this machine with the selected mixed-residency budget: $detail"
    }
    if (-not $AllowCloudDefault) {
        throw "the shipped default model cannot load on this host: $detail"
    }

    $override = if ($repoRoot) {
        Join-Path $repoRoot 'scripts/regen-local-model-override.py'
    } else {
        $null
    }
    if (-not $override -or -not (Test-Path $override)) {
        throw '-AllowCloudDefault was passed but scripts/regen-local-model-override.py is missing'
    }

    $cfgPath = Join-Path $BundleRoot 'deer-flow-config.yaml'
    $cloudEntries = @()
    $inModels = $false
    $name = $null
    foreach ($line in [System.IO.File]::ReadAllLines($cfgPath)) {
        if ($line -match '^models:\s*$') { $inModels = $true; continue }
        if ($inModels -and $line -match '^[A-Za-z_]') { break }
        if (-not $inModels) { continue }
        if ($line -match '^\s*-\s+name:\s*(\S+)\s*$') { $name = $Matches[1]; continue }
        if ($name -and $line -match '^\s*model:\s*(\S+)\s*$') {
            $tag = $Matches[1]
            if ($tag -match '(:|-)cloud$') {
                $cloudEntries += [pscustomobject]@{ Entry = $name; Tag = $tag }
            }
            $name = $null
        }
    }
    if ($cloudEntries.Count -eq 0) {
        throw '-AllowCloudDefault was passed but deer-flow-config.yaml has no active :cloud entry.'
    }

    $py = Get-Command python -ErrorAction SilentlyContinue
    if (-not $py) { $py = Get-Command py -ErrorAction SilentlyContinue }
    if (-not $py) { throw '-AllowCloudDefault was passed but no python/py interpreter was found' }

    foreach ($candidate in $cloudEntries) {
        $r = (Invoke-WithNativeStderr { & $py.Source $override --promote $candidate.Entry 2>$null } | Out-String)
        if ($LASTEXITCODE -eq 0) {
            Write-Host "[OK] default promoted to '$($candidate.Entry)' ($($candidate.Tag)) for this machine only" -ForegroundColor Green
            Write-Host '     Chat now egresses to ollama.com for deer-flow sessions on this host.' -ForegroundColor Yellow
            return
        }
    }
    throw '-AllowCloudDefault was passed but no active :cloud entry could be promoted.'
}

function Invoke-OllamaModelPreflight {
    param(
        [ValidateSet('Compact', 'Aipc32')]
        [string]$Profile,
        [scriptblock]$ListModels,
        [scriptblock]$PullModel,
        [scriptblock]$CapacityCheck,
        [string]$CapacityConfigPath
    )

    $modelLists = @('ollama-models.txt')
    if ($Profile -eq 'Aipc32') {
        $modelLists += 'ollama-models.aipc-32g.txt'
    }
    $requiredModels = @(
        foreach ($modelList in $modelLists) {
            $modelListPath = Join-Path $PSScriptRoot $modelList
            if (-not (Test-Path $modelListPath)) {
                throw "model profile list not found: $modelListPath"
            }
            Get-Content $modelListPath -Encoding UTF8 |
                Where-Object { $_ -and -not $_.TrimStart().StartsWith('#') } |
                ForEach-Object { $_.Trim() }
        }
    )
    $requiredModels = @($requiredModels | Sort-Object -Unique)

    Write-Host "`nReconciling Ollama models for $Profile..." -ForegroundColor Cyan
    try {
        $installedTags = if ($ListModels) {
            @(& $ListModels)
        } else {
            $out = @(Invoke-WithNativeStderr { & ollama list 2>$null })
            if ($LASTEXITCODE -ne 0) {
                throw "ollama list exited $LASTEXITCODE"
            }
            @($out |
                Select-Object -Skip 1 |
                ForEach-Object { ($_ -split '\s+')[0] } |
                Where-Object { $_ })
        }
    } catch {
        throw "could not read the Ollama model inventory: $($_.Exception.Message)"
    }

    function Test-SelectedModelInstalled([string]$Tag) {
        if ($installedTags -contains $Tag) { return $true }
        $bare = $Tag -replace ':[^:]+$', ''
        if ($Tag -notmatch ':' -and $installedTags -contains "$Tag`:latest") {
            return $true
        }
        return ($installedTags -contains "$bare`:latest")
    }

    if ($CapacityCheck) { & $CapacityCheck }
    else { Confirm-ModelCapacityGate -ConfigPath $CapacityConfigPath }

    $missingModels = @($requiredModels | Where-Object { -not (Test-SelectedModelInstalled $_) })
    if ($missingModels.Count -eq 0) {
        Write-Host "[OK] all $($requiredModels.Count) required model(s) already present" -ForegroundColor Green
        return
    }

    foreach ($model in $missingModels) {
        Write-Host "  Pulling $model..." -ForegroundColor Yellow
        if ($PullModel) {
            $pullOutput = @(& $PullModel $model)
            $pullExit = [int]($pullOutput | Select-Object -Last 1)
        } else {
            & ollama pull $model
            $pullExit = $LASTEXITCODE
        }
        if ($pullExit -ne 0) {
            throw "could not pull required model '$model' (exit $pullExit)"
        }
    }
    Write-Host "[OK] model reconciliation complete" -ForegroundColor Green
}

function Install-Aipc32ModelProfile {
    param(
        [Parameter(Mandatory = $true)]
        [string]$BundleRoot,
        [Parameter(Mandatory = $true)]
        [string]$SourceConfig,
        [Parameter(Mandatory = $true)]
        [string]$DestinationConfig,
        [Parameter(Mandatory = $true)]
        [scriptblock]$Preflight
    )

    $renderer = Join-Path $BundleRoot 'render-model-profile.ps1'
    if (-not (Test-Path $renderer)) {
        throw 'Aipc32 model profile requested but render-model-profile.ps1 is missing.'
    }

    $destinationDir = Split-Path -Parent $DestinationConfig
    $baseName = [IO.Path]::GetFileNameWithoutExtension($DestinationConfig)
    $extension = [IO.Path]::GetExtension($DestinationConfig)
    $activationId = [guid]::NewGuid().ToString('N')
    $candidate = Join-Path $destinationDir `
        ("{0}.pending-{1}{2}" -f $baseName, $activationId, $extension)
    $backup = "$DestinationConfig.backup-$activationId"

    try {
        & $renderer `
            -Profile Aipc32 `
            -SourceConfig $SourceConfig `
            -OutputPath $candidate | Out-Null
        if (-not $?) {
            throw 'Could not render the Aipc32 DeerFlow model profile candidate.'
        }
        & $Preflight $candidate | Out-Null

        if (Test-Path $DestinationConfig) {
            [IO.File]::Replace($candidate, $DestinationConfig, $backup)
        } else {
            [IO.File]::Move($candidate, $DestinationConfig)
        }
    } finally {
        if (Test-Path $candidate) {
            Remove-Item -LiteralPath $candidate -Force -ErrorAction SilentlyContinue
        }
        if (Test-Path $backup) {
            Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
        }
    }

    return $DestinationConfig
}

# Resolve the residency tier for this machine from its OS-visible memory.
#
# WHY THIS EXISTS (measured 2026-10-20)
#   The two shipped hardware classes are documented as "128 GB dev box" vs
#   "32 GB AIPC", but what Ollama actually binds against is OS-VISIBLE system
#   memory, and on a unified-memory APU that is far below the DIMM total. The
#   Ryzen AI MAX+ 395 dev box reports 8 x 16 GiB DIMMs (128 GiB) but Windows
#   exposes only 31.65 GiB, because the iGPU's fixed UMA carve-out (96 GiB
#   dedicated, per the registry qwMemorySize key) is taken before the OS boots.
#   So the dev box and an HX370 land in the SAME residency bucket - which is
#   the opposite of what the hardware labels suggest, and the reason a
#   single hard-coded tier would ship wrong on one of them.
#
#   The scheduler's own log line records which limit bound:
#     msg="llama-server model predicted to exceed available memory, evicting"
#     predicted="6.2 GiB" available="6.0 GiB" gpu_free="100.6 GiB"
#     system_free="6.0 GiB" system_limited=true
#   On a 96 GiB iGPU with 13.4 GiB of models resident, VRAM was never the
#   constraint (gpu_free 100.6 GiB) - system memory was. Tiers are therefore
#   keyed on system memory, with a secondary VRAM consideration only for the
#   AIPC's discrete card.
function Get-OllamaResidencyProfile {
    $sysGiB = 0
    try {
        $sysGiB = [math]::Round((Get-CimInstance Win32_OperatingSystem).TotalVisibleMemorySize / 1MB, 1)
    } catch { }

    # Discrete VRAM, from the shared detector above. Same number the capacity
    # gate judges, so the tier and the model budget cannot disagree.
    $vramGiB = Get-DiscreteVramGiB

    if ($sysGiB -ge 56) {
        # Plenty of SYSTEM memory. Whether that translates into a big tier
        # depends on the GPU, because VRAM is what decides how many model
        # instances fit. A 64 GB host paired with a 16 GB card (a real
        # configuration - the second dev box) must NOT get the 3-model tier that
        # was earned by system memory alone: the third model would have nowhere
        # to live. Only a card with room for three resident models qualifies.
        if ($vramGiB -ge 24) {
            return [pscustomobject]@{
                Tier = 'high'; MaxLoaded = 3; ContextLength = 65536; NumParallel = 2
                CacheRamMiB = 4096; SystemGiB = $sysGiB
                MidTag = 'nemotron-3.5-bolt:e4b-q8_0'; LowTag = 'nemotron-3.5-bolt:e4b-q8_0'
            }
        }
        return [pscustomobject]@{
            Tier = 'big-ram-small-vram'; MaxLoaded = 2; ContextLength = 32768; NumParallel = 2
            # Generous host RAM, but a small card means the runner is the only
            # large consumer. 2 GiB of prompt cache is still ~30x one prompt.
            CacheRamMiB = 2048; SystemGiB = $sysGiB
            MidTag = 'nemotron-3.5-bolt:e4b-q8_0'; LowTag = 'nemotron-3.5-bolt:e4b-q8_0'
        }
    }
    if ($sysGiB -ge 24) {
        # AIPC HX370 and any unified-memory APU whose carve-out leaves ~32 GiB.
        # 32768 is chosen, not 16384, because deer-flow escalates local->local at
        # a 40000 message-token threshold; a 16k cap would make that escalation
        # structurally unreachable, while 32k is 80% of 40k so it still fires
        # just before the window is exhausted.
        # Measured residency at NUM_PARALLEL=2: gemma4 7.63 GB (flat 8k->64k,
        # it is QAT/weight-dominated), ornith-1.5:9b 6.12 GB, nomic 0.31 GB.
        return [pscustomobject]@{
            Tier = 'standard'; MaxLoaded = 2; ContextLength = 32768; NumParallel = 2
            CacheRamMiB = 1024; SystemGiB = $sysGiB
            MidTag = 'nemotron-3.5-bolt:e4b-q8_0'; LowTag = 'nemotron-3.5-bolt:e4b-q8_0'
        }
    }
    # Low-memory fallback: one resident model, minimum viable context.
    return [pscustomobject]@{
        Tier = 'constrained'; MaxLoaded = 1; ContextLength = 16384; NumParallel = 1
        CacheRamMiB = 512; SystemGiB = $sysGiB
        MidTag = 'nemotron-3.5-bolt:e4b-q8_0'; LowTag = 'nemotron-3.5-bolt:e4b-q8_0'
    }
}


# Invoke an HTTP request and report its status code and body WITHOUT relying on
# PowerShell 7-only parameters.
#
# THE DEFECT THIS EXISTS FOR (measured on this box, 2026-10-13, under the
# client's built-in shell):
#   `-SkipHttpErrorCheck` is a PowerShell 7 parameter. Windows PowerShell 5.1
#   does not have it, so the call raises ParameterBindingException BEFORE any
#   request leaves the machine:
#       "A parameter cannot be found that matches parameter name 'SkipHttpErrorCheck'."
#   The register call below sat inside `try { } catch { }` with nothing after it,
#   so on a client AIPC the failure was SILENT: the response stayed $null, all
#   15 retries failed identically, and the installer printed "could not register
#   the admin" - after which matter provisioning could not authenticate either,
#   so deer-flow fell back to unsanitized on-disk memory. On a pwsh 7 dev box the
#   same code worked, which is why it survived. Same class as the native-stderr
#   defect above: pwsh-7-only behaviour the client's shell does not have.
#
# A non-2xx response is returned as data rather than thrown. The body is read
# from $_.ErrorDetails.Message, which carries it on BOTH shells. The obvious
# alternatives do not: PS 5.1's HttpWebResponse stream reads EMPTY (PowerShell
# has already consumed it) and PS 7's HttpResponseMessage.Content is DISPOSED by
# the time the catch runs. Both measured on this box, 2026-10-13.
function Invoke-ApiRequest {
    param(
        [Parameter(Mandatory = $true)][string]$Uri,
        [string]$Method = 'Get',
        [string]$Body,
        [int]$TimeoutSec = 20
    )
    $result = [pscustomobject]@{ Status = $null; Body = ''; Error = $null }
    try {
        $r = if ($Body) {
            Invoke-WebRequest -Uri $Uri -Method $Method -Body $Body `
                -ContentType 'application/json' -TimeoutSec $TimeoutSec -UseBasicParsing
        }
        else {
            Invoke-WebRequest -Uri $Uri -Method $Method -TimeoutSec $TimeoutSec -UseBasicParsing
        }
        $result.Status = [int]$r.StatusCode
        $result.Body = [string]$r.Content
    }
    catch {
        $wr = $_.Exception.Response
        if ($wr) { $result.Status = [int]$wr.StatusCode }
        $body = [string]$_.ErrorDetails.Message
        if ($body) { $result.Body = $body }
        if (-not $wr -and -not $body) { $result.Error = "$($_.Exception.Message)" }
    }
    return $result
}

Write-Host "=== Pacgate-ai Installer ===" -ForegroundColor Cyan

# Fingerprint the script that is actually executing.
#
# PowerShell parses this whole file before running any of it, so a later
# `install.ps1 -Update` still runs the OLD body even after step 3b replaces the
# file on disk. Recording what we are running lets step 3c detect that mismatch
# and hand off to the new script exactly once (see the comment there).
$script:PacgateInstallScriptHash = $null
try {
    $selfFile = $PSCommandPath
    if (-not $selfFile) { $selfFile = $MyInvocation.MyCommand.Path }
    if ($selfFile -and (Test-Path $selfFile)) {
        $script:PacgateInstallScriptHash = (Get-PacgateFileSha256 -Path $selfFile)
        $env:PACGATE_INSTALL_SCRIPT_HASH = $script:PacgateInstallScriptHash
    }
} catch { }


# 1. Check Docker
if (-not (Get-Command docker -ErrorAction SilentlyContinue)) {
    Write-Host "ERROR: Docker Desktop not found. Install from https://docs.docker.com/desktop/" -ForegroundColor Red
    exit 1
}
Invoke-WithNativeStderr { docker info *>$null }
if ($LASTEXITCODE -ne 0) {
    Write-Host "ERROR: Docker daemon not running. Start Docker Desktop." -ForegroundColor Red
    exit 1
}
Write-Host "[OK] Docker detected" -ForegroundColor Green

# 2. Check Ollama
if (-not (Get-Command ollama -ErrorAction SilentlyContinue)) {
    Write-Host "ERROR: Ollama not found. Install from https://ollama.com" -ForegroundColor Red
    exit 1
}
Write-Host "[OK] Ollama detected" -ForegroundColor Green

# 2b. Apply the model-residency profile for THIS machine.
#
# WHY THIS EXISTS (measured 2026-10-20)
#   Nothing in this bundle ever set an OLLAMA_* variable, so every deployment
#   ran on Ollama's defaults: OLLAMA_CONTEXT_LENGTH=0 (auto-picked from VRAM,
#   which resolves to the model's OWN maximum - 262144 for gemma4), and
#   OLLAMA_NUM_PARALLEL=1 (one server slot per model).
#
#   Both defaults are wrong on a 32 GiB-class machine, and the measurements are
#   not subtle:
#     - Same 9B model, 262144 ctx -> 14 GB resident; 8192 ctx -> 5.7 GB.
#       The KV cache alone was 8.3 GB of avoidable residency.
#     - Neither pacgate-api nor deer-flow ever sends num_ctx (deer-flow passes
#       only max_tokens/temperature; pacgate-llm posts to /v1/chat/completions,
#       whose body has no num_ctx field), so the auto value is what gets used.
#       OLLAMA_CONTEXT_LENGTH DOES apply to that endpoint - verified: context
#       went 262144 -> 16384 and residency 7.9 -> 7.6 GB.
#     - With NUM_PARALLEL=1, three concurrent utility calls ran strictly
#       serialised (1.63 s / 3.02 s / 4.32 s, 5.35 s wall). At NUM_PARALLEL=2-3
#       the same three finished in 2.88 s for ~1 GB more KV. That serialisation
#       is the "hangs with no generation" symptom: a title call, a memory
#       update and a summarizer can all queue behind the user's own chat on one
#       slot.
#
#   OLLAMA_MAX_LOADED_MODELS is NOT the primary lever and is deliberately not
#   set to 1: the scheduler's automatic default is already 3 per GPU, and the
#   binding limit is a memory-fit check (system_limited=true above), so forcing
#   1 only makes eviction unconditional. Verified: with MAX=1, loading gemma4
#   (7.6 GB) evicted a resident ornith (5.6 GB) even with 100 GiB of GPU memory
#   free; with MAX=2/3 the same pair co-resides when system memory allows.
#
# These are USER-level environment variables because Ollama's Windows installer
# runs as a normal user process (not a service), so HKCU is what it reads.
# Writes are idempotent and only touch OLLAMA_* names.
# Ollama is SHARED infrastructure: it serves VS Code / Copilot and anything else
# the operator points at it. Pacgate therefore REPORTS the residency settings and
# never writes them.
#
# WHY THE WRITES WERE REMOVED (2026-10-22)
#   This function used to persist five values as User-scope environment variables
#   and then restart the server so it would pick them up. Two things were wrong:
#
#   1. User scope is not local. Every Ollama server the operator starts inherits
#      those variables, so "Pacgate's own models get 32768" was never true - the
#      whole machine got 32768, including the server VS Code / Copilot uses.
#   2. The restart was destructive. It killed the running server, which dropped
#      live client sessions; the Copilot provider's ephemeral port never came
#      back and the operator saw "Could not connect to local model provider".
#
#   The values are still computed, because they are what the operator needs when
#   sizing a machine and what the docs quote. They are printed as a
#   recommendation, not applied.
function Get-OllamaResidencyReport {
    param([Parameter(Mandatory)] $Profile)

    $recommended = @(
        @{ Name = 'OLLAMA_MAX_LOADED_MODELS'; Value = [string]$Profile.MaxLoaded }
        @{ Name = 'OLLAMA_CONTEXT_LENGTH';    Value = [string]$Profile.ContextLength }
        @{ Name = 'OLLAMA_NUM_PARALLEL';      Value = [string]$Profile.NumParallel }
        # 15m keeps the utility tag warm across a normal working gap without
        # pinning memory forever. The cloud main model costs 0 GB local.
        @{ Name = 'OLLAMA_KEEP_ALIVE';        Value = '15m' }

        # Pacgate 2026-10-21: cap llama.cpp's PROMPT CACHE, which is HOST RAM and
        # grows independently of the model and of VRAM.
        #
        # WHY (measured on the HX370 box, Ollama 0.40.6 / llama-server build 620d2225c)
        #   llama.cpp keeps a cache of whole prompt states so a follow-up call can
        #   skip re-processing its prefix. Its default budget is 8192 MiB, and the
        #   observed footprint was ~6.5 GiB of the host's 61.6 GiB:
        #
        #     cache state: 4 prompts, 6506.381 MiB (limits: 8192.000 MiB, ...)
        #     prompt 0000020EF62A9EF0: 5097 tokens, checkpoints: 7, 1927.274 MiB
        #
        #   Each saved prompt costs roughly its context in KV bytes plus ~240 KiB
        #   per checkpoint (7 cp x 320 MiB for a 5097-token prompt). On a machine
        #   already sitting at 0.03 MB available memory during a workflow, that is
        #   the difference between paging and not.
        #
        #   The cache is also NOT earning its keep on these models. gemma4 is a
        #   sliding-window hybrid (`is_swa_any = 1`), and llama.cpp itself reports:
        #     forcing full prompt re-processing due to lack of cache data
        #     (likely due to SWA or hybrid/recurrent memory ...)
        #   Measured reuse over a full day: 22.8% of requested prompt tokens were
        #   skipped, and 48.5% of prefill events got ZERO reuse. Capping the cache
        #   therefore costs little on the hit rate while returning gigabytes.
        #
        # HOW AN OPERATOR APPLIES IT: Ollama spawns llama-server as a child
        # process, so the variable has to be in the environment of the server
        # process. Pacgate does not set it - that would be machine-wide. To apply
        # it, start a second `ollama serve` on its own port with the variable
        # scoped to that process, and point Pacgate at that port.
        # VERIFIED end to end on this box: with LLAMA_ARG_CACHE_RAM=512 the runner's
        # own log switched from the 8192 default to
        #     cache state: 1 prompts, 20.457 MiB (limits: 512.000 MiB, 8192 tokens, ...)
        # so the value really does bind. A bad value is loud rather than silent
        # (llama-server exits with `error while handling environment variable ...`).
        #
        # Sizing: 512 MiB is still ~30x a short title/memory prompt, 1024 MiB covers
        # several 8k utility prompts - which is the actual traffic on these lanes.
        @{ Name = 'LLAMA_ARG_CACHE_RAM';      Value = [string]$Profile.CacheRamMiB }
    )

    $rows = @()
    foreach ($item in $recommended) {
        $rows += [pscustomobject]@{
            Name        = $item.Name
            Recommended = $item.Value
            Effective   = [Environment]::GetEnvironmentVariable($item.Name, 'User')
        }
    }
    return $rows
}

# The Ollama DESKTOP APP stores a machine-wide `context_length` in
# %LOCALAPPDATA%\Ollama\db.sqlite (`settings` table) and passes it to the server
# it spawns, where it OVERRIDES OLLAMA_CONTEXT_LENGTH.
#
# WE DELIBERATELY DO NOT TOUCH THAT VALUE. Ollama is shared infrastructure on
# these machines - other tools use the same server and expect the operator's own
# context setting. Rewriting a global preference to suit one consumer is the
# wrong fix even though it works, so the app's value is only ever READ and
# reported. Context for Pacgate's own models comes from OLLAMA_CONTEXT_LENGTH,
# which is scoped to the Ollama process this installer configures.
#
# Measured, so the read is not academic: with env=32768 and db=131072 the server
# starts at 131072, and with both at 32768 it starts at 32768. The env var alone
# is a no-op on any machine where the app has been run.
function Get-OllamaAppContextLength {
    $info = [pscustomobject]@{ Path = $null; Value = $null; Status = 'not-applicable'; Detail = '' }

    $db = Join-Path $env:LOCALAPPDATA 'Ollama\db.sqlite'
    if (-not (Test-Path $db)) {
        $info.Detail = 'no app database (OLLAMA_CONTEXT_LENGTH is authoritative)'
        return $info
    }
    $info.Path = $db

    $py = Get-Command python -ErrorAction SilentlyContinue
    if (-not $py) {
        $info.Status = 'unknown'
        $info.Detail = 'python not found; cannot read the app setting'
        return $info
    }

    $readScript = @'
import sqlite3, os
p = os.path.join(os.environ["LOCALAPPDATA"], "Ollama", "db.sqlite")
try:
    con = sqlite3.connect("file:%s?mode=ro" % p, uri=True)
    r = con.execute("select context_length from settings where id=1").fetchone()
    print(r[0] if r else "")
    con.close()
except Exception as e:
    print("ERR:%s" % e)
'@
    try {
        # 2>$null (not 2>&1): PS 5.1 injects NativeCommandError decoration on
        # `2>&1` even inside the helper, so that form is banned repo-wide. We only
        # need stdout here - a failure yields an unusable value, reported as
        # 'unknown' rather than silently mistaken for a number.
        $out = (Invoke-WithNativeStderr { $readScript | & $py.Source - 2>$null } | Out-String).Trim()
    } catch {
        $out = "ERR:$_"
    }

    if ($out -match '^\d+$') {
        $info.Value = [int]$out
        $info.Status = 'read'
    } else {
        $info.Status = 'unknown'
        $info.Detail = $out
    }
    return $info
}

# Read (never write) the app's machine-wide context_length. Ollama is shared
# infrastructure here, so this value is reported and respected, not overridden.
$residency = Get-OllamaResidencyProfile
$residencyRows = @()
try {
    $residencyRows = @(Get-OllamaResidencyReport -Profile $residency)
} catch {
    Write-Host "[WARN] Could not compute the Ollama residency recommendation: $_" -ForegroundColor Yellow
}

$appCtx = $null
try {
    $appCtx = Get-OllamaAppContextLength
} catch {
    $appCtx = [pscustomobject]@{ Path = $null; Value = $null; Status = 'unknown'; Detail = "$_" }
}

Write-Host "[OK] Ollama residency profile '$($residency.Tier)' (recommendation only - not applied)" -ForegroundColor Green
foreach ($row in $residencyRows) {
    $have = if ($row.Effective) { $row.Effective } else { '<unset>' }
    $mark = if ($row.Effective -eq $row.Recommended) { '=' } else { '->' }
    Write-Host ("     {0,-26} {1} {2}   (recommended {3})" -f $row.Name, $have, $mark, $row.Recommended) -ForegroundColor DarkGray
}
Write-Host "     Ollama is shared with other tools, so Pacgate does not change these." -ForegroundColor DarkGray
Write-Host "     To apply them, start a second 'ollama serve' on its own port with the" -ForegroundColor DarkGray
Write-Host "     variables scoped to that process, and point Pacgate at that port." -ForegroundColor DarkGray

switch ($appCtx.Status) {
    'read' {
        if ($appCtx.Value -eq [int]$residency.ContextLength) {
            Write-Host "[OK] Ollama app context_length is already $($appCtx.Value)" -ForegroundColor Green
        } else {
            Write-Host "[NOTE] Ollama app context_length is $($appCtx.Value) (machine-wide, shared with other tools)." -ForegroundColor DarkGray
            Write-Host "       Pacgate does not change it. The tier recommendation is $($residency.ContextLength)," -ForegroundColor DarkGray
            Write-Host "       but the app setting wins, so $($appCtx.Value) is what models actually load at." -ForegroundColor DarkGray
        }
    }
    'not-applicable' { Write-Host "[OK] No Ollama app database ($($appCtx.Detail))" -ForegroundColor DarkGray }
    default { Write-Host "[NOTE] Could not read the Ollama app context_length ($($appCtx.Detail)); proceeding." -ForegroundColor DarkGray }
}

# ── Model selection: the operator picks, the installer only reports ─────────
#
# WHY THE DERIVED-TAG MECHANISM WAS REMOVED (2026-10-21)
#   The installer used to run `ollama create` to build `pacgate-mid` / `pacgate-low`
#   tags with `PARAMETER num_ctx` baked in, then write those names into .env. It
#   worked, but it was the wrong shape for a shipped product:
#
#   1. Those tags exist only on a machine where this installer ran. They are in
#      neither origin/main nor any ghcr image, so they cannot be pre-pulled and
#      cannot be a repo default. Every deployment therefore diverged from the
#      published artifact in a way nothing else could reproduce.
#
#   2. It created a SECOND name for the same weights. Ollama keys residency by tag
#      name, so `pacgate-low` and `gemma4:12b-it-qat` (identical blobs, verified via
#      `ollama show --modelfile`) could not co-reside. Measured on the HX370 box:
#      switching between them cost 15.9 s and 15.4 s of reload, and the day's log
#      held 56 llama-server starts, 55 model loads and 13 evictions. That churn was
#      the single largest latency source, and it was self-inflicted.
#
#   3. It assumed one fixed context per tier. A machine with more VRAM should be
#      able to run a wider window, and a machine with less should be able to run a
#      narrower one, without the installer having decided in advance.
#
#   So the model roster is now exactly what the operator selects from the standard
#   Ollama tags that `ollama-models.txt` pre-pulls. Context is whatever the
#   operator's own Ollama server is configured for - Pacgate reports the tier's
#   recommendation and does not apply it, which keeps ONE name per weight set and
#   lets the scheduler keep it warm.
#
#   CAVEAT, measured: the Ollama desktop app's db.sqlite `context_length` OVERRIDES
#   OLLAMA_CONTEXT_LENGTH. On the HX370 box the tier says 32768 but `ollama ps`
#   reports 65536, because the app's value wins. That is the operator's setting and
#   is deliberately not touched - but it means the tier's ContextLength is a
#   REQUEST, not a guarantee, and nothing should budget VRAM from it without
#   reading the effective value back.
#
# WHAT THIS FUNCTION DOES
#   Reports what is installed and what the tier suggests, and writes nothing. The
#   operator's choice lives in .env (PACGATE_MODEL_MAIN/MID/LOW) and in the
#   deer-flow picker; both already accept any installed tag.
function Get-ModelSelectionReport {
    param([Parameter(Mandatory)] $Profile)

    $report = [pscustomobject]@{
        Installed = @()
        Suggested = [ordered]@{}
        Missing   = @()
    }
    try {
        $out = (Invoke-WithNativeStderr { & ollama list 2>$null } | Out-String)
        $report.Installed = @(
            ($out -split "`r?`n") | Select-Object -Skip 1 |
                ForEach-Object { ($_ -split '\s+')[0] } |
                Where-Object { $_ -and $_ -notmatch '^NAME$' }
        )
    } catch { }

    # The tier's suggestion is a STARTING POINT, not a pin. Both are standard tags
    # from ollama-models.txt, so they are pullable on any machine.
    $report.Suggested['PACGATE_MODEL_MID'] = $Profile.MidTag
    $report.Suggested['PACGATE_MODEL_LOW'] = $Profile.LowTag
    foreach ($k in $report.Suggested.Keys) {
        $tag = $report.Suggested[$k]
        if ($report.Installed -notcontains $tag) { $report.Missing += $tag }
    }
    return $report
}

$modelReport = $null
try { $modelReport = Get-ModelSelectionReport -Profile $residency } catch { }

if ($modelReport) {
    Write-Host "[OK] Model selection is the operator's: standard Ollama tags, no derived tags" -ForegroundColor Green
    foreach ($k in $modelReport.Suggested.Keys) {
        $tag = $modelReport.Suggested[$k]
        $state = if ($modelReport.Installed -contains $tag) { 'installed' } else { 'NOT installed' }
        Write-Host ("     {0,-20} {1,-28} {2}" -f $k, $tag, $state) -ForegroundColor DarkGray
    }
    if ($modelReport.Missing.Count -gt 0) {
        Write-Host "     Missing tags are pulled by this installer; if one is still absent, run:" -ForegroundColor Yellow
        Write-Host "       ollama pull <tag>" -ForegroundColor Yellow
    }
    Write-Host "     To use a different local model, set PACGATE_MODEL_MID/LOW in .env to any" -ForegroundColor DarkGray
    Write-Host "     installed tag, or pick it in the deer-flow model picker." -ForegroundColor DarkGray
    # Do NOT claim the tier's ContextLength is what the model will load at. The
    # Ollama desktop app's db.sqlite value OVERRIDES OLLAMA_CONTEXT_LENGTH, and on
    # this box it is 65536 while the tier says 32768 - verified with `ollama ps`.
    # Reporting the tier value as fact is how a capacity budget stops matching
    # reality, so the effective value is read back instead.
    $effectiveCtx = if ($appCtx -and $appCtx.Status -eq 'read') { $appCtx.Value } else { $null }
    if ($effectiveCtx) {
        Write-Host "     Effective context is $effectiveCtx (from the Ollama app setting, which wins" -ForegroundColor DarkGray
        Write-Host "     over any OLLAMA_CONTEXT_LENGTH). Change it in the Ollama app if needed." -ForegroundColor DarkGray
    } else {
        Write-Host "     Context is whatever your Ollama server is configured for. The tier" -ForegroundColor DarkGray
        Write-Host "     recommendation is $($residency.ContextLength); Pacgate does not apply it." -ForegroundColor DarkGray
    }
}

# The residency values above are a RECOMMENDATION and are deliberately not
# applied. Ollama is shared with VS Code / Copilot and anything else the operator
# points at it, so Pacgate neither writes its environment nor restarts it. An
# operator who wants the recommendation applied starts a second `ollama serve` on
# its own port with the variables scoped to that process.

# 3. Ensure .env exists and every secret in it is real.
#
# A fresh install used to stop here and demand a hand-edit of .env. That is the
# step that shipped placeholder secrets: .env.example declares
# 'change-me-to-a-random-hex-string', and the operator who just wanted the
# machine working in one command left it in place.
#
# So the installer now GENERATES the secrets:
#
#   * No .env at all        -> seeded from .env.example with a fresh random
#                              value for every generated key.
#   * .env present, secrets weak or missing
#                           -> refuses by default (changing a live key invalidates
#                              JWT sessions and breaks cross-document correlation
#                              of pseudonymised entities). Pass -RotateSecrets to
#                              regenerate them; the old .env is backed up first.
#
# The OpenViking SERVICE key is deliberately NOT generated here: it is issued by
# the server after it is healthy (step later in this script), and writing a
# made-up value would be worse than leaving it blank.
if (-not (Test-Path .env)) {
    if (-not (Test-Path .env.example)) {
        Write-Host "ERROR: .env not found and .env.example is missing too." -ForegroundColor Red
        exit 1
    }
    Copy-Item .env.example .env
    Write-Host "Seeded .env from .env.example" -ForegroundColor Cyan
    $envSeeded = $true
} else {
    $envSeeded = $false
}

function New-PacgateSecret {
    $b = [byte[]]::new(32)
    [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b)
    ($b | ForEach-Object { $_.ToString('x2') }) -join ''
}

# Keys the installer generates.
#
# Three keys are ROTATABLE in an existing .env: PACGATE_JWT_SECRET (every
# session is invalidated; sign in again) and PACGATE_SANITIZER_KEY (correlation
# of already-pseudonymised entities stops). Both live only in this file.
#
# PACGATE_API_PASSWORD, PACGATE_DB_PASSWORD and OPENVIKING_ROOT_API_KEY are NOT
# rotatable by rewriting this file:
#   - PACGATE_API_PASSWORD is the *admin login password* - it is posted to
#     /api/auth/register on first install and the hash lives in Postgres. The
#     installer logs in with it on every -Update (matter provisioning, the qm
#     bridge account). Rewriting it here leaves .env disagreeing with the
#     database and locks the installer and the operator out.
#   - PACGATE_DB_PASSWORD is the Postgres role password, set at first boot.
#   - OPENVIKING_ROOT_API_KEY is written into openviking/ov.conf and the
#     container env; the running OpenViking rejects anything else.
# All three are only generated on a FRESH install (nothing exists to desync).
$rotatableKeys = @('PACGATE_JWT_SECRET', 'PACGATE_SANITIZER_KEY')
$seedOnlyKeys  = @('PACGATE_API_PASSWORD', 'PACGATE_DB_PASSWORD', 'OPENVIKING_ROOT_API_KEY', 'OPENVIKING_API_KEY')

$envTextRaw = Get-Content .env -Raw
$weakKeys = @()
foreach ($key in ($rotatableKeys + $seedOnlyKeys)) {
    $m = [regex]::Match($envTextRaw, "(?m)^\s*$key\s*=\s*(.*)$")
    $value = if ($m.Success) { $m.Groups[1].Value.Trim().Trim('"').Trim("'") } else { '' }
    if (-not $value -or $value -match 'change.?me|changeme|placeholder|example|your[-_]|xxx+' -or $value.Length -lt 16) {
        $weakKeys += $key
    }
}

if ($weakKeys.Count -gt 0) {
    if ($envSeeded) {
        # Fresh install: every generated key is safe to write.
        $lines = [System.Collections.Generic.List[string]]::new()
        $lines.AddRange([System.IO.File]::ReadAllLines((Resolve-Path .env)))
        $seen = @{}
        for ($i = 0; $i -lt $lines.Count; $i++) {
            $m = [regex]::Match($lines[$i], '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=')
            if ($m.Success -and $weakKeys -contains $m.Groups[1].Value) {
                $k = $m.Groups[1].Value
                $lines[$i] = "$k=$(New-PacgateSecret)"
                $seen[$k] = $true
            }
        }
        foreach ($k in ($weakKeys | Where-Object { -not $seen.ContainsKey($_) })) { $lines.Add("$k=$(New-PacgateSecret)") }
        [System.IO.File]::WriteAllLines((Resolve-Path .env), $lines)
        Write-Host "Generated $($weakKeys.Count) secret(s) in .env: $($weakKeys -join ', ')" -ForegroundColor Green
        Write-Host "  These were freshly generated for a new install - nothing existed to rotate." -ForegroundColor DarkGray
    } else {
        # Existing .env. Split the weak keys into what -RotateSecrets may rewrite
        # (JWT + sanitizer keys live in this file only) and what it may not
        # (DB password is baked into the running Postgres cluster; the OpenViking
        # root key into ov.conf; the API password is the admin LOGIN, whose hash is
        # in Postgres and which the installer itself uses to authenticate).
        $rotatableWeak = @($weakKeys | Where-Object { $rotatableKeys -contains $_ })
        $blockedWeak   = @($weakKeys | Where-Object { $rotatableKeys -notcontains $_ })

        # Fail BEFORE rewriting anything: a partial rotation leaves .env half-migrated
        # with no record of which keys moved.
        if ($blockedWeak.Count -gt 0) {
            Write-Host ""
            Write-Host "ERROR: these .env values are placeholders or too weak and CANNOT be auto-rotated:" -ForegroundColor Red
            foreach ($k in $blockedWeak) { Write-Host "  - $k" -ForegroundColor Red }
            Write-Host ""
            Write-Host "These are baked into running state, so rewriting .env does not rotate them:" -ForegroundColor DarkGray
            Write-Host "  PACGATE_API_PASSWORD     - the admin login; the hash is in Postgres and the installer" -ForegroundColor DarkGray
            Write-Host "                             authenticates with it. Rotate it through the app, not here" -ForegroundColor DarkGray
            Write-Host "  PACGATE_DB_PASSWORD      - the Postgres role was initialised with it at first boot" -ForegroundColor DarkGray
            Write-Host "  OPENVIKING_ROOT_API_KEY  - written into openviking/ov.conf and the container env" -ForegroundColor DarkGray
            Write-Host "Rotate them deliberately, with the services stopped and data migrated, or set" -ForegroundColor DarkGray
            Write-Host "real values here by hand and re-run." -ForegroundColor DarkGray
            exit 1
        }
        if ($RotateSecrets -and $rotatableWeak.Count -gt 0) {
            $backup = ".env.bak-$(Get-Date -Format 'yyyyMMddHHmmss')"
            Copy-Item .env $backup -Force
            Write-Host "Backed up .env to $backup" -ForegroundColor Yellow
            $lines = [System.Collections.Generic.List[string]]::new()
            $lines.AddRange([System.IO.File]::ReadAllLines((Resolve-Path .env)))
            $seen = @{}
            for ($i = 0; $i -lt $lines.Count; $i++) {
                $m = [regex]::Match($lines[$i], '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=')
                if ($m.Success -and $rotatableWeak -contains $m.Groups[1].Value) {
                    $k = $m.Groups[1].Value
                    $lines[$i] = "$k=$(New-PacgateSecret)"
                    $seen[$k] = $true
                }
            }
            foreach ($k in ($rotatableWeak | Where-Object { -not $seen.ContainsKey($_) })) { $lines.Add("$k=$(New-PacgateSecret)") }
            [System.IO.File]::WriteAllLines((Resolve-Path .env), $lines)
            Write-Host "Rotated $($rotatableWeak.Count) secret(s) in .env: $($rotatableWeak -join ', ')" -ForegroundColor Green
            if ($rotatableWeak -contains 'PACGATE_JWT_SECRET') {
                Write-Host "  PACGATE_JWT_SECRET rotated: every session is invalidated; sign in again." -ForegroundColor Yellow
            }
            if ($rotatableWeak -contains 'PACGATE_SANITIZER_KEY') {
                Write-Host "  PACGATE_SANITIZER_KEY rotated: cross-document correlation of already-pseudonymised" -ForegroundColor Yellow
                Write-Host "  entities does not carry across the change." -ForegroundColor Yellow
            }
        }
        if (-not $RotateSecrets -and $rotatableWeak.Count -gt 0) {
            Write-Host ""
            Write-Host "ERROR: these .env values are placeholders or too weak:" -ForegroundColor Red
            foreach ($k in $rotatableWeak) { Write-Host "  - $k" -ForegroundColor Red }
            Write-Host ""
            Write-Host "Re-run with -RotateSecrets to generate fresh values (a timestamped .env backup" -ForegroundColor Yellow
            Write-Host "is taken first), or set them by hand. Rotating PACGATE_JWT_SECRET invalidates" -ForegroundColor Yellow
            Write-Host "all sessions; rotating PACGATE_SANITIZER_KEY breaks cross-document correlation" -ForegroundColor Yellow
            Write-Host "of pseudonymised entities." -ForegroundColor Yellow
            exit 1
        }
    }
}

# 3b. Refresh the repo working tree (updates only).
#
# WHY THIS EXISTS
#   This script lives at <repo>\deploy\client-bundle, and much of the runtime is
#   bind-mounted straight from the repo: compose image pins, workflows/*.yaml,
#   patches/*.py, nginx/default.conf, and the config templates. Pulling images
#   alone does NOT deliver any of those. Previously the operator had to
#   remember a separate `git pull` first - the single most easily forgotten step
#   in the update path, and when forgotten the machine silently keeps running old
#   config against new images. See deploy/AIPC-UPDATE-GAP-ANALYSIS.md.
#
# SAFETY RULES (this touches a client machine):
#   - NEVER proceed with local changes to TRACKED files. Refuse and name them.
#     No auto-stash, no reset, no checkout -- all would discard someone's work.
#   - Untracked files are NOT a reason to block the refresh: git fast-forwards
#     over them. The ONE exception is a name collision, where the incoming
#     commit adds a path that is untracked here - git refuses that itself, and
#     this script pre-checks it so the operator gets an actionable message.
#   - Fast-forward only. Never create a merge commit on a client machine.
#   - Missing git, or a non-git checkout (tarball install), is a WARNING not a
#     failure - the rest of the update still works.
#
# Runs BEFORE the config renders below, so they render from the newly pulled
# templates rather than the stale ones.
if ($Update -and -not $SkipRepoPull) {
    Write-Host "`nRefreshing repo working tree..." -ForegroundColor Cyan

    # Repository clones live at <repo>\deploy\client-bundle. Extracted client
    # bundles intentionally have no repository root.
    $repoRoot = Get-ClientBundleRepoRoot -BundleRoot $PSScriptRoot

    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        Write-Host "[WARN] git not found - cannot refresh the repo." -ForegroundColor Yellow
        Write-Host "  Only Docker images will be updated. If this machine needs config," -ForegroundColor Yellow
        Write-Host "  workflow, or patch changes, install Git and re-run." -ForegroundColor Yellow
    }
    elseif (-not $repoRoot -or -not (Test-Path (Join-Path $repoRoot '.git'))) {
        Write-Host "[WARN] $repoRoot is not a git checkout - cannot refresh." -ForegroundColor Yellow
        Write-Host "  Only Docker images will be updated." -ForegroundColor Yellow
    }
    else {
        Push-Location $repoRoot
        try {
            # A dirty tree means someone edited TRACKED files. Do NOT touch it.
            #
            # TRACKED AND UNTRACKED ARE DIFFERENT RISKS, and treating them the
            # same was a real defect in the update path:
            #
            #   tracked changes   - the pull would have to merge over someone's
            #                       edits. Refuse. Never auto-stash.
            #   untracked files   - git will fast-forward happily UNLESS the
            #                       incoming commit adds a path of the same name,
            #                       in which case git refuses by itself (see
            #                       below). A scratch file is not a reason to
            #                       block the whole repo refresh.
            #
            # The old guard was a bare `git status --porcelain`, so ONE leftover
            # scratch file made every update print "skipping the repo update" and
            # move only the images. That is a silent lost update: image tags
            # advance, workflows/patches/nginx.conf silently stay old, and
            # nothing surfaces the gap. The dev box for this project hit exactly
            # that state (2 untracked files, repo refresh skipped), which is how
            # this was found.
            #
            # `--untracked-files=no` is what narrows the check to tracked state.
            $dirty = @(git status --porcelain --untracked-files=no)
            if ($dirty.Count -gt 0) {
                Write-Host "[WARN] Repo has local changes to tracked files - skipping the repo update." -ForegroundColor Yellow
                Write-Host "  Not modifying anything, because that could discard work. Changed files:" -ForegroundColor Yellow
                $dirty | Select-Object -First 10 | ForEach-Object { Write-Host "    $_" -ForegroundColor DarkYellow }
                if ($dirty.Count -gt 10) {
                    Write-Host "    ... and $($dirty.Count - 10) more" -ForegroundColor DarkYellow
                }
                Write-Host "  Resolve them (commit, or restore) and re-run to pick up repo updates." -ForegroundColor Yellow

                # Say what this actually costs. A skipped repo refresh does NOT stop
                # the rest of -Update: `compose pull` still runs and step 7c still
                # restarts deer-flow, so the install finishes green and reports
                # success while the bind-mounted code is still the OLD code. There
                # is no error to notice - the machine simply keeps behaving like the
                # previous release. Measured 2026-10-27 on a clone with one edited
                # tracked file: the update reported success and the loop-guard patch
                # was never applied.
                # Every git call here is wrapped: this script runs with
                # $ErrorActionPreference = "Stop", and on Windows PowerShell 5.1 a
                # native command that writes to stderr becomes a TERMINATING error
                # as soon as a redirection is attached. `git rev-parse` on a
                # detached HEAD or a missing remote writes to stderr, so the bare
                # form would kill the installer at the exact moment it is trying to
                # explain a skipped pull - the failure would replace the diagnosis.
                $behindRef = $null
                # Same shape the update path above uses: resolve the branch first,
                # then compare, and never nest a native call inside a string -
                # `"origin/$(git ...)"` re-parses per invocation and silently yields
                # "origin/" when the branch is detached.
                $dirtyBranch = (Invoke-WithNativeStderr { git rev-parse --abbrev-ref HEAD 2>$null } | Out-String).Trim()
                if ($dirtyBranch -and $dirtyBranch -ne 'HEAD') {
                    Invoke-WithNativeStderr { git fetch --quiet origin 2>$null }
                    if ($LASTEXITCODE -eq 0) {
                        $remoteHead = (Invoke-WithNativeStderr { git rev-parse "origin/$dirtyBranch" 2>$null } | Out-String).Trim()
                        $localHead = (Invoke-WithNativeStderr { git rev-parse HEAD 2>$null } | Out-String).Trim()
                        if ($remoteHead -and $localHead -and $remoteHead -ne $localHead) {
                            $behindRef = $remoteHead.Substring(0, 7)
                        }
                    }
                }
                $cur = (Invoke-WithNativeStderr { git rev-parse HEAD 2>$null } | Out-String).Trim()
                if ($cur -and $cur.Length -ge 7) { $cur = $cur.Substring(0, 7) } else { $cur = $null }
                Write-Host ""
                Write-Host "  CONSEQUENCE - this machine is running the OLD repo code, not the new release:" -ForegroundColor Yellow
                Write-Host "    - bind-mounted patches and configs (deer-flow patches/*.py, deer-flow-config.yaml)" -ForegroundColor Yellow
                Write-Host "      stay at their current contents, so any fix that ships by bind-mount is NOT applied" -ForegroundColor Yellow
                Write-Host "    - the images below still update, so image-tag fixes DO apply" -ForegroundColor Yellow
                if ($cur) { Write-Host "    - repo is at $cur$(if ($behindRef) { ", and origin has $behindRef" })" -ForegroundColor Yellow }
                Write-Host "  Fix: git stash (or commit) the listed files, then re-run .\install.ps1 -Update." -ForegroundColor Yellow
                Write-Host "" -ForegroundColor Yellow
            }
            else {
                $before = (git rev-parse HEAD).Trim()

                # Fetch first so we can decide without merging.
                Invoke-WithNativeStderr { git fetch --quiet origin 2>$null }
                if ($LASTEXITCODE -ne 0) {
                    Write-Host "[WARN] git fetch failed (offline?) - continuing with the current checkout." -ForegroundColor Yellow
                }
                else {
                    $branch = (git rev-parse --abbrev-ref HEAD).Trim()

                    # A DETACHED HEAD is not a branch. `git rev-parse --abbrev-ref
                    # HEAD` reports the literal string "HEAD" there, which made
                    # $remoteRef "origin/HEAD" and $branch "HEAD" - and
                    # `git pull --ff-only origin HEAD` then fast-forwarded the
                    # detached checkout onto whatever origin/HEAD points at.
                    #
                    # MEASURED 2026-10-20: on a `git checkout v0.1.33` tree (the
                    # documented rollback), that pull moved HEAD from 9af44db to
                    # 3b235ed - it silently UNDID the rollback and carried on with
                    # main. A rollback that quietly un-rolls itself is worse than
                    # no rollback, because the operator believes it worked.
                    #
                    # A detached checkout is a deliberate pin. Never move it.
                    if ($branch -eq 'HEAD') {
                        $described = ''
                        try {
                            $described = (Invoke-WithNativeStderr { git describe --tags --exact-match HEAD 2>$null } | Out-String).Trim()
                        } catch { }
                        $where = if ($described) { $described } else { $before.Substring(0,7) }
                        Write-Host "[OK] Repo is pinned at $where (detached) - leaving it alone." -ForegroundColor Green
                        Write-Host "     Images still update below. To follow a branch instead: git checkout main" -ForegroundColor DarkGray
                        $branch = $null
                    }
                }

                if ($branch) {
                    $remoteRef = "origin/$branch"

                    $behind = 0
                    $counts = Invoke-WithNativeStderr { git rev-list --left-right --count "$remoteRef...$branch" 2>$null }
                    if ($LASTEXITCODE -eq 0 -and $counts) {
                        $behind = [int](($counts -split '\s+')[0])
                    }

                    if ($behind -eq 0) {
                        Write-Host "[OK] Repo already current at $($before.Substring(0,7))" -ForegroundColor Green
                    }
                    else {
                        # ── Untracked-file collision pre-check ──────────────────
                        # Do not let git abort mid-pull. Detect the one untracked
                        # case that genuinely cannot proceed, name those files,
                        # and skip the repo refresh - so the operator gets an
                        # actionable message instead of a git error.
                        #
                        # ONLY a genuine collision blocks. An untracked file that
                        # the incoming commit does NOT touch is left alone: git
                        # fast-forwards over it, and refusing would re-create the
                        # silent-lost-update defect described above.
                        #
                        # Detection is by PATH COMPARISON, not by matching git's
                        # error text. The message ("would be overwritten by
                        # merge") is localized and unstable across git versions,
                        # so parsing it is a trap; the file lists are not.
                        #
                        # -c core.quotepath=false is required: without it git
                        # C-quotes non-ASCII paths ("\346\263\225...") and the
                        # comparison against the real name silently fails. This
                        # repo contains Chinese-named files, so that is not
                        # hypothetical. ls-files is used instead of status
                        # because status COLLAPSES whole untracked directories to
                        # "dir/" and the names would never match.
                        # -c core.quotepath=false is required on BOTH sides. Without it
                        # git C-quotes non-ASCII paths, and it quoted only ONE of the two
                        # lists here: `$incoming` below passed the flag (so it produced
                        # 法律素材脱敏范围.md) while this ls-files call did not (so `$untracked`
                        # produced "\346\263\225...md"). The `-contains` compare then never
                        # matched, the collision went undetected, and `git pull --ff-only`
                        # was attempted over the operator's untracked file - the exact
                        # destroy-my-work outcome this pre-check exists to prevent.
                        # Measured 2026-11-25: the gate's non-ASCII case failed while every
                        # ASCII case passed, because ASCII names are never quoted.
                        $untracked = Invoke-WithNativeStderr { @(git -c core.quotepath=false ls-files --others --exclude-standard 2>$null | Where-Object { $_ }) }
                        $collisions = @()
                        if ($untracked.Count -gt 0) {
                            $incoming = Invoke-WithNativeStderr { @(git -c core.quotepath=false diff --name-only --diff-filter=A "$before" "$remoteRef" 2>$null | Where-Object { $_ }) }
                            $collisions = @($untracked | Where-Object { $incoming -contains $_ })
                        }

                        if ($collisions.Count -gt 0) {
                            Write-Host "[WARN] Cannot refresh the repo: $($collisions.Count) untracked file(s) would be overwritten." -ForegroundColor Yellow
                            Write-Host "  The incoming update adds files with the same names. Git will not" -ForegroundColor Yellow
                            Write-Host "  destroy untracked work, and neither will this installer. Files:" -ForegroundColor Yellow
                            $collisions | Select-Object -First 10 | ForEach-Object { Write-Host "    $_" -ForegroundColor DarkYellow }
                            if ($collisions.Count -gt 10) {
                                Write-Host "    ... and $($collisions.Count - 10) more" -ForegroundColor DarkYellow
                            }
                            Write-Host "  Move, rename, or commit them, then re-run to pick up repo updates." -ForegroundColor Yellow
                            Write-Host "  Only Docker images are being updated in the meantime." -ForegroundColor Yellow
                        }
                        else {
                            # Report the untracked files that are being KEPT, so
                            # proceeding is never silent - the same principle as
                            # naming the changed files below.
                            if ($untracked.Count -gt 0) {
                                Write-Host "[OK] $($untracked.Count) untracked file(s) present; none are touched by this update." -ForegroundColor Green
                            }

                            # --ff-only: refuse rather than create a merge commit. If
                            # the local branch has diverged (commits made on the
                            # machine), this fails loudly instead of quietly
                            # rewriting history under the operator.
                            git pull --ff-only --quiet origin $branch
                            if ($LASTEXITCODE -ne 0) {
                                Write-Host "[WARN] Repo has diverged from $remoteRef - not fast-forwardable." -ForegroundColor Yellow
                                Write-Host "  Local commits exist that the remote does not have. Not merging." -ForegroundColor Yellow
                                Write-Host "  The rest of the update continues; repo content stays as-is." -ForegroundColor Yellow
                            }
                            else {
                                $after = (git rev-parse HEAD).Trim()
                                Write-Host "[OK] Repo updated $($before.Substring(0,7)) -> $($after.Substring(0,7)) ($behind commit(s))" -ForegroundColor Green

                                # Name what changed, so an update is never silent. This
                                # is the same principle as the config render below.
                                $changed = Invoke-WithNativeStderr { git diff --name-only "$before" "$after" 2>$null }
                                if ($changed) {
                                    Write-Host "     Files changed in this update:" -ForegroundColor DarkGray
                                    $changed | Select-Object -First 12 | ForEach-Object { Write-Host "       $_" -ForegroundColor DarkGray }
                                    if (@($changed).Count -gt 12) {
                                        Write-Host "       ... and $((@($changed).Count) - 12) more" -ForegroundColor DarkGray
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        finally {
            Pop-Location
        }
    }
}

# 3c. Self-update handoff: this file is now STALE.
#
# WHY THIS EXISTS (found 2026-10-20)
#   PowerShell reads and parses the WHOLE script before executing line 1, so
#   everything above ran from the OLD install.ps1, while the repo refresh at 3b
#   has already replaced this file on disk. Nothing before step 3b re-runs.
#
#   That made every install-logic fix a NON-DELIVERABLE: a machine that ran
#   `install.ps1 -Update` executed the previous version's early steps, and the
#   operator would have to run the script a SECOND time by hand to get them.
#   Concretely, the Ollama residency step (2b) shipped in the same commit as
#   this handoff would have been skipped on the very update that introduced it.
#
#   The refresh only fast-forwards a clean tree, so a stale script and a new
#   script cannot both legitimately be running; and the handoff is keyed to a
#   content hash, so it fires exactly once per changed script and cannot loop.
if ($Update -and -not $SkipRepoPull) {
    $selfPath = $PSCommandPath
    if (-not $selfPath) { $selfPath = $MyInvocation.MyCommand.Path }
    if ($selfPath -and (Test-Path $selfPath)) {
        $selfHash = (Get-PacgateFileSha256 -Path $selfPath)
        $ranHash = $env:PACGATE_INSTALL_SCRIPT_HASH
        if ($ranHash -and $ranHash -ne $selfHash) {
            Write-Host ""
            Write-Host "[NOTICE] installer changed in this update - handing off to the new version." -ForegroundColor Cyan
            Write-Host "         Steps before the repo refresh ran from the previous script;" -ForegroundColor DarkGray
            Write-Host "         re-running now so the new steps actually take effect." -ForegroundColor DarkGray
            $childArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $selfPath, '-Update')
            if ($SkipRepoPull) { $childArgs += '-SkipRepoPull' }
            if ($ModelProfileWasRequested) {
                $childArgs += @('-ModelProfile', $ModelProfile)
            }
            $env:PACGATE_INSTALL_SCRIPT_HASH = $selfHash
            & $QmPowerShell @childArgs
            exit $LASTEXITCODE
        }
        $env:PACGATE_INSTALL_SCRIPT_HASH = $selfHash
    }
}

# 4. Create data directories
if (-not (Test-Path $DataDir)) {
    New-Item -ItemType Directory -Path $DataDir -Force | Out-Null
    Write-Host "[OK] Created $DataDir" -ForegroundColor Green
}
$OvDir = ".\openviking"
if (-not (Test-Path $OvDir)) {
    New-Item -ItemType Directory -Path $OvDir -Force | Out-Null
    Write-Host "[OK] Created $OvDir" -ForegroundColor Green
}

# 4b. Load .env values.
#
# Parsed ONCE here, outside the per-template guards below. It previously lived
# inside the OpenViking guard, which meant a missing `openviking/ov.conf.template`
# also silently skipped the UNRELATED deer-flow extensions render. Two renders,
# two guards.
$envPath = ".\.env"
$envVars = @{}
if (Test-Path $envPath) {
    Get-Content $envPath | ForEach-Object {
        if ($_ -match '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)\s*$') {
            $envVars[$Matches[1]] = $Matches[2]
        }
    }

    # 4b-0. Resolve and render the model profile before any consumer reads .env.
    #
    # A tracked compact config remains the default. The AIPC 32/16 profile writes an
    # ignored generated config and uses the same source file on every -Update, so a
    # new Qwen/Inkling option cannot drift into one machine's hand-edited YAML.
    $persistedConfig = if ($envVars.ContainsKey('DEER_FLOW_CONFIG_FILE')) {
        $envVars['DEER_FLOW_CONFIG_FILE']
    } else {
        './deer-flow-config.yaml'
    }
    $EffectiveModelProfile = Get-EffectiveModelProfile `
        -Requested $ModelProfile `
        -PersistedConfig $persistedConfig
    Write-Host "[OK] Model profile: $EffectiveModelProfile" -ForegroundColor Green

    $profileGenerated = $false
    if ($EffectiveModelProfile -eq 'Aipc32') {
        $profileConfig = Join-Path $PSScriptRoot 'deer-flow-config.aipc-32g.yaml'
        Install-Aipc32ModelProfile `
            -BundleRoot $PSScriptRoot `
            -SourceConfig (Join-Path $PSScriptRoot 'deer-flow-config.yaml') `
            -DestinationConfig $profileConfig `
            -Preflight {
                param($CandidateConfig)
                Invoke-OllamaModelPreflight `
                    -Profile 'Aipc32' `
                    -CapacityConfigPath $CandidateConfig
            } | Out-Null
        $profileGenerated = $true
    } else {
        Invoke-OllamaModelPreflight `
            -Profile 'Compact' `
            -CapacityConfigPath (Join-Path $PSScriptRoot 'deer-flow-config.yaml')
    }

    $existingVlmModel = if ($envVars.ContainsKey('OPENVIKING_VLM_MODEL')) {
        $envVars['OPENVIKING_VLM_MODEL']
    } else {
        ''
    }
    $profileValues = Get-ModelProfileEnvValues `
        -Profile $EffectiveModelProfile `
        -Requested $ModelProfileWasRequested `
        -ExistingVlmModel $existingVlmModel

    foreach ($entry in $profileValues.GetEnumerator()) {
        Set-ClientEnvValue -Path $envPath -Name $entry.Key -Value $entry.Value
        $envVars[$entry.Key] = $entry.Value
    }
    if ($profileValues.Count -gt 0) {
        Write-Host "     Persisted $($profileValues.Keys -join ', ') for $EffectiveModelProfile" -ForegroundColor DarkGray
    }
    elseif ($profileGenerated) {
        Write-Host "     Preserved custom model-role overrides for $EffectiveModelProfile" -ForegroundColor DarkGray
    }

    if ($Update) {
        if (Update-KnownLegacyModelPin `
            -Path $envPath `
            -Name 'OPENVIKING_VLM_MODEL' `
            -LegacyValues @('qwen4:35b-a3b') `
            -TargetValue 'nemotron-3.5-bolt:e4b-q8_0') {
            $envVars['OPENVIKING_VLM_MODEL'] = 'nemotron-3.5-bolt:e4b-q8_0'
            Write-Host '[OK] Migrated legacy OpenViking VLM (qwen4:35b-a3b) to nemotron-3.5-bolt:e4b-q8_0' -ForegroundColor Green
        }

        # 2026-12-27: the 1017 build is superseded by the 1214 build of the SAME
        # model - migrate a machine that pinned it to the replacement rather than
        # changing which model family it runs. The 2026-12-03 ':cloud' tag is
        # retired for good and still migrates to the Inkling master.
        if (Update-KnownLegacyModelPin `
            -Path $envPath `
            -Name 'PACGATE_MODEL_MAIN' `
            -LegacyValues @('deepseek-v4.1-flash:1017-cloud') `
            -TargetValue 'deepseek-v4.1-flash:1214-cloud') {
            $envVars['PACGATE_MODEL_MAIN'] = 'deepseek-v4.1-flash:1214-cloud'
            $env:PACGATE_MODEL_MAIN = 'deepseek-v4.1-flash:1214-cloud'
            Write-Host '[OK] Migrated legacy PACGATE_MODEL_MAIN to deepseek-v4.1-flash:1214-cloud' -ForegroundColor Green
        }
        elseif (Update-KnownLegacyModelPin `
            -Path $envPath `
            -Name 'PACGATE_MODEL_MAIN' `
            -LegacyValues @('deepseek-v4.1-flash:cloud') `
            -TargetValue 'inkling-2-small:cloud') {
            $envVars['PACGATE_MODEL_MAIN'] = 'inkling-2-small:cloud'
            $env:PACGATE_MODEL_MAIN = 'inkling-2-small:cloud'
            Write-Host '[OK] Migrated legacy PACGATE_MODEL_MAIN to inkling-2-small:cloud' -ForegroundColor Green
        }
    }
}

# 4b-i. Render OpenViking config (OPENVIKING_CONF_CONTENT) from template + secrets
#
# RENDER-AND-COMPARE, not render-if-absent.
#
# This block previously rendered ONLY when the key was missing from .env:
#
#     $needsRender = -not (Test-Path env:OPENVIKING_CONF_CONTENT) -and
#         (-not ($envVars.ContainsKey('OPENVIKING_CONF_CONTENT') -and ...))
#
# Once .env carried the key, that guard was false forever and the template was
# never read again. Verified on this box 2026-10-17: `OPENVIKING_CONF_CONTENT=` IS
# present in .env, so the guard skips and the template has not been re-rendered
# since. Commit e180fc8 changed the template's VLM from `gemma4:12b-it-q8_0` (13 GB)
# to `gemma4:12b-it-qat` (7.2 GB) on 2026-09-21 - and every machine that had already
# rendered kept q8_0, silently, across every subsequent -Update.
#
# This is the IDENTICAL defect the extensions config below was fixed for
# (see deploy/AIPC-UPDATE-GAP-ANALYSIS.md 3a). That path was converted to
# render-and-compare; this one was left behind.
#
# The container reads OPENVIKING_CONF_CONTENT from its ENVIRONMENT (verified:
# `docker exec openviking` sees the var), so .env is the authoritative source and
# this is the right place to fix it. openviking/ov.conf on the host is
# container-generated state and is deliberately left alone.
$ovTemplate = ".\openviking\ov.conf.template"
if ((Test-Path $envPath) -and (Test-Path $ovTemplate)) {
    $ovKey = $envVars['OPENVIKING_ROOT_API_KEY']
    if (-not $ovKey -or $ovKey -match '^change-me') {
        # Cannot render without a usable key. Preserve the previous lenient
        # behaviour (do not fail an otherwise-good install) but SAY so, because a
        # silent skip is what hid this class of drift.
        Write-Host "[WARN] OPENVIKING_ROOT_API_KEY is unset or still 'change-me' - not re-rendering OPENVIKING_CONF_CONTENT." -ForegroundColor Yellow
    } else {
        # Account-store DB password: compose wires POSTGRES_PASSWORD from
        # PACGATE_DB_PASSWORD, and the ov.conf template ships the literal placeholder
        # ${POSTGRES_PASSWORD}. It must be substituted from the SAME source or a fresh
        # install gets an unusable credential baked in (verified: a stale/placeholder
        # account-store password crashes openviking 0.5.7 at startup, and 0.5.6 silently
        # serves the file account store instead).
        $ovDbPw = $envVars['PACGATE_DB_PASSWORD']
        if ($ovDbPw -and $ovDbPw -notmatch '^change-me') {
            $renderDbPassword = $ovDbPw
        } else {
            $renderDbPassword = ''
            Write-Host "[WARN] PACGATE_DB_PASSWORD unset or placeholder - leaving `${POSTGRES_PASSWORD} in OPENVIKING_CONF_CONTENT; the account store cannot authenticate." -ForegroundColor Yellow
        }

        # OpenViking MEMORY-EXTRACTION model is a per-machine tier decision, not a
        # repo constant. The pinned model must FIT the AIPC card: extraction on a
        # model that does not fit does not error, it silently writes no memory.
        # The template default is therefore the 9.8 GB tag that fits a 16 GB
        # HX370/HX470 card; a big-memory box (Ryzen AI MAX 395, 128 GB) opts up here.
        #
        # This lives in .env because .env survives `git pull`. Editing the template
        # on a client machine would be overwritten by the next update, silently
        # reverting a deliberate upgrade. Unset = keep the template default.
        $ovVlm = $envVars['OPENVIKING_VLM_MODEL']
        $conf = Get-OpenVikingDesiredConfig `
            -TemplatePath $ovTemplate `
            -RootApiKey $ovKey `
            -PostgresPassword $renderDbPassword `
            -VlmModel $ovVlm
        $minified = ($conf -replace '(?m)^\s*//.*$', '' -replace '\r?\n', '' -replace '\s{2,}', ' ')

        $ovExisting = if ($envVars.ContainsKey('OPENVIKING_CONF_CONTENT')) { $envVars['OPENVIKING_CONF_CONTENT'] } else { '' }
        # Compare minified-to-minified so a whitespace-only difference does not look
        # like a change and churn the file on every run.
        $ovUnchanged = ($null -ne $ovExisting) -and ($ovExisting.Trim() -eq $minified.Trim())

        if ($ovUnchanged) {
            Write-Host "[OK] OPENVIKING_CONF_CONTENT already current" -ForegroundColor Green
        } else {
            # Rewrite IN PLACE: preserve every other line, including comments and
            # secrets. Appending here would leave the stale line above the new one,
            # and docker compose's last-one-wins behaviour would make that "work"
            # while the file silently accumulated a stale copy on every update.
            $ovLines = Get-Content $envPath
            $ovFound = $false
            $ovOut = foreach ($line in $ovLines) {
                if ($line -match '^\s*OPENVIKING_CONF_CONTENT\s*=') {
                    $ovFound = $true
                    "OPENVIKING_CONF_CONTENT=$minified"
                } else { $line }
            }
            if (-not $ovFound) {
                # Append with an explicit leading newline: PowerShell 5.1's Add-Content
                # glues the new line onto the last line when .env has no trailing
                # newline, fusing e.g. OPENVIKING_API_KEY=<val> with
                # OPENVIKING_CONF_CONTENT=<json> on one line (corrupting both).
                $rawEnv = [System.IO.File]::ReadAllText((Resolve-Path $envPath))
                $prefix = if ($rawEnv.Length -eq 0 -or $rawEnv.EndsWith("`n")) { '' } else { "`r`n" }
                $ovOut = @($ovLines)
                $ovOut += "$prefix" + "OPENVIKING_CONF_CONTENT=$minified"
            }
            # No BOM: docker compose chokes on a BOM in .env, and Set-Content adds one
            # by default on Windows PowerShell.
            #
            # Resolve to an ABSOLUTE path first. `$envPath` is ".\\.env", and .NET's
            # current directory does NOT follow PowerShell's Set-Location - so a
            # relative path here can silently write somewhere other than the
            # directory this script believes it is in. The original AppendAllText
            # called Resolve-Path for exactly this reason; keep that property.
            [System.IO.File]::WriteAllLines((Resolve-Path $envPath), $ovOut, [System.Text.UTF8Encoding]::new($false))
            Write-Host "[OK] Rendered OPENVIKING_CONF_CONTENT from template (it was stale)" -ForegroundColor Green

            # Name what changed. The silent version of this is what let q8_0 survive
            # the qat rename, and the VLM is the one lane whose staleness is invisible
            # at runtime - extraction still works, just on a 13 GB model instead of 7.2.
            $ovModels = @{}
            foreach ($ovM in [regex]::Matches($minified, '"model":\s*"([^"]+)"')) {
                $ovModels[$ovM.Groups[1].Value] = $true
            }
            foreach ($ovName in $ovModels.Keys) {
                if ($ovName -notmatch 'nomic-embed') {
                    Write-Host "     OpenViking VLM now: $ovName" -ForegroundColor Yellow
                }
            }
            if ($ovModels.ContainsKey('nemotron-3.5-bolt:e4b-q8_0')) {
                Write-Host "     NOTE: the VLM shares the Low-tier model - one resident model serves both roles, so it adds no VRAM." -ForegroundColor DarkGray
            }

            # Same-run visibility: docker compose reads ${OPENVIKING_CONF_CONTENT}
            # from the process environment, so this avoids needing a second run.
            $envVars['OPENVIKING_CONF_CONTENT'] = $minified
            $env:OPENVIKING_CONF_CONTENT = $minified
        }
    }
}

# 4b-i-2. Propagate deploy-managed settings into the ov.conf file OpenViking reads.
#
# OpenViking reads ./openviking/ov.conf (bind-mounted to /app/.openviking/ov.conf),
# NOT the OPENVIKING_CONF_CONTENT env var - the env only SEEDS that file on FIRST
# boot. So the .env render above reaches a fresh install but not an existing
# install. The original VLM-only sync fixed model-tag drift, but still stranded
# account_store and memory.extraction_output_format in existing files.
#
# Merge the deploy-owned template properties into the runtime file while preserving
# container-generated state, especially server.root_api_key. Unknown properties
# also survive the merge. Section 7c restarts openviking when the effective config
# changes.
$script:ovConfChanged = $false
$ovConfFile = ".\openviking\ov.conf"
$ovConfTpl = ".\openviking\ov.conf.template"
if ((Test-Path $ovConfFile) -and (Test-Path $ovConfTpl)) {
    try {
        $ovKey = if ($envVars.ContainsKey('OPENVIKING_ROOT_API_KEY')) {
            $envVars['OPENVIKING_ROOT_API_KEY']
        } else { '' }
        # Mirror of the render-site substitution: the account-store password
        # placeholder must resolve to PACGATE_DB_PASSWORD (compose maps
        # POSTGRES_PASSWORD from it), otherwise the merged ov.conf keeps a literal
        # ${POSTGRES_PASSWORD} and the account store cannot authenticate.
        $ovDbPw = $envVars['PACGATE_DB_PASSWORD']
        if ($ovDbPw -and $ovDbPw -notmatch '^change-me') {
            $mergeDbPassword = $ovDbPw
        } else {
            $mergeDbPassword = ''
            Write-Host "[WARN] PACGATE_DB_PASSWORD unset or placeholder - the merged ov.conf will keep `${POSTGRES_PASSWORD}; the account store cannot authenticate." -ForegroundColor Yellow
        }
        $ovVlm = $envVars['OPENVIKING_VLM_MODEL']
        $ovTplRaw = Get-OpenVikingDesiredConfig `
            -TemplatePath $ovConfTpl `
            -RootApiKey $ovKey `
            -PostgresPassword $mergeDbPassword `
            -VlmModel $ovVlm

        $ovDesired = $ovTplRaw | ConvertFrom-Json
        $ovConfBefore = Get-Content $ovConfFile -Raw -Encoding UTF8
        $ovCurrent = $ovConfBefore | ConvertFrom-Json
        $beforeJson = $ovCurrent | ConvertTo-Json -Depth 50 -Compress
        $ovMerged = Merge-OpenVikingConfig -Existing $ovCurrent -Desired $ovDesired
        $afterJson = $ovMerged | ConvertTo-Json -Depth 50 -Compress
    }
    catch {
        Write-Host "[WARN] Could not merge OpenViking config: $($_.Exception.Message)" -ForegroundColor Yellow
        Write-Host "       Existing $ovConfFile was left unchanged." -ForegroundColor Yellow
        $afterJson = $null
        $beforeJson = $null
    }

    if ($afterJson -and $beforeJson -ne $afterJson) {
        Copy-Item $ovConfFile ("$ovConfFile.bak." + (Get-Date -Format 'yyyyMMddHHmmss')) -Force
        $ovConfNew = $ovMerged | ConvertTo-Json -Depth 50
        [System.IO.File]::WriteAllText(
            (Resolve-Path $ovConfFile),
            $ovConfNew,
            [System.Text.UTF8Encoding]::new($false)
        )
        Write-Host "[OK] OpenViking ov.conf synchronized from template (openviking restart applies it)" -ForegroundColor Green
        Write-Host "     OpenViking ov.conf VLM: $($ovMerged.vlm.model)" -ForegroundColor Gray
        $script:ovConfChanged = $true
    }
}

# 4b-ii. Render deer-flow MCP extensions config (gitignored; compose mounts it :ro).
#
# Guarded by ITS OWN template, not OpenViking's - the two are unrelated.
# Without this, a fresh clone gets a Docker-created directory at the mount
# path and deer-flow's OpenViking recall (OV-2a) silently fails.
#
# RENDER-AND-COMPARE, not render-if-absent.
#
# This block previously rendered ONLY when the file was missing
# (`-not (Test-Path $dfRendered)`), which silently dropped every later
# template change. Commit 453646f added the `pacgate` MCP server (so the
# agent can query legal databases) and fixed the OpenViking X-API-Key in the
# TEMPLATE - but any machine that had already rendered kept the old file,
# retaining the broken key and never gaining pacgate. No error, no warning.
# The template changed three more times afterwards with the same outcome.
# See deploy/AIPC-UPDATE-GAP-ANALYSIS.md.
#
# Now the file is regenerated every run and compared. Identical content is a
# no-op; changed content is backed up before replacement, and the change is
# reported so an update is never silent.
$dfTemplate = ".\deer-flow-extensions-config.template.json"
$dfRendered = ".\deer-flow-extensions-config.json"
if (Test-Path $dfTemplate) {
        $dfKey = $envVars['OPENVIKING_ROOT_API_KEY']

        # ---------------------------------------------------------------------------
        # OpenViking 0.5.x: the ROOT key no longer opens the data API.
        #
        # Measured 2026-11-25 on v0.5.6: POSTing /mcp with the root key returns
        #   -32001 "ROOT API keys cannot access tenant-scoped data APIs in api_key mode."
        # The allow-list is /api/v1/system/*, /api/v1/admin, /observer, /console, /tasks, so
        # the root key can still ADMINISTER but cannot READ or WRITE memory. deer-flow puts
        # this key on every OpenViking MCP call, so on 0.5.x a root key silently disables
        # memory recall for the whole agent - no error the model can see, just empty results.
        #
        # The replacement is a per-account USER key the SERVER issues (it is salted per
        # account/user, so it cannot be derived from the root key or committed here).
        # Provision it once through the one surface the root key may still use.
        #
        # Idempotent and best-effort: reuse whatever .env already holds when it
        # still authenticates; re-issue when it does not; never fail the install on it.
        # An install that cannot reach OpenViking yet still renders with the root
        # key (correct for 0.4.16) and is repaired later by
        # scripts/ov-issue-service-key.ps1.
        $dfSvcKey = $envVars['OPENVIKING_SERVICE_KEY']
        $script:ovServiceKeyRotated = $false
        # OpenViking keys are base64url-ish. Validate the shape before any value is
        # interpolated into a shell command line inside the container.
        $ovKeyCharset = '^[A-Za-z0-9._-]+$'
        # The container does NOT receive OPENVIKING_ROOT_API_KEY in its
        # environment - the root key lives only in this .env. The admin API call
        # below therefore has to carry the key inside the docker exec command line,
        # the same approach scripts/ov-issue-service-key.ps1 uses; writing the bare
        # `$OPENVIKING_ROOT_API_KEY` there expands to an empty header inside the
        # container and every re-issue fails silently.
        $ovRootKeyLiteral = if ($dfKey -and $dfKey -match $ovKeyCharset) { $dfKey } else { '' }
        # Probe returns the HTTP status only. 401/403 means the key no longer
        # authenticates (account store swapped, key rotated elsewhere); any other
        # non-200 (unreachable, 5xx) is NOT proof the key is bad, so it is left
        # alone rather than rotated out from under a working install.
        $ovProbe = {
            param([string]$Key)
            $probeBody = '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"install-probe","version":"1"}}}'
            (Invoke-WithNativeStderr { docker exec openviking sh -c "curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:1933/mcp -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' -H 'X-API-Key: $Key' -d '$probeBody'" } | Out-String).Trim()
        }
        $ovAlive = (Invoke-WithNativeStderr { docker ps --filter 'name=^openviking$' --format '{{.Names}}' } | Out-String).Trim()
        if ($dfSvcKey -and $dfSvcKey -notmatch '^change-me' -and $ovAlive -eq 'openviking') {
            if ($dfSvcKey -notmatch $ovKeyCharset) {
                Write-Host "[WARN] OPENVIKING_SERVICE_KEY contains unexpected characters; re-issuing." -ForegroundColor Yellow
                $dfSvcKey = $null
            } else {
                $probeCode = & $ovProbe $dfSvcKey
                if ($probeCode -eq '401' -or $probeCode -eq '403') {
                    Write-Host "[WARN] The OpenViking service key in .env no longer authenticates (HTTP $probeCode); re-issuing." -ForegroundColor Yellow
                    $dfSvcKey = $null
                }
            }
        }
        if (-not $dfSvcKey -or $dfSvcKey -match '^change-me') {
            $issued = $null
            if ($ovAlive -eq 'openviking' -and -not $ovRootKeyLiteral) {
                Write-Host "[WARN] OPENVIKING_ROOT_API_KEY contains unexpected characters; not passing it to docker exec." -ForegroundColor Yellow
            }
            if ($ovAlive -eq 'openviking' -and $ovRootKeyLiteral) {
                $issueBody = '{"user_id":"pacgate-service","role":"admin"}'
                $prevEap = $ErrorActionPreference
                $ErrorActionPreference = 'Continue'
                try {
                    $raw = Invoke-WithNativeStderr { docker exec openviking sh -c "curl -s -X POST http://127.0.0.1:1933/api/v1/admin/accounts/default/users -H 'Content-Type: application/json' -H 'X-API-Key: $ovRootKeyLiteral' -d '$issueBody'" }
                    if ($raw) {
                        try { $o = ($raw | Out-String) | ConvertFrom-Json; if ($o.result.user_key) { $issued = $o.result.user_key } } catch { }
                    }
                    if (-not $issued) {
                        $raw2 = Invoke-WithNativeStderr { docker exec openviking sh -c "curl -s -X POST http://127.0.0.1:1933/api/v1/admin/accounts/default/users/pacgate-service/key -H 'Content-Type: application/json' -H 'X-API-Key: $ovRootKeyLiteral'" }
                        if ($raw2) {
                            try { $o2 = ($raw2 | Out-String) | ConvertFrom-Json; if ($o2.result.user_key) { $issued = $o2.result.user_key } } catch { }
                        }
                    }
                } finally { $ErrorActionPreference = $prevEap }
            }
            if ($issued) {
                $dfSvcKey = $issued
                $envVars['OPENVIKING_SERVICE_KEY'] = $dfSvcKey
                $script:ovServiceKeyRotated = $true
                $txt = Get-Content $envPath -Raw
                $envLine = "OPENVIKING_SERVICE_KEY=$issued"
                if ($txt -match '(?m)^\s*OPENVIKING_SERVICE_KEY\s*=') {
                    $txt = [regex]::Replace($txt, '(?m)^\s*OPENVIKING_SERVICE_KEY\s*=.*$', $envLine.Replace('$','$$$$'))
                } else {
                    $txt = $txt.TrimEnd() + "`r`n" + $envLine + "`r`n"
                }
                [System.IO.File]::WriteAllText($envPath, $txt, (New-Object System.Text.UTF8Encoding($false)))
                Write-Host "[OK] Issued the OpenViking service key (0.5.x refuses the root key on /mcp)" -ForegroundColor Green
            } else {
                # 0.4.16, or openviking not up yet: the root key is still what works there.
                Write-Host "[ .. ] No OpenViking service key yet - rendering with the root key (correct for 0.4.x; run scripts/ov-issue-service-key.ps1 after upgrading)" -ForegroundColor DarkGray
                $dfSvcKey = $dfKey
            }
        }
        if (-not $dfKey -or $dfKey -match '^change-me') {
            # No usable key: we cannot render. A missing file is fatal (compose
            # mounts it :ro, so deer-flow memory recall breaks); an existing file
            # is left alone rather than failing an otherwise-good update.
            if (Test-Path $dfRendered) {
                Write-Host "[WARN] OPENVIKING_ROOT_API_KEY is unset or still 'change-me'." -ForegroundColor Yellow
                Write-Host "  Keeping the existing $dfRendered unchanged (cannot re-render without the key)." -ForegroundColor Yellow
            } else {
                Write-Host "ERROR: $dfRendered missing and OPENVIKING_ROOT_API_KEY is unset or still 'change-me'." -ForegroundColor Red
                Write-Host "  Set OPENVIKING_ROOT_API_KEY in .env, then re-run. compose.prod.yaml mounts this" -ForegroundColor Yellow
                Write-Host "  file :ro, so a missing file breaks deer-flow memory recall (OV-2a)." -ForegroundColor Yellow
                exit 1
            }
        } else {
            # (0.5.x) The openviking entry X-API-Key is the ACCOUNT-SCOPED service key:
            # not the app key and not the root key, because /mcp rejects root keys.
            # -Encoding UTF8: PS 5.1 on a Chinese-locale host decodes BOM-less files as
            # file, which makes openviking return 401 and rolls back the entire MCP
            # tool load (deer-flow uses asyncio.gather). See handbook finding #2.
            # -Encoding UTF8: PS 5.1 on a Chinese-locale host decodes BOM-less files as
            # ANSI/GBK; the template carries Chinese text and must stay UTF-8.
            # Pacgate 2026-10-30: MERGE, do not overwrite.
            #
            # WHY: the render used to write the template's server set verbatim over
            # whatever was on disk. Measured on a fixture (template = 3 servers,
            # rendered = 6): the operator's `yuandian-law` and `pkulaw-law-search`
            # were removed and the run NAMED ONLY `firecrawl`, because the change
            # report compared against a hardcoded $knownServers list. A live machine
            # carrying 30 legal-database connectors would lose 27 of them, and the
            # message would name three at most.
            #
            # The rendered file is gitignored, so no reviewer can see this loss in a
            # diff - the machine simply stops answering legal queries. The rule now
            # is: the template may ADD or UPDATE a server, never remove one. A
            # removal is only ever an explicit operator action.
            # The template's openviking entry uses the SERVICE key placeholder (0.5.x), NOT the
            # server's root key: /mcp refuses root keys with -32001. Replacing the wrong
            # placeholder is a no-op that leaves a literal placeholder in the rendered file,
            # which makes openviking return 401 and rolls back the entire MCP tool load.
            $dfRaw  = (Get-Content $dfTemplate -Raw -Encoding UTF8).Replace('${OPENVIKING_SERVICE_KEY}', $dfSvcKey)
            $dfTpl  = $null
            try { $dfTpl = $dfRaw | ConvertFrom-Json } catch { $dfTpl = $null }

            if ($null -eq $dfTpl) {
                # A template we cannot parse cannot be merged, and a merge is the only
                # safe write. Prefer the previously working config over a broken
                # template: an unparseable template is a repo bug, not a reason to
                # overwrite a live connector set with something deer-flow cannot load.
                Write-Host "[WARN] $dfTemplate is not valid JSON; not rendering $dfRendered from it." -ForegroundColor Yellow
                if (Test-Path $dfRendered) {
                    Write-Host "       Keeping the existing $dfRendered unchanged." -ForegroundColor Yellow
                } else {
                    Write-Host "       ERROR: $dfRendered does not exist and the template cannot be used." -ForegroundColor Red
                    Write-Host "       Fix $dfTemplate, then re-run install.ps1." -ForegroundColor Yellow
                    exit 1
                }
            }

            $dfExisting = if (Test-Path $dfRendered) {
                [System.IO.File]::ReadAllText((Join-Path $PWD $dfRendered))
            } else { $null }

            $existingServers = @{}
            $mergeOk = $false
            if ($null -eq $dfTpl) {
                # Warned above. Nothing is written.
                $mergeOk = $false
            } elseif ($null -eq $dfExisting) {
                # First run: nothing to preserve, the template IS the config.
                $mergeOk = $true
            } else {
                try {
                    $old = $dfExisting | ConvertFrom-Json
                    if ($old.mcpServers) {
                        foreach ($p in $old.mcpServers.PSObject.Properties) { $existingServers[$p.Name] = $p.Value }
                    }
                    $mergeOk = $true
                } catch {
                    # Unparseable existing config: do not clobber it on the strength
                    # of a guess. Keep it, warn, and let the operator decide.
                    Write-Host "[WARN] $dfRendered is not valid JSON; leaving it untouched." -ForegroundColor Yellow
                    Write-Host "       Fix or delete it, then re-run. A config that cannot be" -ForegroundColor Yellow
                    Write-Host "       parsed cannot be merged, and overwriting it would discard" -ForegroundColor Yellow
                    Write-Host "       every connector on this machine." -ForegroundColor Yellow
                }
            }

            $df = $dfRaw
            if ($mergeOk) {
                $templateServers = @{}
                if ($dfTpl.mcpServers) {
                    foreach ($p in $dfTpl.mcpServers.PSObject.Properties) { $templateServers[$p.Name] = $p.Value }
                }

                # Deterministic order matters twice: ConvertTo-Json preserves
                # hashtable iteration order, which is NOT stable across processes - so
                # without sorting the rendered text differs on every run and the
                # "already current" comparison never matches.
                #
                # Sorting per-SET is not enough. A server is "gained" on the run that
                # introduces it and "both" on every later run, so its position would
                # move from last to sorted - the file changes once more and writes a
                # second, spurious backup. Verified by STEP 4 of
                # test-update-end-to-end.ps1 ("no redundant backup on a no-op run").
                # The merged map is therefore ordered by the union of keys, so a
                # server's position depends only on its name.
                $kept   = @($existingServers.Keys | Where-Object { -not $templateServers.ContainsKey($_) } | Sort-Object)
                $gained = @($templateServers.Keys | Where-Object { -not $existingServers.ContainsKey($_) } | Sort-Object)

                $mergedServers = [ordered]@{}
                $allKeys = @(($templateServers.Keys + $existingServers.Keys) | Sort-Object -Unique)
                foreach ($k in $allKeys) {
                    if ($templateServers.ContainsKey($k)) { $mergedServers[$k] = $templateServers[$k] }
                    else { $mergedServers[$k] = $existingServers[$k] }
                }

                # A server entry the OPERATOR added on this machine is the only
                # thing the merge preserves today, and it only looks at `mcpServers`.
                # Top-level keys the template does not mention - notably
                # `mcpInterceptors`, which wires our argument-rewrite interceptor -
                # would be dropped on every re-render, and the failure is silent:
                # MCP tools just stop getting their arguments rewritten. Preserve
                # any top-level key the template does not declare, same rule as
                # for servers: the template may add or update, never remove.
                if ($null -ne $dfExisting) {
                    try { $oldTop = $dfExisting | ConvertFrom-Json } catch { $oldTop = $null }
                    if ($null -ne $oldTop) {
                        foreach ($prop in $oldTop.PSObject.Properties) {
                            if ($prop.Name -ne 'mcpServers' -and -not ($dfTpl.PSObject.Properties.Name -contains $prop.Name)) {
                                $dfTpl | Add-Member -NotePropertyName $prop.Name -NotePropertyValue $prop.Value -Force
                            }
                        }
                    }
                }

                $dfTpl.mcpServers = [pscustomobject]$mergedServers
                $df = $dfTpl | ConvertTo-Json -Depth 32

                if ($kept.Count -gt 0) {
                    Write-Host "[OK] Preserved $($kept.Count) connector(s) not in the template: $($kept -join ', ')" -ForegroundColor Green
                    Write-Host "     The template ADDS and UPDATES only. To remove one of these," -ForegroundColor DarkGray
                    Write-Host "     delete its entry from $dfRendered by hand." -ForegroundColor DarkGray
                }
                if ($gained.Count -gt 0) {
                    # "gained" is the phrase test-install-render.ps1 asserts on, and it
                    # is what an operator scanning a long install log recognises. Keep
                    # it even though the line now sits beside the Preserved report.
                    Write-Host "     MCP servers gained: $($gained -join ', ')" -ForegroundColor Yellow
                }
            }

            # Compare with line endings normalised, so a CRLF/LF difference alone
            # does not look like a change and churn backups on every run.
            function Get-NormText([string]$s) {
                if ($null -eq $s) { return $null }
                return ($s -replace "`r`n", "`n").TrimEnd()
            }
            $dfUnchanged = ($null -ne $dfExisting) -and ((Get-NormText $dfExisting) -eq (Get-NormText $df))

            if ($dfUnchanged) {
                Write-Host "[OK] $dfRendered already current" -ForegroundColor Green
            } elseif (-not $mergeOk) {
                # Warned above; writing here would destroy the connector set.
            } else {
                if ($null -ne $dfExisting) {
                    $dfStamp = Get-Date -Format 'yyyyMMdd-HHmmss'
                    $dfBackup = "$dfRendered.bak.$dfStamp"
                    Copy-Item -LiteralPath $dfRendered -Destination $dfBackup -Force
                    Write-Host "[OK] Previous $dfRendered backed up to $dfBackup" -ForegroundColor Green
                }

                # Write BOM-free UTF-8. PowerShell 5.1's `Set-Content -Encoding UTF8`
                # prepends a UTF-8 BOM, which deer-flow's JSON parser rejects
                # ("Unexpected UTF-8 BOM"). Use .NET WriteAllText with a no-BOM
                # UTF8Encoding so the rendered config is valid JSON.
                [System.IO.File]::WriteAllText(
                    (Join-Path $PWD $dfRendered),
                    $df,
                    [System.Text.UTF8Encoding]::new($false)
                )
                Write-Host "[OK] Rendered $dfRendered from template" -ForegroundColor Green
            }
        }
    }

# 4c. Derive GATEWAY_CORS_ORIGINS (browser sign-in/register gate).
#
# The gateway rejects auth POSTs whose Origin header is not in this list
# (csrf_middleware is_allowed_auth_origin). Browsers ALWAYS send Origin on
# POST, so a user browsing http://<machine-host>:8089 gets 403 "Cross-site
# auth request denied." on EVERY sign-in and registration attempt when the
# list is localhost-only - the compose default. Verified 2026-09-20:
#   POST /api/v1/auth/login/local with Origin http://192.168.8.88:8089 -> 403
#   same POST with Origin http://localhost:8089 -> 401 (gate passed)
# The same-origin escape does NOT work behind our ingress chain (nginx ->
# Next.js rewrite -> gateway): Next.js rewrites Host to the gateway's
# authority, so the gateway can never see the browser's LAN host.
#
# This step auto-derives the machine's own browser origins and appends them
# to .env when the operator has not set GATEWAY_CORS_ORIGINS. Existing
# values are NEVER overwritten - a machine whose operator deliberately set
# the list keeps it; a localhost-only value earns a loud warning instead.
$gwCors = if ($envVars.ContainsKey('GATEWAY_CORS_ORIGINS')) { $envVars['GATEWAY_CORS_ORIGINS'] } else { $null }
if ([string]::IsNullOrWhiteSpace($gwCors)) {
    # Derive this machine's browser origins. The browser may reach the
    # ingress via ANY of: hostname, every non-loopback IPv4, or localhost.
    # Each is http://<host>:<published-port>. The ports must be DERIVED
    # (docker compose port <svc> <container-port>), not hardcoded - this dev box
    # publishes 8081 while compose declares 8089, and an AIPC may have either.

    $corsHosts = New-Object System.Collections.Generic.List[string]
    $corsHosts.Add('localhost')
    try { $corsHosts.Add(([System.Net.Dns]::GetHostName()).ToLower()) } catch { }
    try {
        $lanIps = [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces() |
            Where-Object { $_.OperationalStatus -eq 'Up' -and $_.NetworkInterfaceType -ne 'Loopback' } |
            ForEach-Object { $_.GetIPProperties().UnicastAddresses } |
            Where-Object { $_.Address.AddressFamily -eq [System.Net.Sockets.AddressFamily]::InterNetwork } |
            ForEach-Object { $_.Address.ToString() } |
            Where-Object { $_ -notmatch '^(127\.|169\.254\.)' }
        foreach ($ip in $lanIps) { if (-not $corsHosts.Contains($ip)) { $corsHosts.Add($ip) } }
    } catch { }

    # Derive BOTH published browser ports, not just the ingress port.
    #
    # Defect fixed 2026-10-19. This used to emit http://<host>:<nginx-port> only.
    # Because compose declares ${GATEWAY_CORS_ORIGINS:-<default>}, writing that
    # narrower value into .env REPLACED a better default - the compose default
    # lists both :8089 and :8090, and the derived value silently dropped :8090.
    # Measured consequence on the dev box: a browser on :8090 was refused by the
    # gateway (403 "Cross-site auth request denied") while :8089 worked, so the
    # machine appeared to have a broken auth service rather than a missing origin.
    #
    # :8090 is deer-flow-frontend's published port and serves the same app; both
    # are legitimate sign-in origins. Enumerate the ports compose actually
    # publishes for nginx (80) and deer-flow-frontend (3000) and fall back to the
    # declared defaults when the stack is not up yet (first install runs this
    # before `up`).
    $corsPorts = New-Object System.Collections.Generic.List[string]
    foreach ($svcPort in @(@('nginx', '80', '8089'), @('deer-flow-frontend', '3000', '8090'))) {
        $svcName = $svcPort[0]; $containerPort = $svcPort[1]; $fallback = $svcPort[2]
        $published = $null
        try {
            $out = Invoke-WithNativeStderr { (docker compose -f compose.prod.yaml port $svcName $containerPort 2>$null | Out-String).Trim() }
            if ($out -match ':(\d+)\s*$') { $published = $Matches[1] }
        } catch { $published = $null }
        if (-not $published) { $published = $fallback }
        if (-not $corsPorts.Contains($published)) { $corsPorts.Add($published) }
    }

    $derivedOrigins = ($corsHosts | ForEach-Object { $h = $_; $corsPorts | ForEach-Object { "http://${h}:$_" } }) -join ','
    # Compose reads ${GATEWAY_CORS_ORIGINS:-...} - the value must be SET in
    # .env so it overrides the compose default, which is localhost-only.
    $rawEnv = [System.IO.File]::ReadAllText((Resolve-Path $envPath))
    $prefix = if ($rawEnv.Length -eq 0 -or $rawEnv.EndsWith("`n")) { '' } else { "`r`n" }
    [System.IO.File]::AppendAllText(
        (Resolve-Path $envPath),
        "$prefix" + "GATEWAY_CORS_ORIGINS=$derivedOrigins`r`n",
        [System.Text.UTF8Encoding]::new($false)
    )
    $envVars['GATEWAY_CORS_ORIGINS'] = $derivedOrigins
    Write-Host "[OK] Derived GATEWAY_CORS_ORIGINS for this machine: $derivedOrigins" -ForegroundColor Green
    Write-Host "     Browser sign-in/register now accepts this machine's hostname and LAN IP." -ForegroundColor Gray
    Write-Host "     Feeds BOTH origin gates (gateway CORS + frontend trusted origins)." -ForegroundColor Gray
    if ($corsPorts.Count -gt 1) {
        Write-Host "     Ports covered: $(($corsPorts | ForEach-Object { $_ }) -join ', ') (ingress + frontend)." -ForegroundColor Gray
    }
    if ($corsPorts -notcontains '8089') {
        Write-Host "     NOTE: the ingress port is $($corsPorts[0]) (not the default 8089); origins use it." -ForegroundColor Gray
    }
}
else {
    $corsSet = $gwCors.Split(',') | ForEach-Object { $_.Trim() } | Where-Object { $_ }
    $onlyLocal = ($corsSet.Count -gt 0) -and -not ($corsSet | Where-Object { $_ -notmatch '^http://(localhost|127\.0\.0\.1)' })
    if ($onlyLocal) {
        # Loud, specific, actionable: this exact value produces the 403 that
        # looks like a broken auth service. The check cannot auto-fix it -
        # an operator who SET the value may be deliberately restricting access.
        Write-Host "[WARN] GATEWAY_CORS_ORIGINS is localhost-only ($gwCors)." -ForegroundColor Yellow
        Write-Host "       Users browsing http://<machine-host>:8089 will get 403 on sign-in" -ForegroundColor Yellow
        Write-Host "       and registration ('Cross-site auth request denied.')." -ForegroundColor Yellow
        Write-Host "       Fix: add this machine's browser origin to .env, e.g." -ForegroundColor Yellow
        $fixHost = try { [System.Net.Dns]::GetHostName().ToLower() } catch { '<machine-host>' }
        Write-Host "         GATEWAY_CORS_ORIGINS=http://${fixHost}:8089,http://${fixHost}:8090,$gwCors" -ForegroundColor Gray
        Write-Host "       then re-run this script." -ForegroundColor Yellow
    }
    else {
        # Present-but-incomplete is the AIPC failure mode, not localhost-only.
        #
        # Fixed 2026-10-19. The old code only WARNed when the value was
        # localhost-only, and did nothing when it covered some hosts but not all
        # published ports. On a client AIPC the installer had already written
        # http://<host>:8089 for the ingress port only, so re-running -Update
        # found the key present, skipped derivation, and left :8090 dead for
        # ever: the machine stayed 403 on the frontend port across every
        # upgrade, and no release could fix it. A value that is missing hosts or
        # ports is a defect, not a preference.
        #
        # Repair is ADDITIVE ONLY. Origins are never removed, so an operator who
        # deliberately allowlisted extra hosts keeps them, and narrowing access
        # by hand still works because a fully-covered list is left untouched.
        $corsPorts = New-Object System.Collections.Generic.List[string]
        foreach ($svcPort in @(@('nginx', '80', '8089'), @('deer-flow-frontend', '3000', '8090'))) {
            $published = $null
            try {
                $out = Invoke-WithNativeStderr { (docker compose -f compose.prod.yaml port $svcPort[0] $svcPort[1] 2>$null | Out-String).Trim() }
                if ($out -match ':(\d+)\s*$') { $published = $Matches[1] }
            } catch { $published = $null }
            if (-not $published) { $published = $svcPort[2] }
            if (-not $corsPorts.Contains($published)) { $corsPorts.Add($published) }
        }
        $corsHosts = New-Object System.Collections.Generic.List[string]
        # localhost MUST be in the additive set too. It is the origin used when
        # someone browses the app ON the AIPC itself, and the historical .env
        # written by the old derivation had it only for :8089.
        $corsHosts.Add('localhost')
        try { $corsHosts.Add(([System.Net.Dns]::GetHostName()).ToLower()) } catch { }
        try {
            $lanIps = [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces() |
                Where-Object { $_.OperationalStatus -eq 'Up' -and $_.NetworkInterfaceType -ne 'Loopback' } |
                ForEach-Object { $_.GetIPProperties().UnicastAddresses } |
                Where-Object { $_.Address.AddressFamily -eq [System.Net.Sockets.AddressFamily]::InterNetwork } |
                ForEach-Object { $_.Address.ToString() } |
                Where-Object { $_ -notmatch '^(127\.|169\.254\.)' }
            foreach ($ip in $lanIps) { if (-not $corsHosts.Contains($ip)) { $corsHosts.Add($ip) } }
        } catch { }

        $existing = New-Object System.Collections.Generic.List[string]
        foreach ($o in $corsSet) { if (-not $existing.Contains($o)) { $existing.Add($o) } }
        $added = New-Object System.Collections.Generic.List[string]
        foreach ($h in $corsHosts) {
            foreach ($p in $corsPorts) {
                $candidate = "http://${h}:${p}"
                if (-not $existing.Contains($candidate)) { $existing.Add($candidate); $added.Add($candidate) }
            }
        }

        if ($added.Count -gt 0) {
            $merged = $existing -join ','
            $rawEnv = [System.IO.File]::ReadAllText((Resolve-Path $envPath))
            $lines = [regex]::Split($rawEnv, '\r\n|\n')
            $out = New-Object System.Collections.Generic.List[string]
            $replaced = $false
            foreach ($line in $lines) {
                if (-not $replaced -and $line -match '^\s*GATEWAY_CORS_ORIGINS\s*=') {
                    $out.Add("GATEWAY_CORS_ORIGINS=$merged"); $replaced = $true
                } else { $out.Add($line) }
            }
            $text = ($out -join "`r`n")
            if (-not $text.EndsWith("`r`n")) { $text += "`r`n" }
            [System.IO.File]::WriteAllText((Resolve-Path $envPath), $text, [System.Text.UTF8Encoding]::new($false))
            $envVars['GATEWAY_CORS_ORIGINS'] = $merged
            Write-Host "[OK] GATEWAY_CORS_ORIGINS was incomplete - added $($added.Count) origin(s)." -ForegroundColor Green
            Write-Host "     Added: $($added -join ', ')" -ForegroundColor Gray
            Write-Host "     Both origin gates (gateway + frontend) now admit this machine." -ForegroundColor Gray
            Write-Host "     Recreate the affected services for it to take effect:" -ForegroundColor Gray
            Write-Host "       docker compose -f compose.prod.yaml up -d --force-recreate --no-deps deer-flow deer-flow-frontend" -ForegroundColor Gray
        }
        elseif ($onlyLocal) {
            # Loud, specific, actionable: this exact value produces the 403 that
            # looks like a broken auth service. Deliberately NOT auto-fixed when
            # the list is otherwise complete - an operator who SET a restricted
            # value may be doing so on purpose.
            Write-Host "[WARN] GATEWAY_CORS_ORIGINS is localhost-only ($gwCors)." -ForegroundColor Yellow
            Write-Host "       Users browsing http://<machine-host>:8089 will get 403 on sign-in" -ForegroundColor Yellow
            Write-Host "       and registration ('Cross-site auth request denied.')." -ForegroundColor Yellow
            Write-Host "       Fix: add this machine's browser origin to .env, e.g." -ForegroundColor Yellow
            $fixHost = try { [System.Net.Dns]::GetHostName().ToLower() } catch { '<machine-host>' }
            Write-Host "         GATEWAY_CORS_ORIGINS=http://${fixHost}:8089,http://${fixHost}:8090,$gwCors" -ForegroundColor Gray
            Write-Host "       then re-run this script." -ForegroundColor Yellow
        }
        else {
            Write-Host "[OK] GATEWAY_CORS_ORIGINS set: $gwCors" -ForegroundColor Green
        }
    }
}

# 5. Model preflight already completed before profile persistence in step 4b-0.
# Keeping one reconciliation authority prevents a failed Aipc32 pull from
# activating .env and OpenViking state and only failing several stages later.
# 6. Pull Docker images
Write-Host "`nPulling Docker images..." -ForegroundColor Cyan

# `laya` lives behind the opt-in `laya` profile, and a plain `compose pull`
# SKIPS profiled services. That is why a machine which had started laya once
# kept running an old laya-serve image through every later release (observed at
# laya-serve:0.2.20 while the rest of the stack was on 0.2.22 on 2026-11-04):
# the update path never pulled it and never recreated it.
#
# The profile is passed when laya is ALREADY present, or when -WithLaya asks for
# it. A machine that never opted in must not start pulling a 1.2 GB checkpoint
# it does not run, and `up -d` without the flag still leaves that service
# stopped - which is the documented supported state.
$layaPresent = (Invoke-WithNativeStderr { (docker compose -f compose.prod.yaml ps -a --format '{{.Service}}' 2>$null | Out-String) }) -split "`n" |
    Where-Object { $_.Trim() -eq 'laya' }
$composeProfileArgs = if ($layaPresent -or $WithLaya) {
    if ($WithLaya -and -not $layaPresent) {
        Write-Host "  -WithLaya: installing the optional decision engine (laya)." -ForegroundColor Gray
    } else {
        Write-Host "  laya profile detected - including it in pull/recreate so it does not stay stale." -ForegroundColor Gray
    }
    @('--profile', 'laya')
} else {
    @()
}

docker compose -f compose.prod.yaml @composeProfileArgs pull
# Capture WHY, not just the fact. `compose pull` writes progress to stderr, so it
# must stay unredirected here (under Windows PowerShell 5.1 any 2>&1 / 2>$null
# makes a native command's stderr TERMINATING). But leaving the exit code
# unexamined meant a pull that failed halfway still printed "[OK] Images pulled",
# and the machine then reported success while running the previous artifact -
# observed on this dev box 2026-10-13, where every image logged "Pulled" and the
# tag still pointed at the old build. A pull result the operator cannot trust is
# the same as no check at all.
$pullExit = $LASTEXITCODE
if ($pullExit -ne 0) {
    Write-Host "[WARN] 'compose pull' exited $pullExit - some images may not be current." -ForegroundColor Yellow
    Write-Host "       The install continues, but the stack may come up on an older artifact." -ForegroundColor Yellow
    Write-Host "       Check with:  docker compose -f compose.prod.yaml pull" -ForegroundColor Gray
} else {
    Write-Host "[OK] Images pulled" -ForegroundColor Green
}

# 6a. Verify the pull ACTUALLY refreshed the tags, and repair it if it did not.
#
# `compose pull` reports "Pulled" for an image even when the local tag does not
# advance. Observed on this dev box 2026-10-13: every image logged "Pulled", the
# command exited 0, and the machine went on running the PREVIOUS build of the same
# version (revision 50252862c826 where 0.1.28 had been re-published as b5ef2b12b8de).
# Nothing reported it, because "did the pull do anything" was never asked.
#
# The digest is the content, so it is the only honest answer. The registry digest
# comes from `buildx imagetools` (which resolves anonymously for these public
# images) and the local one from RepoDigests; when they agree the tag is current.
#
# Degrades quietly: no network, no buildx, or an unreadable digest means "cannot
# assert", which is reported as nothing rather than as a failure. An installer
# that blocks on an unreachable registry is worse than one that cannot check.
if (Test-Path compose.prod.yaml) {
    $firstParty = @([regex]::Matches((Get-Content compose.prod.yaml -Raw -Encoding UTF8),
        '(?m)^\s*image:\s*(?<ref>ghcr\.io/[a-z0-9\-]+/[a-z0-9\-]+:\d+\.\d+\.\d+)\s*$') |
        ForEach-Object { $_.Groups['ref'].Value } | Select-Object -Unique)

    function Get-RegistryImageDigest([string]$Ref) {
        try {
            $d = Invoke-WithNativeStderr { (docker buildx imagetools inspect --format '{{.Manifest.Digest}}' $Ref 2>$null | Out-String).Trim() }
            if ($d -match '^sha256:[0-9a-f]{64}$') { return $d }
        }
        catch { }
        return $null
    }
    function Get-LocalImageDigest([string]$Ref) {
        try {
            $d = Invoke-WithNativeStderr { (docker inspect --format '{{index .RepoDigests 0}}' $Ref 2>$null | Out-String).Trim() }
            if ($d -match '@(?<d>sha256:[0-9a-f]{64})$') { return $Matches['d'] }
        }
        catch { }
        return $null
    }

    $staleRefs = @()
    $checked = 0
    foreach ($ref in $firstParty) {
        $reg = Get-RegistryImageDigest $ref
        if (-not $reg) { continue }         # offline or no buildx: cannot assert
        $checked++
        if ((Get-LocalImageDigest $ref) -ne $reg) { $staleRefs += $ref }
    }

    if ($checked -gt 0 -and $staleRefs.Count -gt 0) {
        Write-Host "[WARN] $($staleRefs.Count) image tag(s) did not refresh during 'compose pull':" -ForegroundColor Yellow
        foreach ($r in $staleRefs) { Write-Host "       $r" -ForegroundColor Gray }
        Write-Host "       Retrying with an explicit pull..." -ForegroundColor Yellow
        foreach ($r in $staleRefs) { docker pull $r }
        $stillStale = @($staleRefs | Where-Object { (Get-LocalImageDigest $_) -ne (Get-RegistryImageDigest $_) })
        if ($stillStale.Count -eq 0) {
            Write-Host "[OK] all $checked image tag(s) now match the registry" -ForegroundColor Green
        }
        else {
            Write-Host "[WARN] still not current after an explicit pull: $($stillStale -join ', ')" -ForegroundColor Yellow
            Write-Host "       The stack may come up on an older build of the same version." -ForegroundColor Yellow
        }
    }
    elseif ($checked -gt 0) {
        Write-Host "[OK] all $checked image tag(s) match the registry" -ForegroundColor Green
    }
}

# 6b. Provision the matter that deer-flow's memory adapter is scoped to.
#
# WHY THIS EXISTS, and why it runs BEFORE the stack starts.
#
# deer-flow selects its memory storage by class path and wraps the instantiation
# in a bare `except Exception` that substitutes its own FileMemoryStorage. The
# trip-wire is a missing PACGATE_MATTER_ID: the adapter raises on it, and that
# exact raise is what the fallback catches. FileMemoryStorage never calls
# pacgate-api, so it bypasses all three matter-memory guards (the 422 scope rule,
# the 64 KiB cap, and the If-Match revision guard) - each enforced server-side.
#
# So a blank matter id does NOT mean "no memory". It means UNSANITIZED memory,
# written to disk, with nothing reporting it as wrong. That happened here on
# 2026-09-19/20 and was only found by reading the files.
#
# Ordering matters as much as the value. Running this before `up -d` means
# deer-flow never starts without a real matter, so the fallback window is zero
# rather than "briefly, on first boot".
function Invoke-MatterProvision {
    param([string]$BaseUrl)

    # Read from $envVars, NOT $env:.
    #
    # install.ps1 parses .env into a local $envVars HASHTABLE (step 4b) and never
    # populates the process environment. The first version of this function read
    # $env:PACGATE_API_EMAIL, which is therefore ALWAYS empty inside the
    # installer - so the credential guard below was false, login was never even
    # attempted, and it reported "Could not authenticate" while the credentials
    # were sitting in .env and worked perfectly by hand. The failure looked like
    # a server fault; it was a wrong variable scope.
    $apiEmail    = if ($envVars.ContainsKey('PACGATE_API_EMAIL'))    { $envVars['PACGATE_API_EMAIL'] }    else { '' }
    $apiPassword = if ($envVars.ContainsKey('PACGATE_API_PASSWORD')) { $envVars['PACGATE_API_PASSWORD'] } else { '' }
    $existing    = if ($envVars.ContainsKey('PACGATE_MATTER_ID'))    { $envVars['PACGATE_MATTER_ID'] }    else { '' }

    # PACGATE_MATTER_ID may already name a real matter (a re-run, or an operator
    # who set it deliberately). Verify before creating a duplicate.
    $H = $null
    if ($apiEmail -and $apiPassword) {
        # RETRY, because /version answering is not the same as being ready to
        # authenticate. The first version polled /version for readiness and then
        # tried login exactly ONCE, which failed on the first real E2E run: the
        # container had just been recreated, nginx answered, and the API was
        # still applying migrations (they are applied at startup and logged
        # AFTER the listener binds). A single attempt turned a transient race
        # into a permanent "could not authenticate", and provisioning was
        # skipped - leaving the placeholder in place, which is the exact state
        # this whole step exists to prevent.
        #
        # 30 attempts x 4s = 120s, comfortably past the observed startup, and it
        # exits the moment one succeeds rather than always sleeping.
        $attempts = 30
        for ($i = 1; $i -le $attempts; $i++) {
            foreach ($p in @("$BaseUrl/api/auth/login", "$BaseUrl/auth/login")) {
                try {
                    $body = @{ email = $apiEmail; password = $apiPassword } | ConvertTo-Json -Compress
                    $login = Invoke-RestMethod -Uri $p -Method Post -Body $body -ContentType 'application/json' -TimeoutSec 20
                    if ($login.token) { $H = @{ Authorization = "Bearer $($login.token)" }; break }
                } catch { }
            }
            if ($H) { break }
            if ($i -lt $attempts) { Start-Sleep -Seconds 4 }
        }
    }

    if (-not $H) {
        # Do not silently continue: an unauthenticated run cannot provision, and
        # continuing would leave the blank value in place - the exact state this
        # step exists to prevent.
        Write-Host "  [WARN] Could not authenticate to the API, so no matter could be provisioned." -ForegroundColor Yellow
        Write-Host "         deer-flow will refuse to start its memory adapter and fall back to" -ForegroundColor Yellow
        Write-Host "         writing UNSANITIZED memory to disk. Set PACGATE_MATTER_ID in .env to" -ForegroundColor Yellow
        Write-Host "         a real matter id, or fix the API credentials, then re-run." -ForegroundColor Yellow
        return $false
    }

    if ($existing -and $existing.Trim().Length -gt 0) {
        try {
            $null = Invoke-RestMethod -Uri "$BaseUrl/api/matters/$existing" -Headers $H -TimeoutSec 20
            Write-Host "  [OK] PACGATE_MATTER_ID already names a real matter ($existing)" -ForegroundColor Green
            return $true
        } catch {
            Write-Host "  [WARN] PACGATE_MATTER_ID=$existing does not resolve to a matter the API knows." -ForegroundColor Yellow
            Write-Host "         Provisioning a real one instead." -ForegroundColor Yellow
        }
    }

    try {
        $matter = Invoke-RestMethod -Uri "$BaseUrl/api/matters" -Method Post -Headers $H -TimeoutSec 20 `
            -ContentType 'application/json' `
            -Body (@{ name = 'default'; description = 'Default matter for this deployment (created by install.ps1)' } | ConvertTo-Json -Compress)
    } catch {
        Write-Host "  [WARN] matter create failed: $($_.Exception.Message)" -ForegroundColor Yellow
        return $false
    }
    if (-not $matter.id) {
        Write-Host "  [WARN] matter create returned no id" -ForegroundColor Yellow
        return $false
    }

    # Write it into .env so every subsequent compose run resolves the real id.
    # Rewrite in place: preserve every other line, including comments and secrets.
    $envPath = Join-Path (Get-Location) '.env'
    $lines = Get-Content $envPath
    $found = $false
    $out = foreach ($line in $lines) {
        if ($line -match '^\s*PACGATE_MATTER_ID\s*=') {
            $found = $true
            "PACGATE_MATTER_ID=$($matter.id)"
        } else { $line }
    }
    if (-not $found) { $out += "PACGATE_MATTER_ID=$($matter.id)" }
    # No BOM: docker compose chokes on a BOM in .env, and Set-Content adds one by
    # default on Windows PowerShell.
    [System.IO.File]::WriteAllLines($envPath, $out, [System.Text.UTF8Encoding]::new($false))

    # Update BOTH the local map and the process env. The map is what the rest of
    # this script reads from (step 4b parses .env once); the process env is what
    # docker compose inherits for its `${PACGATE_MATTER_ID}` substitution in this
    # same run, so the deer-flow container starts with the value rather than
    # needing a recreate afterwards.
    $envVars['PACGATE_MATTER_ID'] = $matter.id
    $env:PACGATE_MATTER_ID = $matter.id
    Write-Host "  [OK] Provisioned matter $($matter.id) and wrote it to .env" -ForegroundColor Green

    # Prove it. A write that is merely attempted is not a write that works, and
    # this whole file exists because "looks configured" hid a broken lane.
    try {
        $probe = Invoke-RestMethod -Uri "$BaseUrl/api/matters/$($matter.id)/memory" -Headers $H -TimeoutSec 20
        Write-Host "  [OK] memory endpoint reachable (revision $($probe.revision))" -ForegroundColor Green
    } catch {
        Write-Host "  [WARN] the matter exists but its memory endpoint did not answer: $($_.Exception.Message)" -ForegroundColor Yellow
    }
    return $true
}

# 6a. Bootstrap the default tenant and the admin user.
#
# WHY THIS IS HERE, and why it runs BEFORE provisioning.
#
# Nothing used to do this. A fresh install finished with ZERO users, so:
#   * login returned 401
#   * matter provisioning could not authenticate and was skipped
#   * deer-flow then started with a BLANK PACGATE_MATTER_ID, its adapter raised,
#     and get_memory_storage() silently substituted FileMemoryStorage
#   * ...which writes UNSANITIZED matter prose to disk, outside all three
#     matter-memory guards
#
# So "no admin" was not a cosmetic gap - it was the first link in the chain that
# ends with unredacted client text on disk. Found by the clean-clone proof,
# because the dev box already had an admin and could never show it.
#
# Two details are load-bearing and both were wrong in the handbook:
#
#  1. The tenant slug MUST equal PACGATE_DEFAULT_TENANT (default "default-firm").
#     The handbook inserts slug='pacgate-law', which does not match the lookup in
#     auth.rs (`get_by_slug(&state.config.default_tenant)`), so registration fails
#     with "default tenant not found: matter not found: row not found" - an error
#     that reads like a database fault and is really a naming mismatch.
#
#  2. Registration is a POST to /api/auth/register and returns 200 on success.
#     It is idempotent-safe to attempt: an existing user yields a non-2xx error
#     which this step treats as "already bootstrapped", not as a failure.
function Invoke-Bootstrap {
    param([string]$BaseUrl)

    $tenantSlug = if ($envVars.ContainsKey('PACGATE_TENANT_ID') -and $envVars['PACGATE_TENANT_ID']) {
        $envVars['PACGATE_TENANT_ID']
    } else { 'default-firm' }
    $tenantName = if ($envVars.ContainsKey('PACGATE_TENANT_NAME') -and $envVars['PACGATE_TENANT_NAME']) {
        $envVars['PACGATE_TENANT_NAME']
    } else { 'Default Firm' }
    $apiEmail    = if ($envVars.ContainsKey('PACGATE_API_EMAIL'))    { $envVars['PACGATE_API_EMAIL'] }    else { '' }
    $apiPassword = if ($envVars.ContainsKey('PACGATE_API_PASSWORD')) { $envVars['PACGATE_API_PASSWORD'] } else { '' }

    if (-not $apiEmail -or -not $apiPassword) {
        Write-Host "  [WARN] PACGATE_API_EMAIL / PACGATE_API_PASSWORD are not set in .env." -ForegroundColor Yellow
        Write-Host "         Cannot bootstrap the admin user. Set both and re-run." -ForegroundColor Yellow
        return $false
    }

    # (0) The OpenViking ACCOUNT-STORE schema, before OpenViking first starts.
    #
    # The shipped ov.conf now selects `account_store.provider: postgres`, and that
    # store "never creates or migrates tables" (its own init.sql header): startup
    # FAILS - crash-loop, not a fallback - when the tables are absent. Provisioning
    # is therefore a hard precondition of the compose file, not an optional step.
    #
    # The account-store provisioning assets live next to install.ps1 in the
    # client bundle (bundle sets them at <bundle>\openviking-postgres) and one
    # level up in a repo clone (deploy\client-bundle\install.ps1 ->
    # deploy\openviking-postgres). Resolve whichever exists.
    $ovpgDir = $null
    foreach ($candidate in @((Join-Path $PSScriptRoot 'openviking-postgres'), (Join-Path $PSScriptRoot '..\openviking-postgres'))) {
        if (Test-Path (Join-Path $candidate 'init.sql')) { $ovpgDir = $candidate; break }
    }

    # Idempotent by the to_regclass check: a re-run on a provisioned box does
    # nothing, and init.sql itself is a single transaction that must not be applied
    # twice.
    $ovSchema = (Invoke-WithNativeStderr { (docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c "select to_regclass('public.ov_accounts') is not null;" 2>$null | Out-String).Trim() })
    if ($ovSchema -eq 't') {
        Write-Host "  [OK] OpenViking account-store schema present" -ForegroundColor Green
    }
    else {
        $initSql = if ($ovpgDir) { Join-Path $ovpgDir 'init.sql' } else { $null }
        if ($initSql) {
            # Pipe the DDL in rather than redirecting the file: `<` is reserved in
            # PowerShell and fails at PARSE time, which would break the whole
            # installer before any step ran.
            Invoke-WithNativeStderr { Get-Content $initSql -Raw | docker exec -i pacgate-db psql -U pacgate -d pacgate -v ON_ERROR_STOP=1 | Out-Null } | Out-Null
            $after = (Invoke-WithNativeStderr { (docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c "select to_regclass('public.ov_accounts') is not null;" 2>$null | Out-String).Trim() })
            if ($after -eq 't') {
                Write-Host "  [OK] OpenViking account-store schema applied" -ForegroundColor Green
            }
            else {
                Write-Host "  [WARN] OpenViking account-store schema could not be applied." -ForegroundColor Yellow
                Write-Host "         The openviking container will crash-loop until it is: run scripts/provision-openviking-store.ps1 on the client." -ForegroundColor Yellow
            }
        }
        else {
            Write-Host "  [WARN] openviking-postgres\init.sql is not staged, so the account-store schema cannot be applied." -ForegroundColor Yellow
            Write-Host "         The openviking container will crash-loop until it is provisioned." -ForegroundColor Yellow
        }
    }

    # Forward-only, idempotent account-store migrations (e.g. 0.5.7's
    # 0002_account_frozen_files.sql). Every file uses IF [NOT] EXISTS so this is
    # safe to run on every install, including machines provisioned before the
    # migration existed. The upstream 0.5.7 runtime maps ov_accounts.frozen_files
    # unconditionally, so without this the service crash-loops on a fresh install.
    $migDir = if ($ovpgDir) { Join-Path $ovpgDir 'migrations' } else { Join-Path $PSScriptRoot '..\openviking-postgres\migrations' }
    if (Test-Path $migDir) {
        $migFiles = @(Get-ChildItem -Path $migDir -Filter '*.sql' -File | Sort-Object Name)
        foreach ($mig in $migFiles) {
            # Same pipe-into-psql pattern as init.sql above: avoids PowerShell's
            # reserved '<' redirection at parse time.
            Invoke-WithNativeStderr { Get-Content $mig.FullName -Raw | docker exec -i pacgate-db psql -U pacgate -d pacgate -v ON_ERROR_STOP=1 | Out-Null } | Out-Null
            if ($LASTEXITCODE -eq 0) {
                Write-Host "  [OK] OpenViking account-store migration applied: $($mig.Name)" -ForegroundColor Green
            }
            else {
                Write-Host "  [WARN] OpenViking account-store migration $($mig.Name) failed - the 0.5.x account store may not start." -ForegroundColor Yellow
                Write-Host "         Apply it manually: docker exec -i pacgate-db psql -U pacgate -d pacgate -v ON_ERROR_STOP=1 < deploy/openviking-postgres/migrations/$($mig.Name)" -ForegroundColor Yellow
            }
        }
    }
    else {
        Write-Host "  [WARN] openviking-postgres\migrations is not staged; OpenViking 0.5.x account store may not start." -ForegroundColor Yellow
    }

    # (1) The tenant. Created via the API when possible so the row matches what
    # the API expects; falls back to the documented psql path because the tenant
    # lookup is what registration needs, and a first-run API may not expose a
    # tenant-create route at all.
    #
    # Match on SLUG, and use the same slug the lookup will use.
    $sql = "INSERT INTO tenants (name, slug) SELECT '$($tenantName -replace "'","''")', '$($tenantSlug -replace "'","''")' WHERE NOT EXISTS (SELECT 1 FROM tenants WHERE slug = '$($tenantSlug -replace "'","''")');"
    $seedOut = Invoke-WithNativeStderr { docker exec pacgate-db psql -U pacgate -d pacgate -t -c $sql 2>$null }
    if ($LASTEXITCODE -eq 0) {
        Write-Host "  [OK] tenant '$tenantSlug' present (created if absent)" -ForegroundColor Green
    }
    else {
        Write-Host "  [WARN] could not ensure the tenant: $($seedOut -join ' ')" -ForegroundColor Yellow
        return $false
    }

    # (2) The admin. Retry, because the API may still be applying migrations.
    #
    # Uses Invoke-ApiRequest: -SkipHttpErrorCheck is PowerShell 7-only and threw
    # ParameterBindingException on PS 5.1, where the swallow-all catch below hid
    # it. A 403 here is the normal "the first account already exists" answer from
    # this route (it is first-user-only), not a failure - see the message check.
    $registered = $false
    $alreadyThere = $false
    $lastErr = $null
    for ($i = 1; $i -le 15; $i++) {
        $resp = Invoke-ApiRequest -Uri "$BaseUrl/api/auth/register" -Method Post `
            -Body (@{ email = $apiEmail; password = $apiPassword } | ConvertTo-Json -Compress) `
            -TimeoutSec 20
        if ($resp.Error) { $lastErr = $resp.Error }
        if ($null -ne $resp.Status) {
            if ($resp.Status -ge 200 -and $resp.Status -lt 300) { $registered = $true; break }
            # A duplicate is success for our purpose: the admin exists.
            if ($resp.Status -eq 409 -or $resp.Body -match 'already|exists|duplicate') {
                $alreadyThere = $true; break
            }
            $lastErr = "HTTP $($resp.Status): $($resp.Body)"
        }
        if ($i -lt 15) { Start-Sleep -Seconds 4 }
    }

    if ($registered) {
        Write-Host "  [OK] admin '$apiEmail' registered" -ForegroundColor Green
    }
    elseif ($alreadyThere) {
        Write-Host "  [OK] admin '$apiEmail' already exists" -ForegroundColor Green
    }
    else {
        Write-Host "  [WARN] could not register the admin '$apiEmail'." -ForegroundColor Yellow
        if ($lastErr) { Write-Host "         Last error: $lastErr" -ForegroundColor DarkYellow }
        Write-Host "         Matter provisioning will fail without a login. Check the API logs." -ForegroundColor Yellow
        return $false
    }

    # (3) ENSURE THE ADMIN CAN ACTUALLY ADMINISTER.
    #
    # Existing a login is not the same as holding the admin role, and until
    # 2026-10-03 this step only checked existence. The register route then
    # hardcoded role='attorney' and never set system_role at all, so the column
    # default 'user' applied and EVERY account it created was a non-admin - while
    # this function logged "[OK] admin '<email>' registered". Verified on the dev
    # box: all four accounts there read system_role='user'.
    #
    # Fixing that in the API only helps a FRESH first user; an account created by
    # an earlier release keeps system_role='user' forever, and with it can never
    # use POST /api/auth/users. So the upgrade path has to exist here.
    #
    # Why direct SQL rather than an API call: promoting an account requires an
    # admin, and on an upgrade there is no admin yet - that is the whole problem.
    # The installer is the trusted actor that breaks the cycle, exactly as it
    # already does for the tenant row above.
    #
    # Guarded to the configured service account only. It never touches another
    # user, and it reports what it changed.
    $emailLiteral = $apiEmail -replace "'", "''"
    $roleBefore = Invoke-WithNativeStderr { (docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c `
        "SELECT system_role FROM users WHERE email = '$emailLiteral';" 2>$null | Out-String).Trim() }

    if ($roleBefore -eq 'admin') {
        Write-Host "  [OK] '$apiEmail' holds the platform admin role" -ForegroundColor Green
    }
    elseif ($roleBefore -eq 'user') {
        Write-Host "  [INFO] '$apiEmail' exists but is NOT a platform admin (system_role='user')." -ForegroundColor Yellow
        Write-Host "         Promoting it: without this the provisioning route is unreachable," -ForegroundColor Yellow
        Write-Host "         because no principal on this machine would hold the admin role." -ForegroundColor Yellow
        $upd = Invoke-WithNativeStderr { docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c `
            "UPDATE users SET system_role = 'admin' WHERE email = '$emailLiteral' RETURNING email;" 2>$null | Out-String }
        if ($upd -match [regex]::Escape($apiEmail)) {
            Write-Host "  [OK] '$apiEmail' promoted to platform admin" -ForegroundColor Green
        }
        else {
            Write-Host "  [WARN] could not promote '$apiEmail': $($upd.Trim())" -ForegroundColor Yellow
            Write-Host "         Run by hand: UPDATE users SET system_role='admin' WHERE email='$apiEmail';" -ForegroundColor Yellow
        }
    }
    else {
        # Empty (the account vanished between the two queries) or an unexpected
        # value. Do not guess; say what was found.
        Write-Host "  [WARN] could not read '$apiEmail's platform role (got '$roleBefore')." -ForegroundColor Yellow
        Write-Host "         Verify manually: SELECT email, role, system_role FROM users;" -ForegroundColor Yellow
    }

    return $true
}

Write-Host "`nBootstrapping the default tenant and admin user..." -ForegroundColor Cyan
# Same nginx-fronted path as provisioning: the API publishes no host port.
$bootstrapped = $false
Invoke-WithNativeStderr {
    docker compose -f compose.prod.yaml up -d pacgate-api pacgate-db nginx | ForEach-Object {
        Write-Host "    $_" -ForegroundColor DarkGray
    }
}
$apiUp = $false
foreach ($attempt in 1..30) {
    try {
        $null = Invoke-RestMethod -Uri "http://localhost:8089/version" -TimeoutSec 5
        $apiUp = $true; break
    } catch { Start-Sleep -Seconds 2 }
}
if ($apiUp) {
    $bootstrapped = Invoke-Bootstrap -BaseUrl 'http://localhost:8089/pacgate'
}
else {
    Write-Host "  [WARN] the API did not become reachable in 60s; skipping bootstrap." -ForegroundColor Yellow
}

# 6b. Provision the matter deer-flow's memory adapter is scoped to.
#
# Runs AFTER 6a by necessity: provisioning authenticates, and before the bootstrap
# there is no admin to authenticate as. The ordering is the point - see the note
# at the top of 6a for the chain that a missing admin sets off.
Write-Host "`nProvisioning the matter for deer-flow memory..." -ForegroundColor Cyan
$provisioned = $false
if ($apiUp) {
    $provisioned = Invoke-MatterProvision -BaseUrl 'http://localhost:8089/pacgate'
}
else {
    Write-Host "  [WARN] the API is not reachable, so no matter could be provisioned." -ForegroundColor Yellow
    Write-Host "         Re-run .\install.ps1 -Update once the stack is healthy." -ForegroundColor Yellow
}

# 7. Start stack
Write-Host "`nStarting Pacgate-ai..." -ForegroundColor Cyan
# Same profile decision as the pull in step 6: only recreate laya on a machine
# that already runs it. Without the flag a stale laya container is left running
# the old image while the rest of the stack moves on - the exact drift observed
# on 2026-11-04, where laya sat at 0.2.20 and everything else at 0.2.22.
docker compose -f compose.prod.yaml @composeProfileArgs up -d
Write-Host "[OK] Stack running" -ForegroundColor Green

# 7a-0. Plan 043: keep old same-name custom skill copies from shadowing the
# bundled default legal skills (baichen-legal-docx, pacgate-legal-quotation,
# ima-skill). DeerFlow lets a CUSTOM skill overwrite a same-name PUBLIC seed in
# load_skills(); a broken partial copy left on a client box would otherwise
# mask the new read-only seeds forever after an update. MOVES (never deletes)
# each shadow copy into data/deer-flow/_quarantine_skills_<stamp>/.
$Quarantine = if (Test-Path '.\scripts\quarantine-shadowed-skills.ps1') { '.\scripts\quarantine-shadowed-skills.ps1' }
              else {
                  $qRepo = Get-ClientBundleRepoRoot -BundleRoot $PSScriptRoot
                  if ($qRepo) { Join-Path $qRepo 'scripts\quarantine-shadowed-skills.ps1' } else { $null }
              }
if (Test-Path -LiteralPath $Quarantine) {
    try {
        & $Quarantine -DataDir (Join-Path (Get-Location) 'data\deer-flow') | Out-Host
        if ($LASTEXITCODE -ne 0) { Write-Host '[WARN] skill quarantine reported a failure - see output above.' -ForegroundColor Yellow }
    } catch { Write-Host "[WARN] skill quarantine could not run: $($_.Exception.Message)" -ForegroundColor Yellow }
} else {
    Write-Host '[WARN] quarantine-shadowed-skills.ps1 not found - skipping skill shadow check.' -ForegroundColor Yellow
}

# 7a-1. Plan 043: seed the bundled default legal skills into OpenViking so the
# ov-search lane (qm + deer-flow memory) can recall them. Best-effort: a
# down OpenViking must not fail an otherwise healthy install.
$OvSeed = '.\scripts\seed-openviking-skills.ps1'
if (-not (Test-Path -LiteralPath $OvSeed)) {
    $ovRepo = Get-ClientBundleRepoRoot -BundleRoot $PSScriptRoot
    $OvSeed = if ($ovRepo) { Join-Path $ovRepo 'scripts\seed-openviking-skills.ps1' } else { $null }
}
if (Test-Path -LiteralPath $OvSeed) {
    try {
        & $OvSeed -EnvFile (Join-Path (Get-Location) '.env') -SkillsDir (Join-Path (Get-Location) 'deer-flow-skills') | Out-Host
        if ($LASTEXITCODE -eq 2) { Write-Host '[ .. ] OpenViking not ready - bundled skills will be seeded on the next install.' -ForegroundColor DarkGray }
        elseif ($LASTEXITCODE -ne 0) { Write-Host '[WARN] OpenViking skill seeding reported a failure - see output above.' -ForegroundColor Yellow }
    } catch { Write-Host "[WARN] OpenViking skill seeding could not run: $($_.Exception.Message)" -ForegroundColor Yellow }
} else {
    Write-Host '[ .. ] seed-openviking-skills.ps1 not found - skipping OpenViking skill seeding.' -ForegroundColor DarkGray
}

# 7a. Prove deer-flow is on the SANITIZED lane, not the fallback. This is the
# only check that observes the running container rather than the configuration.
if ($provisioned) {
    $lane = Invoke-WithNativeStderr { docker exec deer-flow sh -c 'echo $PACGATE_MATTER_ID' 2>$null }
    if ($lane -and $lane.Trim().Length -gt 0) {
        Write-Host "[OK] deer-flow has PACGATE_MATTER_ID=$($lane.Trim())" -ForegroundColor Green
    }
    else {
        Write-Host "[WARN] deer-flow is running with a BLANK PACGATE_MATTER_ID." -ForegroundColor Yellow
        Write-Host "       Its adapter raises on that, and deer-flow silently falls back to" -ForegroundColor Yellow
        Write-Host "       FileMemoryStorage - UNSANITIZED memory on disk. Check that .env" -ForegroundColor Yellow
        Write-Host "       has the value and that the container was recreated, not just restarted." -ForegroundColor Yellow
    }
}

# 7b. Reload nginx config if it changed. The nginx service uses the stock
# nginx:1.27-alpine image with a BIND-MOUNTED ./nginx/default.conf, so `git
# pull` brings in a new config but `up -d` does NOT recreate the container or
# reload the file. Reloading makes AIPC2 pick up ingress/proxy changes (e.g.
# the resolver + variable proxy_pass fix) without a full recreate.
Write-Host "`nReloading nginx config..." -ForegroundColor Cyan
Invoke-WithNativeStderr { docker exec pacgate-nginx nginx -t *>$null }
if ($LASTEXITCODE -eq 0) {
    docker exec pacgate-nginx nginx -s reload
    Write-Host "[OK] nginx config reloaded" -ForegroundColor Green
} else {
    Write-Host "[WARN] nginx config test failed; leaving running config unchanged" -ForegroundColor Yellow
}

# 7c. Restart services whose CODE is bind-mounted.
#
# A changed bind-mounted FILE does not alter compose config, so `up -d` does NOT
# recreate the container - and Python imports its modules at process start with
# no hot reload. Without this restart, patched code (patches/*.py) and
# deer-flow-config.yaml sit on disk doing nothing. See
# deploy/AIPC-UPDATE-GAP-ANALYSIS.md defect 3b.
#
# deer-flow-frontend is restarted for the SAME reason since 2026-10-13: it now
# bind-mounts deploy/frontend-patches/files/next.config.js, and `next start`
# reads that file only at process boot. Its config carries
# experimental.proxyTimeout, without which Next.js tears down every proxied
# gateway call longer than its 30s default - the caller sees the failure while
# the run keeps executing (deploy/defects/DEFECT-frontend-proxy-timeout.md). A repo
# update that changes that file is inert until the process restarts, so omitting
# this restart would leave an updated machine still broken.
#
# Only needed on -Update: a first install mounts the files before the container
# starts, so they are already in effect.
if ($Update) {
    Write-Host "`nRestarting services with bind-mounted code..." -ForegroundColor Cyan
    # Deer-flow: patches/*.py and deer-flow-config.yaml are bind-mounted and read
    # at process start only. The literal `restart deer-flow` below is also the
    # marker scripts/audit-aipc-update-coverage.ps1 matches on for BOTH the
    # personas/patches and deer-flow-config.yaml rows, so keep it explicit.
    $dfRunning = docker compose -f compose.prod.yaml ps -q deer-flow
    if ($dfRunning) {
        docker compose -f compose.prod.yaml restart deer-flow
        Write-Host "[OK] deer-flow restarted (patches/*.py and config.yaml now in effect)" -ForegroundColor Green
    } else {
        Write-Host "[WARN] deer-flow is not running; skipped restart" -ForegroundColor Yellow
    }
    # Frontend: next.config.js is bind-mounted (deploy/frontend-patches/files/) and
    # `next start` reads it only at boot. Its experimental.proxyTimeout is what
    # stops Next.js tearing down proxied gateway calls longer than its 30s default
    # (deploy/defects/DEFECT-frontend-proxy-timeout.md). Without this restart a repo update
    # leaves the OLD config in force and an updated machine stays broken - the fix
    # would look shipped and be inert.
    $feRunning = docker compose -f compose.prod.yaml ps -q deer-flow-frontend
    if ($feRunning) {
        docker compose -f compose.prod.yaml restart deer-flow-frontend
        Write-Host "[OK] deer-flow-frontend restarted (next.config.js proxyTimeout now in effect)" -ForegroundColor Green
    } else {
        Write-Host "[WARN] deer-flow-frontend is not running; skipped restart" -ForegroundColor Yellow
    }
    # pacgate-mcp: deploy/pacgate-mcp/server.py is bind-mounted over the image's
    # copy (compose.prod.yaml, the SANITIZE_TIMEOUT_S override). Python imports
    # its modules at process start with no hot reload, so a repo update that
    # changes server.py leaves the OLD module running. This is the same failure
    # class as the two restarts above, and it was missing: the MCP memory-write
    # fix (PacgateApi.post() had no `headers` kwarg, so every
    # pacgate_write_memory raised TypeError) would have looked shipped on every
    # updated machine while the running process still had the broken signature.
    $mcpRunning = docker compose -f compose.prod.yaml ps -q pacgate-mcp
    if ($mcpRunning) {
        docker compose -f compose.prod.yaml restart pacgate-mcp
        Write-Host "[OK] pacgate-mcp restarted (bind-mounted server.py now in effect)" -ForegroundColor Green
    } else {
        Write-Host "[WARN] pacgate-mcp is not running; skipped restart" -ForegroundColor Yellow
    }

    # openviking: ov.conf is bind-mounted (./openviking) and read ONLY at process
    # start. Section 4b-i-2 swaps the VLM model tag in place when it drifts from the
    # template; without this restart the running VLM stays on the old tag and 404s
    # once that tag is removed from Ollama (PaddleOCR still works, so it is silent).
    # Guarded by the change flag so an unrelated -Update does not bounce the RAG
    # engine - a restart drops in-flight OpenViking work.
    if ($script:ovConfChanged) {
        $ovRunning = docker compose -f compose.prod.yaml ps -q openviking
        if ($ovRunning) {
            docker compose -f compose.prod.yaml restart openviking
            Write-Host "[OK] openviking restarted (ov.conf changes now in effect)" -ForegroundColor Green
        } else {
            Write-Host "[WARN] openviking is not running; skipped restart" -ForegroundColor Yellow
        }
    }

    # 7b-vi. OpenViking 0.5.x SERVICE key, on a FRESH install.
    #
    # Step 4b can only issue the account-scoped key through the RUNNING openviking
    # container, and on a fresh install openviking is not up yet at 4b. There the
    # installer used to render the deer-flow OpenViking connector with the ROOT key
    # and leave it that way: /mcp refuses root keys with -32001, so memory recall
    # stayed silently disabled until someone ran scripts/ov-issue-service-key.ps1.
    # The skill seeder (7a-1) minted the key for ITS OWN call, but nothing
    # re-rendered the connector after that.
    #
    # Now that the stack is up and openviking is running, mint the key (idempotent;
    # reuses one that still authenticates) and patch ONLY the X-API-Key the deer-flow
    # connector carries. The rest of the rendered file - including any operator-added
    # connector - is left byte-for-byte alone. Best-effort: an install that cannot
    # reach openviking yet keeps what it had, exactly as before.
    $ovSvcRepo = Get-ClientBundleRepoRoot -BundleRoot $PSScriptRoot
    $ovSvcScript = if ($ovSvcRepo) { Join-Path $ovSvcRepo 'scripts\ov-issue-service-key.ps1' }
                   else { '.\scripts\ov-issue-service-key.ps1' }
    $svcBeforeStep = ''
    $envBeforeStep = Get-Content -LiteralPath (Join-Path (Get-Location) '.env') -ErrorAction SilentlyContinue
    foreach ($lnB in @($envBeforeStep)) { if ($lnB -match '^\s*OPENVIKING_SERVICE_KEY\s*=(.+)$') { $svcBeforeStep = $Matches[1].Trim() } }
    if (Test-Path -LiteralPath $ovSvcScript) {
        try {
            & $ovSvcScript -EnvFile (Join-Path (Get-Location) '.env') | Out-Host
            $ovSvcExit = $LASTEXITCODE
            if ($ovSvcExit -ne 0) {
                Write-Host "[WARN] ov-issue-service-key.ps1 exited $ovSvcExit - existing service key left unchanged." -ForegroundColor Yellow
            }
            $envAfterStep = Get-Content -LiteralPath (Join-Path (Get-Location) '.env') -ErrorAction SilentlyContinue
            foreach ($lnA in @($envAfterStep)) { if ($lnA -match '^\s*OPENVIKING_SERVICE_KEY\s*=(.+)$') { $script:ovServiceKeyNow = $Matches[1].Trim() } }
            if ($script:ovServiceKeyNow -and $script:ovServiceKeyNow -ne $svcBeforeStep) {
                $script:ovServiceKeyRotated = $true
                $envVars['OPENVIKING_SERVICE_KEY'] = $script:ovServiceKeyNow
            }
        } catch { Write-Host "[WARN] OpenViking service-key issuance could not run: $($_.Exception.Message)" -ForegroundColor Yellow }
    }
    $dfConn = ".\deer-flow-extensions-config.json"
    if (Test-Path -LiteralPath $dfConn) {
        try {
            $envNow = @{}
            foreach ($ln in Get-Content -LiteralPath (Join-Path (Get-Location) '.env')) {
                if ($ln -match '^\s*([A-Z0-9_]+)\s*=\s*(.*)$') { $envNow[$Matches[1]] = $Matches[2].Trim() }
            }
            $svcNow = $envNow['OPENVIKING_SERVICE_KEY']
            if ($svcNow -and $svcNow -notmatch '^change-me' -and $svcNow -match '^[A-Za-z0-9._-]+$') {
                $connRaw = [System.IO.File]::ReadAllText((Join-Path (Get-Location) $dfConn))
                $connObj = $connRaw | ConvertFrom-Json
                $ovEntry = $connObj.mcpServers.openviking
                if ($ovEntry -and $ovEntry.headers -and ($ovEntry.headers.'X-API-Key' -ne $svcNow)) {
                    $ovEntry.headers.'X-API-Key' = $svcNow
                    $patched = $connObj | ConvertTo-Json -Depth 50
                    [System.IO.File]::WriteAllText((Join-Path (Get-Location) $dfConn), $patched, (New-Object System.Text.UTF8Encoding($false)))
                    $dfRunningNow = docker compose -f compose.prod.yaml ps -q deer-flow
                    if ($dfRunningNow) { docker compose -f compose.prod.yaml restart deer-flow | Out-Host }
                    Write-Host "[OK] deer-flow OpenViking connector now carries the service key (deer-flow restarted)" -ForegroundColor Green
                }
            }
        } catch { Write-Host "[WARN] Could not patch the deer-flow OpenViking connector key: $($_.Exception.Message)" -ForegroundColor Yellow }
    }

    # 7c-bis. PROVE the restarted deer-flow actually loaded the bind-mounted code.
    #
    # Step 7c restarts deer-flow so mounted code takes effect, but a restart
    # proves only that the process started - not that the file it imported is the
    # one in the repo. Two real ways that diverges, both silent:
    #   - the repo pull was SKIPPED (dirty tracked file), so the mount still
    #     resolves to the OLD file and we restart onto old code;
    #   - the mount did not land (renamed upstream path, typo), so the container
    #     runs its baked copy.
    # In both cases the install finishes green and the machine behaves like the
    # previous release. Measured 2026-10-27: a clone with one edited tracked file
    # reported a successful update while the loop-guard patch was never applied.
    #
    # This asserts from INSIDE the container, because that is the only view that
    # matters. It checks a marker that exists ONLY in the windowed patch
    # (_tool_name_counter), so it fails on the old monotonic middleware.
    # Advisory, never fatal: an operator's own edit is not an install failure, and
    # blocking an update on it would be the wrong trade - the point is that it can
    # no longer be INVISIBLE.
    $dfRunning = docker compose -f compose.prod.yaml ps -q deer-flow
    if ($dfRunning) {
        $probe = @'
import sys
sys.path.insert(0, "/app/backend/packages/harness")
p = "/app/backend/packages/harness/deerflow/agents/middlewares/loop_detection_middleware.py"
try:
    src = open(p, encoding="utf-8").read()
except Exception as e:
    print("LOOPGUARD=UNREADABLE %s" % e); raise SystemExit(0)
print("LOOPGUARD=WINDOWED" if "_tool_name_counter" in src else "LOOPGUARD=MONOTONIC")
'@
        # Convention in this file (and enforced by scripts/test-ps51-native-stderr.ps1):
        # no executable `2>&1` anywhere - under PS 5.1 a native process writing to
        # stderr raises while it is being redirected, and the pipeline dies. The
        # helper flips ErrorActionPreference, and the redirect is `2>$null` so the
        # probe's stderr cannot kill the update. Success is judged by the marker we
        # asked for, not by exit code, so a missing marker falls through to WARN.
        $lg = (Invoke-WithNativeStderr { $probe | docker exec -i deer-flow /app/backend/.venv/bin/python 2>$null } | Out-String)
        if ($lg -match 'LOOPGUARD=WINDOWED') {
            Write-Host "[OK] deer-flow loaded the windowed loop guard from the repo patch" -ForegroundColor Green
        }
        elseif ($lg -match 'LOOPGUARD=MONOTONIC') {
            Write-Host "[WARN] deer-flow is running the OLD (monotonic) loop guard." -ForegroundColor Yellow
            Write-Host "  The bind-mounted patch in the container is not the repo's version," -ForegroundColor Yellow
            Write-Host "  so the 50-bash force-stop is STILL active on this machine." -ForegroundColor Yellow
            Write-Host "  Usual cause: the repo pull was skipped (see the warning above)." -ForegroundColor Yellow
            Write-Host "  Fix: resolve the dirty files, then re-run .\install.ps1 -Update." -ForegroundColor Yellow
        }
        else {
            Write-Host "[WARN] could not verify the loop guard inside deer-flow (it may still be starting)." -ForegroundColor Yellow
        }
    }
}

# 7d. Report qm sandbox drift.
#
# qm's agent executes inside a sandbox image PINNED BY DIGEST in
# deploy/qm-pacgate/qm.config.jsonc. Digest pinning is right - the isolation
# boundary should be immutable - but it means a repo update can change
# deploy/qm-pacgate/sandbox/ and the pinned image stays exactly as it was:
# the agent keeps running the OLD skills and tools, with no error. See
# plans/014 step 4.
#
# This REPORTS rather than rebuilds, deliberately:
#   - the rebuild needs Node 24 + npm + docker buildx and takes minutes;
#   - the digest must be repinned afterwards, which is a config change we should
#     not make unattended on a client machine;
#   - qm may not even be deployed on this machine.
# A wrong automatic rebuild would be a worse failure than a visible warning, so
# this makes the drift loud and leaves the decision to the operator.
if ($Update) {
    $repoRoot = Get-ClientBundleRepoRoot -BundleRoot $PSScriptRoot
    $qmScript = if ($repoRoot) {
        Join-Path $repoRoot 'scripts/qm-sandbox-fingerprint.ps1'
    } else {
        $null
    }
    # Only meaningful if this machine actually runs qm.
    if ($qmScript -and (Test-Path $qmScript) -and (Invoke-WithNativeStderr { docker ps --format '{{.Names}}' 2>$null | Select-String -SimpleMatch 'qm-' })) {
        Write-Host "`nChecking qm sandbox provenance..." -ForegroundColor Cyan
        $fpOut = Invoke-WithNativeStderr { & $QmPowerShell -NoProfile -File $qmScript -Json 2>$null }
        $fp = $null
        try { $fp = ($fpOut | Out-String).Trim() | ConvertFrom-Json } catch { }
        if ($fp) {
            switch ($fp.state) {
                'CURRENT' {
                    Write-Host "[OK] qm sandbox matches its source ($($fp.fingerprint.Substring(0,12))...)" -ForegroundColor Green
                }
                'NOT_RECORDED' {
                    Write-Host "[WARN] qm sandbox image is digest-pinned with no recorded source fingerprint." -ForegroundColor Yellow
                    Write-Host "       Cannot tell whether it matches deploy/qm-pacgate/sandbox/." -ForegroundColor Yellow
                    Write-Host "       See plans/014 step 4 for the rebuild + repin procedure." -ForegroundColor Yellow
                }
                'DRIFT' {
                    Write-Host "[WARN] qm sandbox source has CHANGED since the image was pinned." -ForegroundColor Yellow
                    Write-Host "       qm is running OLD skills and tools. Rebuild + repin:" -ForegroundColor Yellow
                    Write-Host "         cd deploy\qm-pacgate" -ForegroundColor Gray
                    Write-Host "         npm exec qm -- sandbox build   # then repin the printed digest" -ForegroundColor Gray
                    Write-Host "         pwsh -File ..\..\scripts\qm-sandbox-fingerprint.ps1 -Write" -ForegroundColor Gray
                }
            }
        }
        else {
            Write-Host "[WARN] qm sandbox check produced no parseable result; skipped." -ForegroundColor Yellow
        }
    }
}

# 7e. Staleness marker: report what is ACTUALLY running, not what was pulled.
#
# The failure this guards against has no other symptom. `compose pull` fetches
# new images, but the running containers keep executing the OLD ones until they
# are recreated - and on a machine where someone has been debugging, the gap can
# be days wide. Nothing errors; the app simply behaves like the old release. A
# "what am I running" answer is the difference between diagnosing that in
# seconds and a dev logging in to poke at it.
#
# The URL is <nginx-host-port>/version - NOT /build-info. nginx maps the clean
# `/version` location onto pacgate-api's /build-info, and pacgate-api itself
# publishes NO host port (`docker compose port pacgate-api` is empty), so nginx
# is the only way in from the host. Probing /build-info at the nginx port would
# hit the deer-flow frontend instead and return HTML, so the path matters.
#
# The host port is DERIVED, not assumed. compose.prod.yaml maps 8089:80, but a
# machine can legitimately remap it (the dev box for this project runs 8081),
# and a hardcoded 8089 would silently probe nothing and report "unreachable" on
# a perfectly healthy install - a false alarm that trains people to ignore the
# check. `docker compose port` answers with whatever is actually published.
#
# The response reports the version COMPILED INTO THE RUNNING BINARY, not the
# image tag. Those record what was deployed, and the failure worth catching is
# the deployed artifact disagreeing with the process actually serving traffic.
#
# Reports and never fails the install: an unreachable API during a restart is
# normal, and blocking an update on a health probe would be the wrong trade.
if ($Update) {
    Write-Host "`nChecking the running runtime version..." -ForegroundColor Cyan

    # Resolve the nginx host port. Try compose first; fall back to reading the
    # running container, which is authoritative when an override file was used.
    $frontPort = $null
    try {
        $portOut = Invoke-WithNativeStderr { (docker compose -f compose.prod.yaml port nginx 80 2>$null | Out-String).Trim() }
        if ($portOut -match ':(\d+)\s*$') { $frontPort = $Matches[1] }
    }
    catch { }
    if (-not $frontPort) {
        try {
            $insp = Invoke-WithNativeStderr { docker port pacgate-nginx 2>$null }
            foreach ($l in @($insp)) { if ($l -match ':(\d+)\s*$') { $frontPort = $Matches[1]; break } }
        }
        catch { }
    }
    if (-not $frontPort) { $frontPort = '8089' }  # documented default

    $versionUrl = "http://localhost:$frontPort/version"

    # Read the version compose pins, so the reported value is compared against
    # something rather than printed with nothing to check it against.
    $pinned = $null
    $pinnedRef = $null
    try {
        # -Encoding UTF8: PS 5.1 on a Chinese-locale host decodes BOM-less files as
        # ANSI/GBK; compose.prod.yaml carries Chinese comments.
        $composeTxt = Get-Content compose.prod.yaml -Raw -Encoding UTF8
        $m = [regex]::Match($composeTxt, '(?m)^\s*image:\s*(?<ref>ghcr\.io/[a-z0-9\-]+/pacgate-api:(?<v>\d+\.\d+\.\d+))\s*$')
        if ($m.Success) { $pinned = $m.Groups['v'].Value; $pinnedRef = $m.Groups['ref'].Value }
    }
    catch { }

    $reported = $null
    $revision = $null

    # Image identity, for the version-vs-content comparison below. Read AFTER the
    # pull (step 6), so $localTagId is what the tag points at NOW. The reference
    # comes from compose rather than being rebuilt here, so a namespace change
    # cannot silently make this check inspect a different image than the stack runs.
    $localTagId = $null
    $containerId = $null
    if ($Update -and $pinnedRef) {
        try {
            $localTagId = Invoke-WithNativeStderr { (docker inspect --format '{{.Id}}' $pinnedRef 2>$null | Out-String).Trim() }
            $containerId = Invoke-WithNativeStderr { (docker inspect --format '{{.Image}}' pacgate-api 2>$null | Out-String).Trim() }
        }
        catch { }
    }

    foreach ($attempt in 1..3) {
        try {
            $resp = Invoke-RestMethod -Uri $versionUrl -Method Get -TimeoutSec 5
            if ($resp.version) { $reported = $resp.version; $revision = $resp.revision; break }
        }
        catch { Start-Sleep -Seconds 3 }
    }

    if ($reported) {
        $rev = if ($revision -and $revision -ne 'unknown') { $revision.Substring(0, [Math]::Min(12, $revision.Length)) } else { 'unknown' }

        # REPORT THE REVISION EVEN WHEN THE VERSION MATCHES.
        #
        # This is the one case the version comparison CANNOT catch, and it is not
        # hypothetical - it is how the current release was cut. The version is
        # baked from CARGO_PKG_VERSION, which comes from the crate manifest, while
        # the revision comes from PAC_SOURCE_REVISION, which is the commit. If a
        # release ships without bumping Cargo.toml, a machine running the PREVIOUS
        # release and one running the new one both answer the same version, and
        # that comparison says OK. The revision is the only field that differs, so
        # it is printed here rather than buried.
        #
        # The install cannot resolve this on its own: knowing whether the tag
        # implies a rebuild is a decision about the workflow (whether it bumps the
        # manifest), and that is a repo property, not a machine property.
        if ($pinned -and $reported -ne $pinned) {
            # Pulled X, running Y. Not necessarily an error - the recreate may
            # still be in flight - but it is the exact condition that presents as
            # "the update did nothing".
            Write-Host "[WARN] Running pacgate-api is $reported but compose pins $pinned." -ForegroundColor Yellow
            Write-Host "       The container has not been recreated yet. If this persists:" -ForegroundColor Yellow
            Write-Host "         docker compose -f compose.prod.yaml up -d --force-recreate --no-deps pacgate-api" -ForegroundColor Gray
        }
        elseif ($Update -and $localTagId -and $containerId -and $localTagId -ne $containerId) {
            # THE CASE A VERSION COMPARISON CANNOT SEE, and it is the one that
            # actually happened here (2026-10-13).
            #
            # A version is a NAME; a digest is the CONTENT. Re-publishing the same
            # version with a different build moves the digest without moving the
            # version, so "running 0.1.28, compose pins 0.1.28" reads OK while the
            # machine executes the previous build. That is exactly how the 0.1.28
            # OCR-weights-tag re-point worked: 50252862c826 -> b5ef2b12b8de, same
            # version string, different image. This box ran the old one through a
            # whole "-Update" that printed [OK], because the only comparison made
            # was on the version.
            #
            # $localTagId is re-read AFTER the pull, so a stale local tag is not
            # being compared against itself.
            Write-Host "[WARN] pacgate-api reports $reported, but the RUNNING container is not the image the tag now points to." -ForegroundColor Yellow
            Write-Host "       running  $($containerId.Substring(0,[Math]::Min(12,$containerId.Length)))" -ForegroundColor Gray
            Write-Host "       tag now  $($localTagId.Substring(0,[Math]::Min(12,$localTagId.Length)))" -ForegroundColor Gray
            Write-Host "       Same version, different build - a re-published tag. Recreate to apply:" -ForegroundColor Yellow
            Write-Host "         docker compose -f compose.prod.yaml up -d" -ForegroundColor Gray
        }
        else {
            Write-Host "[OK] pacgate-api reports $reported (source revision $rev)" -ForegroundColor Green
            if ($rev -eq 'unknown') {
                # A missing revision means the build arg was not passed, so this
                # machine cannot state which commit it runs. Report it as the gap
                # it is rather than letting 'unknown' read as a value.
                Write-Host "       NOTE: the revision is 'unknown', so this machine cannot confirm" -ForegroundColor Yellow
                Write-Host "             WHICH commit it is running - only which version string." -ForegroundColor Yellow
                Write-Host "             A rebuild of old source at a new tag is invisible here." -ForegroundColor Yellow
            }
        }
    }
    else {
        # TWO distinct causes, and conflating them sends people down the wrong
        # path. An old image predates /build-info entirely, in which case the
        # answer is "this install is behind", not "wait for startup".
        $img = Invoke-WithNativeStderr { (docker inspect pacgate-api --format '{{.Config.Image}}' 2>$null | Out-String).Trim() }
        Write-Host "[WARN] Could not read $versionUrl; skipping the staleness check." -ForegroundColor Yellow
        if ($img -match 'jzkk720|:0\.1\.[0-9]$') {
            Write-Host "       The running image is $img" -ForegroundColor Yellow
            Write-Host "       This image predates /version, so it cannot report its build." -ForegroundColor Yellow
        }
        else {
            Write-Host "       Expected while the stack is still starting." -ForegroundColor Yellow
        }
        Write-Host "       Check manually:  curl $versionUrl" -ForegroundColor Gray
    }
}

# 7f. Re-stage the qm runtime config from the tracked source.
#
# R2 in deploy/qm-pacgate/INTEGRATION-MAP.md, the largest remaining gap in the
# unattended-update goal. `setup-qm.ps1` stages deploy/qm-pacgate/ into this
# directory, and step 1 above refreshes the TRACKED copy on every -Update. But
# the RUNTIME copy is a different directory that nothing re-staged, so a qm
# config change reaching a deployed machine required re-running setup-qm.ps1 by
# hand - and that script prompts for admin email and bridge credentials, so it is
# not something to run unattended.
#
# There is a second, quieter consequence. `qm-sandbox-fingerprint.ps1` reads and
# writes the TRACKED qm.config.jsonc (its $qmDir is deploy/qm-pacgate), while qm
# actually RUNS the runtime copy. So the drift detector can report CURRENT while
# the config being executed is an older revision - the check inspects a different
# file than the one in play. Re-staging converges them, which is what makes the
# detector's answer meaningful.
#
# SAFE BY CONSTRUCTION:
#   - .env is EXCLUDED, so generated secrets are never overwritten.
#   - node_modules and .generated are excluded (machine-local, bulky, rebuildable).
#   - *.bak.* is excluded, so backups are not copied onto themselves.
#   - It copies FILES ONLY. No container is restarted and `qm up` is never run,
#     so the R4 contention between `qm up` and compose.qm.yaml cannot be triggered.
#
# A config change needs qm restarted to take effect, and that is deliberately
# left to the operator with the exact command printed - the same reasoning as
# step 7d's sandbox report. An unattended restart of a client's co-working stack
# is a worse failure than a precise instruction.
if ($Update) {
    $qmRuntime = Join-Path $PSScriptRoot 'qm-pacgate'
    $repoRoot = Get-ClientBundleRepoRoot -BundleRoot $PSScriptRoot
    $qmSource = if ($repoRoot) {
        Join-Path $repoRoot 'deploy/qm-pacgate'
    } else {
        $null
    }

    if ((Test-Path $qmRuntime) -and $qmSource -and (Test-Path $qmSource)) {
        Write-Host "`nRe-staging the qm runtime config from the tracked source..." -ForegroundColor Cyan

        $qmExclude = @('.env', 'node_modules', '.generated')
        $changed = @()
        $added = @()

        $tracked = Get-ChildItem -LiteralPath $qmSource -Recurse -File -Force | Where-Object {
            $rel = $_.FullName.Substring($qmSource.Length).TrimStart('\', '/')
            $top = ($rel -split '[\\/]')[0]
            ($qmExclude -notcontains $top) -and ($_.Name -notmatch '\.bak\.')
        }

        foreach ($f in $tracked) {
            $rel = $f.FullName.Substring($qmSource.Length).TrimStart('\', '/')
            $dest = Join-Path $qmRuntime $rel

            $destDir = Split-Path -Parent $dest
            if (-not (Test-Path $destDir)) { New-Item -ItemType Directory -Force -Path $destDir | Out-Null }

            if (Test-Path $dest) {
                # Compare CONTENT, not timestamps: a git checkout rewrites mtimes
                # on files whose bytes are identical, which would report every
                # file as changed on every update and bury the real change.
                $srcHash = (Get-PacgateFileSha256 -Path $f.FullName)
                $dstHash = (Get-PacgateFileSha256 -Path $dest)
                if ($srcHash -ne $dstHash) {
                    Copy-Item -LiteralPath $f.FullName -Destination $dest -Force
                    $changed += $rel
                }
            }
            else {
                Copy-Item -LiteralPath $f.FullName -Destination $dest -Force
                $added += $rel
            }
        }

        if ($changed.Count -eq 0 -and $added.Count -eq 0) {
            Write-Host "[OK] qm config already matches the tracked source" -ForegroundColor Green
        }
        else {
            if ($added.Count -gt 0) {
                Write-Host "  NEW tracked files staged: $($added -join ', ')" -ForegroundColor Yellow
            }
            if ($changed.Count -gt 0) {
                Write-Host "  UPDATED (were stale on this machine): $($changed -join ', ')" -ForegroundColor Yellow
            }
            Write-Host "  [ACTION] qm must be restarted to pick these up. It is NOT restarted" -ForegroundColor Yellow
            Write-Host "           automatically: an unattended restart of the co-working" -ForegroundColor Yellow
            Write-Host "           stack is not something to do blind. To apply now:" -ForegroundColor Yellow
            Write-Host "             cd qm-pacgate" -ForegroundColor Gray
            Write-Host "             docker compose -f compose.qm.yaml restart" -ForegroundColor Gray
            Write-Host "           Do NOT also run 'qm up' in the same directory - both paths" -ForegroundColor Yellow
            Write-Host "           contend for the same volumes and network (R4)." -ForegroundColor Yellow
        }

        # THE SANDBOX IMAGE MUST FOLLOW THE RELEASE.
        #
        # setup-qm.ps1 establishes the keeper, but its whole block runs only on a
        # first install (`if (-not $Update)` at the qm section). So after every
        # `-Update` the compose pin moved to the new release while the local store
        # still held the OLD image - and nothing pulled the new one. Measured
        # 2026-12-13: the running qm core asked for
        # `qm-pacgate-sandbox-local:0.3.17` while the tree pinned 0.3.24 and the
        # store held 0.3.22. Every sandbox then failed to start with
        # "local sandbox image ... not found", which reads as a network or prune
        # problem and is neither - it is a pin that nothing advanced.
        #
        # Runs AFTER the re-stage above, so it reads the version just written
        # rather than the one that was there before.
        $keeper = if ($repoRoot) { Join-Path $repoRoot 'scripts/ensure-qm-sandbox.ps1' } else { $null }
        if ($keeper -and (Test-Path -LiteralPath $keeper)) {
            Write-Host '  Ensuring the qm sandbox image matches this release...' -ForegroundColor DarkGray
            & $keeper -StagedDir $qmRuntime
            if ($LASTEXITCODE -ne 0) {
                # Not fatal: qm is up and only exec-tool turns need a sandbox. Say so
                # loudly rather than failing an otherwise complete update.
                Write-Host '  [WARN] the qm sandbox image could not be pulled/held.' -ForegroundColor Yellow
                Write-Host "         Sandbox (exec-tool) turns will fail until this succeeds: $keeper" -ForegroundColor Yellow
            }
        }

        # Secrets are preserved by design; say so, because "re-staged" could
        # otherwise read as "rese t".
        if (Test-Path (Join-Path $qmRuntime '.env')) {
            $qmEnvPath = Join-Path $qmRuntime '.env'
            $qmModelPinsChanged = @()
            # 2026-12-27: 1017 is superseded by the 1214 build of the same model -
            # keep the model family a machine pinned, only move it to the replacement.
            if (Update-KnownLegacyModelPin `
                -Path $qmEnvPath `
                -Name 'PI_MODEL' `
                -LegacyValues @('deepseek-v4.1-flash:1017-cloud') `
                -TargetValue 'deepseek-v4.1-flash:1214-cloud') {
                $qmModelPinsChanged += 'PI_MODEL -> deepseek-v4.1-flash:1214-cloud'
            }
            elseif (Update-KnownLegacyModelPin `
                -Path $qmEnvPath `
                -Name 'PI_MODEL' `
                -LegacyValues @(
                    'deepseek-v4.1-flash:cloud',
                    'glm-5.3-flash:cloud',
                    'minimax-m3.1-flash:cloud'
                ) `
                -TargetValue 'inkling-2-small:cloud') {
                $qmModelPinsChanged += 'PI_MODEL -> inkling-2-small:cloud'
            }
            foreach ($utilityPin in @('PI_DETECT_MODEL', 'PI_TITLE_MODEL', 'PI_JUDGE_MODEL')) {
                if (Update-KnownLegacyModelPin `
                    -Path $qmEnvPath `
                    -Name $utilityPin `
                    -LegacyValues @('glm-5.3-flash:cloud') `
                    -TargetValue 'minimax-m3.1-flash:cloud') {
                    $qmModelPinsChanged += "$utilityPin -> minimax-m3.1-flash:cloud"
                }
            }
            # Converge the running QM core container's env (LOCAL_SANDBOX_IMAGE,
            # model pins) with staged compose.qm.yaml. A plain `restart` does NOT
            # update container environment variables - only recreate does - and
            # otherwise QM core keeps launching the OLD 0.3.31 sandbox wrapper
            # forever after an update (observed live 2027-01-01: staged compose
            # pinned 0.3.32 while qm-pacgate-core still had 0.3.31 in env).
            $stagedComposeQ = Get-Content (Join-Path $qmRuntime 'compose.qm.yaml') -Raw -ErrorAction SilentlyContinue
            $mStageImg = [regex]::Match($stagedComposeQ, 'LOCAL_SANDBOX_IMAGE:\s*\$\{LOCAL_SANDBOX_IMAGE:-([^}]+)\}')
            $wantSandboxImg = if ($mStageImg.Success) { $mStageImg.Groups[1].Value.Trim() } else { '' }
            $runSandboxImg = ''
            if ($wantSandboxImg) {
                try { $runSandboxImg = (Invoke-WithNativeStderr { docker exec qm-pacgate-core printenv LOCAL_SANDBOX_IMAGE 2>$null } | Out-String).Trim() } catch { $runSandboxImg = '' }
            }
            if ($wantSandboxImg -and $runSandboxImg -ne $wantSandboxImg) {
                Write-Host "  Recreating qm core so running LOCAL_SANDBOX_IMAGE ('$runSandboxImg') matches staged ('$wantSandboxImg')..." -ForegroundColor Yellow
                Push-Location $qmRuntime
                try {
                    Invoke-WithNativeStderr { docker compose -f compose.qm.yaml up -d --force-recreate --no-deps core }
                } finally { Pop-Location }
                Write-Host "  [OK] qm core recreated on '$wantSandboxImg'" -ForegroundColor Green
            }

            if ($qmModelPinsChanged.Count -gt 0) {
                Write-Host '  [OK] Migrated known legacy qm model pins:' -ForegroundColor Green
                $qmModelPinsChanged | ForEach-Object { Write-Host "       $_" -ForegroundColor DarkGray }
                Write-Host '       Restart qm core to apply the migrated role split:' -ForegroundColor Yellow
                Write-Host '         cd qm-pacgate; docker compose -f compose.qm.yaml restart core' -ForegroundColor Gray
            }

            # OpenViking service key propagation. qm's sandbox authenticates to
            # OpenViking with the SAME account-scoped key the deer-flow lane uses,
            # copied into this file when the stack was first staged. If the key is
            # re-issued during -Update (the account store was rebuilt, or the stored
            # key stopped authenticating), the copy here goes stale and every
            # ov-*/pacgate-qm memory call from a sandbox starts failing with 401
            # while the deer-flow lane works - the exact split-brain this file is
            # meant to prevent. Only ever overwrite when we actually rotated a key
            # in THIS run; never invent one.
            # Sync QM's OpenViking service key from the bundle's VERIFIED service key
            # whenever QM's copy differs - not only on a same-run rotation. A failed
            # or skipped issuance in an earlier run could leave QM holding an old key
            # that OpenViking now answers with 401 (observed live 2027-01-01 after the
            # 0.3.32 OpenViking update). Update both OPENVIKING_SERVICE_KEY and
            # OPENVIKING_API_KEY (setup-qm.ps1 maps OPENVIKING_API_KEY = service key)
            # and RECREATE core (not `restart`, which does not reload container env).
            $qmEnvForKey = Get-Content -LiteralPath $qmEnvPath -Raw -ErrorAction SilentlyContinue
            $qmSvcExisting = ''
            $mQmSvc = [regex]::Match($qmEnvForKey, '(?m)^\s*OPENVIKING_SERVICE_KEY\s*=\s*(.*)$')
            if ($mQmSvc.Success) { $qmSvcExisting = $mQmSvc.Groups[1].Value.Trim() }
            $targetSvcKey = $envVars['OPENVIKING_SERVICE_KEY']
            if ($targetSvcKey -and $targetSvcKey -notmatch '^change-me' -and $qmSvcExisting -ne $targetSvcKey) {
                $qmEnvRaw0 = [System.IO.File]::ReadAllText($qmEnvPath)
                $patchedKey = $targetSvcKey.Replace('$', '$$$$')
                if ($qmEnvRaw0 -match '(?m)^\s*OPENVIKING_SERVICE_KEY\s*=') {
                    $qmEnvRaw0 = [regex]::Replace($qmEnvRaw0, '(?m)^\s*OPENVIKING_SERVICE_KEY\s*=.*$', "OPENVIKING_SERVICE_KEY=$patchedKey")
                } else {
                    $nl0 = if ($qmEnvRaw0.Length -eq 0 -or $qmEnvRaw0.EndsWith("`n")) { '' } else { "`r`n" }
                    $qmEnvRaw0 = $qmEnvRaw0 + "$nl0" + "OPENVIKING_SERVICE_KEY=$targetSvcKey`r`n"
                }
                if ($qmEnvRaw0 -match '(?m)^\s*OPENVIKING_API_KEY\s*=') {
                    $qmEnvRaw0 = [regex]::Replace($qmEnvRaw0, '(?m)^\s*OPENVIKING_API_KEY\s*=.*$', "OPENVIKING_API_KEY=$patchedKey")
                } else {
                    $qmEnvRaw0 = $qmEnvRaw0.TrimEnd() + "`r`nOPENVIKING_API_KEY=$targetSvcKey`r`n"
                }
                [System.IO.File]::WriteAllText($qmEnvPath, $qmEnvRaw0, (New-Object System.Text.UTF8Encoding($false)))
                Write-Host "  [OK] qm .env OpenViking service key synchronized with bundle key" -ForegroundColor Green
                Push-Location $qmRuntime
                try {
                    Invoke-WithNativeStderr { docker compose -f compose.qm.yaml up -d --force-recreate --no-deps core }
                } finally { Pop-Location }
                Write-Host "  [OK] qm core recreated so sandbox picks up the new OpenViking key and sandbox image pin" -ForegroundColor Green
            }

            Write-Host "  (.env preserved - generated qm secrets are left untouched)" -ForegroundColor Gray

            # Additive repair of a NON-SECRET key that the re-stage cannot supply.
            #
            # The staged compose.qm.yaml derives six browser-facing OAuth URLs
            # from ${QM_PUBLIC_URL:-http://localhost:8182} and publishes the core
            # front door on ${QM_PUBLIC_PORT:-8182}. A machine installed before
            # that key existed has no QM_PUBLIC_URL in .env, so compose falls back
            # to localhost - and because OAuth is a BROWSER redirect, remote users
            # are sent to their own loopback and can never sign in.
            #
            # 8181 was the pre-0.1.18 portal port. 0.1.18 collapsed portal/web-ui/
            # admin/auth into `core`, which publishes 8182 (QM_PUBLIC_PORT). A repair
            # that wrote 8181 would point the browser at a port nothing listens on,
            # so the default here tracks the compose default, not the old portal.
            #
            # This is the same trap as GATEWAY_CORS_ORIGINS above: a correct
            # tracked default does nothing on a machine whose generated file was
            # written by an older release. -Update re-stages config but does NOT
            # run setup-qm.ps1 (which is interactive), so without this the fix
            # would reach AIPC 1 and AIPC 2 as dead config. The key is not a
            # secret and is not bound to any volume, so it is safe to add here.
            $qmEnvRaw = [System.IO.File]::ReadAllText($qmEnvPath)
            if ($qmEnvRaw -match '(?m)^\s*QM_PUBLIC_URL\s*=') {
                Write-Host "  [OK] QM_PUBLIC_URL already set (browser-facing OAuth origin)" -ForegroundColor Green
            }
            else {
                $qmHostName = try { ([System.Net.Dns]::GetHostName()).ToLower() } catch { 'localhost' }
                if ([string]::IsNullOrWhiteSpace($qmHostName)) { $qmHostName = 'localhost' }
                $qmUrl = "http://${qmHostName}:8182"
                $nl = if ($qmEnvRaw.Length -eq 0 -or $qmEnvRaw.EndsWith("`n")) { '' } else { "`r`n" }
                [System.IO.File]::AppendAllText(
                    $qmEnvPath,
                    "$nl" + "QM_PUBLIC_URL=$qmUrl`r`n",
                    [System.Text.UTF8Encoding]::new($false)
                )
                Write-Host "  [OK] Added QM_PUBLIC_URL=$qmUrl to the qm .env" -ForegroundColor Green
                Write-Host "       Without it the OAuth issuer advertised localhost, so signing in" -ForegroundColor Gray
                Write-Host "       from any other computer redirected to that computer instead." -ForegroundColor Gray
            }
        }
    }
    elseif ((Test-Path $qmRuntime) -and -not (Test-Path $qmSource)) {
        Write-Host "`n[WARN] qm is deployed but the tracked source is missing:" -ForegroundColor Yellow
        Write-Host "       $qmSource" -ForegroundColor Yellow
        Write-Host "       Refusing to re-stage; the runtime config is left as it is." -ForegroundColor Yellow
    }
}

# 7g. Bring up qm (Runtime 3) on a FIRST install.
#
# WHY THIS IS NEW. Until 2026-10-03 the installer deliberately never started qm -
# every qm step only re-staged config and printed an instruction, because qm was
# an optional side-lane. The deployment model is now "every AIPC runs all three
# runtimes", so leaving qm down means the installer ships a stack that is missing
# a third of its product.
#
# WHY ONLY ON FIRST INSTALL, NOT -Update. A restart of the co-working stack is
# user-visible (qm is where staff work), and the R4 contention between `qm up` and
# compose.qm.yaml means an automated path has to pick one and be right. On a FIRST
# install nobody is mid-session, so there is nothing to interrupt; on -Update the
# operator may be in it. -Update therefore keeps the existing print-the-command
# behaviour, and this block only runs when the stack is not already up.
#
# The bridge is a SEPARATE, least-privilege service account. It is NOT the
# deployment's own PACGATE_API_EMAIL: the sandbox runs model-directed tool calls,
# so it gets its own attorney-scoped credential. Because self-registration is
# first-user-only, this block provisions that account through POST /api/auth/users
# using the admin the installer bootstrapped in step 6a.
if (-not $Update) {
    $qmDir  = Join-Path $PSScriptRoot 'qm-pacgate'
    $qmRuntimeEnv = Join-Path $qmDir '.env'
    $qmSetup = Join-Path $PSScriptRoot 'setup-qm.ps1'

    Write-Host "`nBringing up qm (Runtime 3 - co-working workspace)..." -ForegroundColor Cyan

    # Detect a RUNNING STACK, not the presence of a directory.
    #
    # The first attempt tested `Test-Path $qmDir` and treated "the directory does
    # not exist" as "this is a first install". That is a different question, and it
    # is the wrong one twice over:
    #   * the directory is created by setup-qm.ps1 when it stages, so bootstrap and
    #     staging were the same branch - meaning the stage-only path below could
    #     never run, and the bridge identity would never be written;
    #   * `docker ps | Select-String 'qm-'` counts CONTAINERS, and the substring
    #     also matches `qm-mailpit`, so a lone mailpit container reported "qm is
    #     already running" and skipped everything.
    # Ask the actual question: has qm been bootstrapped AND is it up?
    #
    # The threshold is DERIVED from compose.qm.yaml, not written as a number.
    # It was `-ge 6` for the 0.1.4 six-service topology; 0.1.18 collapsed that to
    # core + pg, so a healthy qm reported "NOT running (2 of 6 containers up)" and
    # "[OK] qm is already running" could never print. Replacing 6 with 2 would
    # reproduce the same defect at the next topology change, so read the count.
    #
    # Counts the `services:` block only - a bare `^  name:$` match also catches the
    # top-level `volumes:`/`networks:` entries (qm-pacgate-coredata, default, ...)
    # and reported 5 for a two-service file when this was first written.
    $qmComposeForCount = Join-Path $qmDir 'compose.qm.yaml'
    $qmExpected = if (Test-Path $qmComposeForCount) {
        # Count only services a DEFAULT `up` starts. A profile-gated service
        # (sandbox-view uses `profiles: ["view"]`) never starts without its
        # profile, so counting it makes a healthy machine report NOT running:
        # measured 2026-11-30, this derived 3 while 2 containers were up, and
        # "[OK] qm is already running" could never print.
        #
        # The tracker is per-service: a `profiles:` line belongs to the service
        # block it sits in, so it is remembered for the current service and reset
        # when the next one starts. Checking "is there a profiles: anywhere in the
        # file" would exclude everything and report 0.
        $inServices = $false; $n = 0
        $currentHasProfile = $false
        $currentIsService = $false
        foreach ($line in (Get-Content $qmComposeForCount)) {
            if ($line -match '^services:\s*$') { $inServices = $true; continue }
            if ($line -match '^[a-zA-Z0-9_-]+:\s*$') {
                # Leaving services (a top-level volumes:/networks: key).
                if ($currentIsService -and -not $currentHasProfile) { $n++ }
                $inServices = $false; $currentIsService = $false; $currentHasProfile = $false
                continue
            }
            if (-not $inServices) { continue }
            if ($line -match '^  ([a-zA-Z0-9_-]+):\s*$') {
                # A new service begins; commit the previous one.
                if ($currentIsService -and -not $currentHasProfile) { $n++ }
                $currentIsService = $true; $currentHasProfile = $false
                continue
            }
            if ($currentIsService -and $line -match '^\s+profiles:') { $currentHasProfile = $true }
        }
        # The last service in the file has no following key to trigger the commit.
        if ($currentIsService -and -not $currentHasProfile) { $n++ }
        $n
    } else { 0 }
    if ($qmExpected -le 0) { $qmExpected = 2 }
    $qmRunning = @(Invoke-WithNativeStderr { docker ps --filter 'name=qm-pacgate-' --format '{{.Names}}' 2>$null }).Count -ge $qmExpected
    if ($qmRunning) {
        Write-Host "[OK] qm is already running - left untouched" -ForegroundColor Green
    }
    elseif (-not (Test-Path $qmSetup)) {
        Write-Host "[WARN] setup-qm.ps1 not found; skipping Runtime 3." -ForegroundColor Yellow
    }
    else {
        # Two INDEPENDENT questions, deliberately not nested:
        #   (1) does the bridge account need creating? (bootstrap - needs an admin)
        #   (2) does the qm runtime config need staging? (setup-qm.ps1, stage only)
        # The first attempt answered both from `$qmDir exists`, which conflated them
        # and made the 409 recovery path unreachable (it looked for an `.env` that
        # could not exist in a branch that only ran when the directory did not).
        $needsBootstrap = -not (Test-Path $qmRuntimeEnv)
        $bridgeEmail = 'qm-bridge@pacgate.local'
        $bridgePass  = ''
        $bridgeReady = $false

        $qmAdmin     = if ($envVars.ContainsKey('PACGATE_API_EMAIL'))    { $envVars['PACGATE_API_EMAIL'] }    else { '' }
        $qmAdminPass = if ($envVars.ContainsKey('PACGATE_API_PASSWORD')) { $envVars['PACGATE_API_PASSWORD'] } else { '' }

        if ($needsBootstrap) {
            # The bridge is a SEPARATE, least-privilege service account, per the
            # deployment handbooks ("Pacgate bridge - a service account in
            # pacgate-api, used by the sandbox tool"). The sandbox runs
            # model-directed tool calls, so it gets its own attorney-scoped
            # credential instead of the deployment's own identity.
            #
            # Provisioning it needs an administrator, so this block:
            #   1. logs in as the admin the installer just bootstrapped,
            #   2. creates the bridge account via POST /api/auth/users (the route
            #      that exists precisely because self-registration is
            #      first-user-only),
            #   3. hands the credential to setup-qm.ps1 below.
            # If any step fails it says so and leaves Runtime 3 to a manual run
            # rather than guessing a credential, because a wrong bridge password
            # surfaces much later as a 401 inside a sandbox tool call.
            if (-not $qmAdmin -or -not $qmAdminPass) {
                Write-Host "[WARN] PACGATE_API_EMAIL / PACGATE_API_PASSWORD are not set in .env -" -ForegroundColor Yellow
                Write-Host "       cannot provision the bridge account. Run .\setup-qm.ps1 by hand." -ForegroundColor Yellow
            }
            else {
                Write-Host "  provisioning the qm bridge account ('$bridgeEmail')..." -ForegroundColor Gray
                $BaseUrl = 'http://localhost:8089/pacgate'
                try {
                    $loginBody = @{ email = $qmAdmin; password = $qmAdminPass } | ConvertTo-Json -Compress
                    $login = Invoke-RestMethod -Uri "$BaseUrl/api/auth/login" -Method Post `
                        -Body $loginBody -ContentType 'application/json' -TimeoutSec 20
                    $tok = $login.token
                    if (-not $tok) { throw "login returned no token" }

                    # 32 bytes of CSPRNG hex, byte-for-byte the same construction as
                    # setup-qm.ps1's New-SecretHex.
                    #
                    # NOT inlined as a clever one-liner. The first attempt here was
                    # `-join ((New-Object byte[] 32) | ForEach-Object { RNG.GetBytes($_); $_ } |
                    # ForEach-Object { $_.ToString('x2') })`, which looked reasonable
                    # and produced SIXTY-FOUR ZEROS - the pipeline bound the byte
                    # array as a single item, so it was never filled element-wise and
                    # `.ToString('x2')` on the array yielded "0" repeated. That would
                    # have silently set a fixed all-zero bridge password. Verified by
                    # running it, not by reading it.
                    $rngBytes = New-Object byte[] 32
                    [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($rngBytes)
                    $bridgePass = -join ($rngBytes | ForEach-Object { $_.ToString('x2') })
                    if ($bridgePass.Length -ne 64 -or $bridgePass -match '^0+$') {
                        # Refuse to ship a credential that failed to generate. An
                        # all-zero or short password is indistinguishable from a
                        # working one until an authentication fails elsewhere.
                        throw "bridge password generation produced an invalid value (length $($bridgePass.Length))"
                    }

                    $hdr = @{ Authorization = "Bearer $tok" }
                    $createBody = @{ email = $bridgeEmail; password = $bridgePass; role = 'attorney' } | ConvertTo-Json -Compress
                    try {
                        Invoke-RestMethod -Uri "$BaseUrl/api/auth/users" -Method Post -Headers $hdr `
                            -Body $createBody -ContentType 'application/json' -TimeoutSec 20 | Out-Null
                        Write-Host "  [OK] bridge account created" -ForegroundColor Green
                        $bridgeReady = $true
                    }
                    catch {
                        # 409 = the account already exists, which is not an error
                        # (re-running the installer is expected) but also means the
                        # stored password is unknown. A NEW password must not be
                        # written to .env for it, or the account and the config
                        # would disagree - so this is reported, not papered over.
                        #
                        # `?.` is PS7-only and install.ps1 must parse under the
                        # Windows built-in PowerShell 5.1 too (the AIPC runbook
                        # invokes .\install.ps1 without a pwsh prerequisite, and
                        # a parse error kills the whole installer). Expand it
                        # for both PS 5.1 and 7+: a DNS failure,
                        # connection-refused, or timeout leaves Response null;
                        # without the null guard the property access throws and
                        # the operator sees a null-reference error instead of
                        # the transport failure.
                        $code = $null
                        if ($_.Exception.Response) { $code = $_.Exception.Response.StatusCode.value__ }
                        if ($code -eq 409) {
                            Write-Host "  [OK] bridge account already exists" -ForegroundColor Green
                            Write-Host "       its password is whatever was set when it was created." -ForegroundColor Gray
                            Write-Host "       setup-qm.ps1 will prompt for it below." -ForegroundColor Gray
                        }
                        elseif ($null -eq $code) {
                            throw "could not reach $BaseUrl (transport failure, not a duplicate)"
                        }
                        else {
                            throw "create_user returned HTTP $code"
                        }
                    }
                }
                catch {
                    # `ErrorDetails.Message` carries the API's JSON body; for an
                    # HTTP error, `Exception.Message` is only
                    # "Response status code does not indicate success: 401 ...".
                    # The whole premise of this work is that the admin previously
                    # was not an admin, so a 401/403 here is the LIKELIEST first
                    # failure and the operator needs the reason, not the status.
                    $detail = $_.ErrorDetails.Message
                    if (-not $detail) { $detail = $_.Exception.Message }
                    Write-Host "[WARN] could not provision the bridge account: $detail" -ForegroundColor Yellow
                    Write-Host "       Runtime 3 will need '.\setup-qm.ps1' run by hand." -ForegroundColor Yellow
                }
            }
        }

        # Stage + start. setup-qm.ps1 is called in BOTH cases, because it owns the
        # staging into $qmDir - so on a first install this is also what creates the
        # directory. It is idempotent: with an .env present it preserves it and only
        # refreshes the tracked definition files, which is exactly the re-stage the
        # -Update path documents.
        $setupArgs = @('-NoProfile', '-File', $qmSetup, '-AdminEmail', $qmAdmin)
        if ($bridgeReady) {
            $setupArgs += @('-BridgeEmail', $bridgeEmail, '-BridgePassword', $bridgePass)
        }
        try {
            if ($bridgeReady) {
                Write-Host "  staging + bootstrapping qm (bridge=$bridgeEmail)..." -ForegroundColor Gray
            }
            else {
                Write-Host "  staging qm (bridge credentials must be entered when prompted)..." -ForegroundColor Gray
            }
            & $QmPowerShell @setupArgs
            if ($LASTEXITCODE -ne 0) {
                Write-Host "[WARN] setup-qm.ps1 exited $LASTEXITCODE - Runtime 3 may not be up." -ForegroundColor Yellow
                Write-Host "       Re-run it by hand to see the error in full." -ForegroundColor Yellow
            }
        }
        catch {
            Write-Host "[WARN] setup-qm.ps1 failed: $($_.Exception.Message)" -ForegroundColor Yellow
        }

        # Start it. `docker compose` and NOT `qm up`: the CLI's which() shells out
        # to POSIX /bin/sh, which does not exist on native Windows, so `qm up`
        # cannot run on an AIPC at all. compose bypasses that entirely and is the
        # path the project already uses (plans/010 migrated to it for this reason).
        # R4 is respected by picking exactly ONE path - compose - and never mixing.
        if (Test-Path (Join-Path $qmDir 'compose.qm.yaml')) {
            # External network/volumes are declared `external: true`, so they must
            # exist before compose will start; compose does not create them.
            Invoke-WithNativeStderr { docker network create qm-pacgate *>$null }
            Invoke-WithNativeStderr { docker volume create qm-pacgate-coredata *>$null }
            Invoke-WithNativeStderr { docker volume create qm-pacgate-pgdata *>$null }

            Push-Location $qmDir
            try {
                docker compose -f compose.qm.yaml up -d
                if ($LASTEXITCODE -eq 0) {
                    Start-Sleep -Seconds 15
                    # Same derived threshold as the guard above; see the note there
                    # for why this is read from compose instead of hardcoded (it was
                    # 6, matching the retired 0.1.4 six-service topology).
                    $qmUp = @(Invoke-WithNativeStderr { docker ps --filter 'name=qm-pacgate-' --format '{{.Names}}' 2>$null }).Count
                    if ($qmUp -ge $qmExpected) {
                        Write-Host "[OK] qm running ($qmUp containers)" -ForegroundColor Green
                    }
                    else {
                        Write-Host "[WARN] only $qmUp qm container(s) up (expected $qmExpected)." -ForegroundColor Yellow
                        Write-Host "       A crash-looping container is usually a config value:" -ForegroundColor Yellow
                        Write-Host "         docker logs qm-pacgate-core --tail 30" -ForegroundColor Gray
                    }
                }
                else {
                    Write-Host "[WARN] 'docker compose -f compose.qm.yaml up -d' exited $LASTEXITCODE." -ForegroundColor Yellow
                }
            }
            finally { Pop-Location }
        }
        else {
            Write-Host "[WARN] qm was not staged ($qmDir\compose.qm.yaml is missing) - Runtime 3 is NOT up." -ForegroundColor Yellow
            Write-Host "       Run .\setup-qm.ps1 by hand, then: cd qm-pacgate; docker compose -f compose.qm.yaml up -d" -ForegroundColor Yellow
        }
    }
}

# 7h. Reconcile qm's live model registry.
#
# The tracked qm.config.jsonc describes the desired role split, but qm persists the
# custom provider and org base model in Postgres. Re-staging files at step 7f or
# changing PI_MODEL in .env does not migrate that runtime state, so a legacy AIPC
# can keep MiniMax as its sole effective picker choice after every -Update even
# though the tracked defaults now name Inkling as the master and register all
# five cloud models. The same mismatch also affects a first install if setup-qm
# starts core without performing this live reconciliation.
#
# This is idempotent and does not restart qm. The registration script only updates
# the live custom-provider record and org base-model pointer after authenticating
# through qm's admin API.
$qmProviderRuntime = Join-Path $PSScriptRoot 'qm-pacgate'
$qmProviderScript = Join-Path $qmProviderRuntime 'register-ollama-provider.ps1'
$qmCoreRunning = @(Invoke-WithNativeStderr {
    docker ps --filter 'name=^qm-pacgate-core$' --format '{{.Names}}' 2>$null
}) -contains 'qm-pacgate-core'

if ($qmCoreRunning -and (Test-Path -LiteralPath $qmProviderScript)) {
    Write-Host "`nReconciling qm's live Ollama model provider..." -ForegroundColor Cyan
    # If QM core was just recreated above (key or sandbox-image convergence), its
    # container is running well before its HTTP server answers /auth/admin-login.
    # Wait for the login front door (401/200/405/303 all prove HTTP is listening)
    # for up to 120 s instead of failing immediately on connection-refused.
    for ($w = 0; $w -lt 24; $w++) {
        $probeQ = ''
        try { $probeQ = (Invoke-WithNativeStderr { & curl.exe -s -o NUL -w '%{http_code}' "http://localhost:8182/auth/admin-login" 2>$null } | Out-String).Trim() } catch { $probeQ = '' }
        if ($probeQ -in @('200', '303', '302', '401', '405')) { break }
        Start-Sleep -Seconds 5
    }
    & $QmPowerShell -NoProfile -ExecutionPolicy Bypass -File $qmProviderScript `
        -Model 'inkling-2-small:cloud'
    $qmProviderExit = $LASTEXITCODE
    if ($qmProviderExit -eq 0) {
        Write-Host '[OK] qm Ollama provider reconciled: Inkling master plus all five cloud models' -ForegroundColor Green
    }
    elseif ($qmProviderExit -eq 2) {
        Write-Host '[WARN] qm provider reconciliation could not be checked; live picker state may still be stale.' -ForegroundColor Yellow
        Write-Host "       Run: .\qm-pacgate\register-ollama-provider.ps1 -Model 'inkling-2-small:cloud'" -ForegroundColor Yellow
    }
    else {
        throw "qm Ollama provider reconciliation failed with exit $qmProviderExit."
    }
}
elseif (-not $qmCoreRunning) {
    Write-Host '[WARN] qm core is not running; skipped live Ollama provider reconciliation.' -ForegroundColor Yellow
    Write-Host "       After qm starts, run: .\qm-pacgate\register-ollama-provider.ps1 -Model 'inkling-2-small:cloud'" -ForegroundColor Yellow
}
else {
    Write-Host '[WARN] qm provider script is missing; live picker state was not reconciled.' -ForegroundColor Yellow
}

# 8. Wait for health
Write-Host "`nWaiting for services to start..." -ForegroundColor Cyan
Start-Sleep -Seconds 10

# 9. Show status
Write-Host "`n=== Status ===" -ForegroundColor Cyan
docker compose -f compose.prod.yaml ps

Write-Host "`n=== Pacgate-ai is running ===" -ForegroundColor Green
Write-Host "Open browser to: http://localhost:8089" -ForegroundColor White
Write-Host "  /          - Landing page" -ForegroundColor Gray
Write-Host "  /api/      - Metadata API (internal)" -ForegroundColor Gray
Write-Host "  /research/  - Legal research (deer-flow)" -ForegroundColor Gray
Write-Host ""
# This block described qm as a manual, separate step. Step 7g now brings it up on
# a first install, so telling the operator to run anything by hand is stale - and
# it was wrong twice over: `qm up` cannot run on Windows (its which() shells out to
# POSIX /bin/sh), and 8182 is the web-ui, not the sign-in front door. Both mistakes
# sent the reader somewhere that does not work. Describe what actually happened
# instead of prescribing steps the installer already took.
Write-Host "QM (co-working workspace):" -ForegroundColor Cyan
if (Test-Path (Join-Path $PSScriptRoot 'qm-pacgate/compose.qm.yaml')) {
    $qmCount = @(Invoke-WithNativeStderr { docker ps --filter 'name=qm-pacgate-' --format '{{.Names}}' 2>$null }).Count
    if ($qmCount -ge $qmExpected) {
        # PRINT THE HOST THAT ACTUALLY WORKS, not a hardcoded localhost.
        #
        # The auth service accepts a sign-in POST only from the ONE origin it derives
        # from QM_PUBLIC_URL; any other Origin is refused with 403
        # {"error":"forbidden","message":"cross-origin request refused"}. This line
        # used to say http://localhost:8181 unconditionally, so on any machine where
        # -Update had written this machine's hostname (which is exactly what the
        # repair above does), the installer told the operator to open a URL that is
        # guaranteed to fail.
        #
        # Measured 2026-11-10 on the live 0.2.34 stack: Origin localhost:8181 -> 403,
        # Origin <hostname>:8181 -> 200. Both directions have now shipped broken - an
        # older release hardcoded localhost and broke remote users; the hostname
        # repair broke local ones. Printing the configured value means the instruction
        # and the working instruction cannot diverge again.
        # 0.1.18 collapsed web-ui/portal/admin/mailpit into `core`, and core IS the
        # front door - sign-in is a PASSWORD form on the same port, not a magic link
        # on a portal. The block below described the retired topology in every line:
        # 8181 as the portal, 8182/8183 as proxied children, and Mailpit on 8025 for
        # magic links. All four are gone, so the operator was told to open a port
        # that answers nothing and to wait for mail that is never sent.
        $qmSignIn = 'http://localhost:8182'
        $qmEnvForUrl = Join-Path $PSScriptRoot 'qm-pacgate/.env'
        if (Test-Path $qmEnvForUrl) {
            $mQm = [regex]::Match((Get-Content $qmEnvForUrl -Raw), '(?m)^\s*QM_PUBLIC_URL\s*=\s*(\S+)')
            if ($mQm.Success) { $qmSignIn = $mQm.Groups[1].Value.Trim().TrimEnd('/') }
        }
        Write-Host "  Running ($qmCount containers). Sign in at $qmSignIn" -ForegroundColor Gray
        Write-Host "  (core is the single front door in 0.1.18 - the old portal/web-ui/admin" -ForegroundColor Gray
        Write-Host "   split is gone, so there is no separate port to open.)" -ForegroundColor Gray
        Write-Host "  Sign-in is a PASSWORD form, not a magic link. Use the admin email and" -ForegroundColor Gray
        Write-Host "  the password set by setup-qm.ps1. No SMTP catcher is deployed." -ForegroundColor Gray
        Write-Host "  Use the SAME host shown above; a different one is refused as" -ForegroundColor Gray
        Write-Host "  cross-origin (403). Change QM_PUBLIC_URL to switch hosts." -ForegroundColor Gray

        # Say where the SANDBOXES live, because their absence from `docker ps` is
        # read as a defect. It is not: a sandbox is created lazily per turn by core
        # (orchestrator/sandboxes.ts -> sandbox.provision) as `qm-sbx-sandbox-<uuid>`,
        # and it carries NO compose-project label - so it never appears in the qm
        # stack's container list and `docker compose ps` can never show it.
        # Reported 2026-11-29 as "the sandbox is missing from the stack"; it was
        # working and simply not where the operator was looking.
        $sbxAll = @(Invoke-WithNativeStderr { docker ps -a --filter 'label=qm.sandbox=1' --format '{{.Names}}' 2>$null })
        $sbxUp = @(Invoke-WithNativeStderr { docker ps --filter 'label=qm.sandbox=1' --format '{{.Names}}' 2>$null })
        if ($sbxAll.Count -eq 0) {
            Write-Host "  Sandboxes: none yet - created on demand at the first exec-tool turn." -ForegroundColor Gray
            Write-Host "    They are NOT part of this stack and never appear in 'docker compose ps'." -ForegroundColor Gray
            Write-Host "    After the first one runs, list them with:" -ForegroundColor Gray
            Write-Host "      docker ps -a --filter label=qm.sandbox=1" -ForegroundColor Gray
        }
        else {
            Write-Host ("  Sandboxes: {0} known, {1} running (label qm.sandbox=1)" -f $sbxAll.Count, $sbxUp.Count) -ForegroundColor Gray
            Write-Host "    Created per turn by core; NOT members of this compose stack." -ForegroundColor Gray
        }
    }
    else {
        Write-Host "  NOT running ($qmCount of $qmExpected containers up). To bring it up:" -ForegroundColor Yellow
        Write-Host "    cd qm-pacgate" -ForegroundColor Gray
        Write-Host "    docker compose -f compose.qm.yaml up -d" -ForegroundColor Gray
        Write-Host "  Do NOT use 'qm up' - it needs a POSIX shell and cannot run here." -ForegroundColor Yellow
    }
}
else {
    Write-Host "  Not staged. Run .\setup-qm.ps1, then:" -ForegroundColor Yellow
    Write-Host "    cd qm-pacgate; docker compose -f compose.qm.yaml up -d" -ForegroundColor Gray
}
Write-Host ""
Write-Host "Manage:" -ForegroundColor Cyan
Write-Host "  docker compose -f compose.prod.yaml logs -f    (view logs)" -ForegroundColor Gray
Write-Host "  docker compose -f compose.prod.yaml down       (stop)" -ForegroundColor Gray
Write-Host "  .\install.ps1 -Update                            (update to new version)" -ForegroundColor Gray

