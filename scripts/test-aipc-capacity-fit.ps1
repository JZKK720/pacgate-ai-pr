# Guard: every model the AIPC stack can be asked to run must fit the selected
# capacity policy. Compact installs require full dGPU residency; Aipc32 may use
# explicit system-RAM offload with a documented 8 GB host reserve.
#
# WHY THIS EXISTS (added 2026-10-17, v0.1.31).
#
# `scripts/audit-model-tags.ps1` already answers "is this tag OBTAINABLE?" - it
# catches tags that are not pre-pulled, which fail at runtime with HTTP 404.
# It does NOT answer "is this tag RUNNABLE?", and nothing in the repo did.
#
# The two are different failures. An un-obtainable tag fails loudly and is
# already gated. An un-fittable tag is pulled successfully, appears healthy in
# `ollama list`, and then does one of two quiet things on a 16 GB card:
#
#   - Ollama spills layers to CPU and generation collapses to a few tokens/sec, or
#   - the load evicts whichever model the user's chat was already running on,
#     so the NEXT call pays a full reload and the 420 s stream idle watchdog
#     eventually kills the run ("no astream output").
#
# That second signature is the one this project spent 2026-10-08 to 2026-10-17
# chasing as a "hang". It is a capacity problem, not an Ollama bug.
#
# THE DEV BOX HIDES THIS. The development machine for this project is a
# Ryzen AI MAX+ 395 with a 96 GiB iGPU carve-out, so every over-cap model runs
# there without complaint and the defect is invisible until it reaches a client
# machine. This gate exists specifically so that "works on the dev box" cannot
# be mistaken for "ships correctly".
#
# WHAT IT CHECKS
#   B1  pacgate-api tier targets (PACGATE_MODEL_MAIN/MID/LOW, in BOTH compose
#       files) must fit the selected dGPU-only or mixed budget.
#   B2  every ACTIVE (uncommented) model in the shipped deer-flow `models:` list
#       that is over-cap -> reported, so the exposure is visible.
#   B3  every over-cap tag pre-pulled by ollama-models.txt that NO active config
#       surface references -> reported as pure waste.
#   B4  a tag with no recorded size -> reported as needing review, never guessed.
#
# B2/B3/B4 are WARNINGS by default. B1 fails under -Strict when the selected
# policy cannot hold a tier model. The installer treats B0 separately and stops
# an Aipc32 install rather than silently falling back to cloud.
#
# Exit codes: 0 = fit (or warnings only);  1 = a -Strict assertion failed;
#             2 = cannot check
#
# Usage:  pwsh -File scripts/test-aipc-capacity-fit.ps1
#         pwsh -File scripts/test-aipc-capacity-fit.ps1 -Strict
#         pwsh -File scripts/test-aipc-capacity-fit.ps1 -Strict -Report
#         pwsh -File scripts/test-aipc-capacity-fit.ps1 -Config <generated.yaml> -VramGB 16 -SystemRamGB 32 -AllowMixedResidency

[CmdletBinding()]
param(
    # Treat over-cap ACTIVE roster entries (B2) as failures too. Off by default:
    # which models the shipped roster exposes is a commercial decision, not a
    # measurable fact, and this gate should not make it silently.
    [switch]$Strict,
    # Print the size table being used, so the numbers are never a black box.
    [switch]$Report,
    # The VRAM budget to judge against, in GB. Defaults to the REFERENCE CLIENT class
    # (16 GB RX 7600 XT), because that is what ships. Pass the value for the machine
    # you are actually on when the question is "can THIS host run the roster" - the
    # answer differs: measured 2026-10-05 on a 4 GB Radeon 8060S, every active entry
    # including the 6.6 GB ornith is OVER_CAP, while this gate reported FITS for all
    # of them because it was judging a 16 GB card that was not present.
    [int]$VramGB = 16,
    # Optional source config. The compact tracked config is the default; the
    # installer passes its generated Aipc32 config for profile-specific B0/B2.
    [string]$Config = 'deploy/client-bundle/deer-flow-config.yaml',
    # OS-visible host RAM available to Ollama for mixed residency. Supplying VRAM
    # alone deliberately cannot produce an offload-fit verdict.
    [int]$SystemRamGB = 0,
    # Keep enough host RAM for Windows, Docker, Postgres, and the UI.
    [ValidateRange(0, 1024)]
    [double]$ReservedSystemRamGB = 8,
    # Permit a model whose weight size exceeds dGPU VRAM when the combined,
    # reserved-system-RAM budget can hold it.
    [switch]$AllowMixedResidency
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$bundleRoot = Join-Path $repoRoot 'deploy/client-bundle'
if (-not (Test-Path (Join-Path $bundleRoot 'deer-flow-config.yaml'))) {
    # Extracted client bundle layout: install.ps1, compose files, and model
    # lists live at $repoRoot; the script is under $repoRoot\scripts.
    $bundleRoot = $repoRoot
}

function Resolve-CapacityPath([string]$Path) {
    if ([System.IO.Path]::IsPathRooted($Path)) { return $Path }
    $repoCandidate = Join-Path $repoRoot $Path
    if (Test-Path $repoCandidate) { return $repoCandidate }
    $bundleCandidate = Join-Path $bundleRoot $Path
    if (Test-Path $bundleCandidate) { return $bundleCandidate }
    return (Join-Path $bundleRoot (Split-Path -Leaf $Path))
}

# ---------------------------------------------------------------------------
# The budget.
#
# AIPC 1 & 2 are Ryzen AI HX370 with an RX 7600 XT: 16 GB of DEDICATED VRAM.
# Budget the RAW 16 GB, but tier the result, because "16 GB card" is not
# "16 GB available" - the Windows compositor, the driver, and the KV cache all
# come out of the same pool, and a legal deployment must not be one driver
# update away from spilling to CPU.
# ---------------------------------------------------------------------------
$AipcVramGB   = $VramGB
$OffloadBudgetGB = $AipcVramGB
if ($AllowMixedResidency -and $SystemRamGB -gt 0) {
    $OffloadBudgetGB += [math]::Max(0, $SystemRamGB - $ReservedSystemRamGB)
}

# ---------------------------------------------------------------------------
# Measured on-disk sizes.
#
# PROVENANCE: `ollama list` on the project dev box, 2026-10-17, Ollama 0.40.5.
# These are weight sizes, deliberately NOT `ollama ps` resident sizes: residency
# moves with context and keep-alive, on-disk size does not, and on-disk size is
# what the installer is deciding whether to pull.
#
# A tag absent from this table is reported for review (B4) and never guessed at.
# Add rows as the roster changes; a stale row is harmless, a guessed row is not.
#
# Cloud tags are intentionally listed at 0: they route to ollama.com and carry
# no weight layers on disk, so they consume no local VRAM (verified - they show
# in `ollama list` with size "-" and never appear in `ollama ps`). This is the
# one category where "does it fit" is the wrong question.
# ---------------------------------------------------------------------------
$KnownSizesGB = @{
    'gemma4:12b-it-qat'               = 7.2
    'nomic-embed-text:latest'        = 0.27
    'gemma4:26b-a4b-it-qat'           = 15.0
    'qwen3.8:27b-mtp-q4_K_M'          = 17.0
    'ornith-1.5:35b'                  = 22.0
    'nemotron-3.5-lightning:30b-a3b'  = 25.0
    'nemotron-3.5-bolt:74b-a9b-iq2'   = 24.0
    'ornith-1.5:9b'                   = 6.6
    'glm-ocr:latest'                  = 2.2
    'qwen3.6:35b-a3b-mtp-q4_K_M'      = 22.0
    # Measured 2026-11-04 on the dev box (Ollama 0.40.14), decimal GB from
    # /api/tags, matching the convention of every row above.
    #
    # e4b-q8_0 is the only bolt variant that fits: 9.8 GB. Its sibling e4b-bf16
    # was 16.8 GB - more than the whole card before a single KV page - and has
    # been removed. These two are 7.5B, not the 4B the "e4b" label suggests.
    'nemotron-3.5-bolt:e4b-q8_0'      = 9.8
    'nemotron-3.5-bolt:e4b-bf16'      = 16.8
    # Cloud: no local weights.
    'deepseek-v4.1-flash:1214-cloud' = 0
    'inkling-2-small:cloud'           = 0
    'minimax-m3.1-flash:cloud'        = 0
    'glm-5.4:cloud'                   = 0
    'kimi-k3.2-flash:cloud'           = 0
    'qwen4:35b-a3b'                   = 36.0
    'inkling-2-mini:26b-a5b'          = 19.0
    'deepseek-v4-pro:0813-cloud'      = 0
    'glm-5.3:cloud'                   = 0
    # Retired 2026-12-27 (kept so an older machine's roster still resolves).
    'deepseek-v4.1-flash:1017-cloud' = 0
}

$script:failures = 0
$script:warnings = 0

function Write-Pass([string]$m) { Write-Host "  [PASS] $m" -ForegroundColor Green }
function Write-Warn([string]$m) { Write-Host "  [warn] $m" -ForegroundColor Yellow; $script:warnings++ }
function Write-Fail([string]$m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failures++ }

function Get-FitVerdict([double]$sizeGB) {
    if ($sizeGB -le $AipcVramGB) { return 'FITS_VRAM' }
    if ($AllowMixedResidency -and $sizeGB -le $OffloadBudgetGB) {
        return 'FITS_WITH_OFFLOAD'
    }
    return 'OVER_CAP'
}

# Read the effective default of a compose ${VAR:-default} expression.
# Mirrors test-model-roster-consistency.ps1's reader, kept local so this gate
# has no dependency on that one and can run alone.
function Get-ComposeDefault([string]$path, [string]$var) {
    if (-not (Test-Path $path)) { return $null }
    foreach ($line in [System.IO.File]::ReadAllLines($path)) {
        if ($line -match "^\s*$([regex]::Escape($var))\s*:\s*\`$\{$([regex]::Escape($var)):-([^}]*)\}") {
            return $Matches[1].Trim()
        }
    }
    return $null
}

Write-Host '=== every runnable model fits the selected AIPC capacity policy ==='
if ($AllowMixedResidency) {
    Write-Host ("    budget: {0} GB dGPU + {1} GB RAM - {2} GB reserve = {3} GB mixed budget; full dGPU fit <= {0} GB" -f `
        $AipcVramGB, $SystemRamGB, $ReservedSystemRamGB, $OffloadBudgetGB) -ForegroundColor DarkGray
} else {
    Write-Host "    budget: $AipcVramGB GB dGPU only; mixed residency is disabled" -ForegroundColor DarkGray
}

if ($Report) {
    Write-Host ''
    Write-Host '  size table in use (on-disk decimal GB):' -ForegroundColor DarkGray
    foreach ($kv in ($KnownSizesGB.GetEnumerator() | Sort-Object Value)) {
        $v = Get-FitVerdict $kv.Value
        Write-Host ("    {0,-34} {1,6:N2} GB  {2}" -f $kv.Key, $kv.Value, $v) -ForegroundColor DarkGray
    }
}

# ---------------------------------------------------------------------------
# B1. pacgate-api tier targets. These are UNCONDITIONAL defaults in compose, so
#     an over-cap tier model is a capacity bug on every AIPC that installs.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'B1  pacgate-api tier targets (compose defaults)' -ForegroundColor Cyan

$composeFiles = @(
    'compose.bundle.yaml',
    'compose.prod.yaml'
)
$tierVars = @('PACGATE_MODEL_MAIN', 'PACGATE_MODEL_MID', 'PACGATE_MODEL_LOW')
$b1Checked = 0

foreach ($rel in $composeFiles) {
    $path = Join-Path $bundleRoot $rel
    if (-not (Test-Path $path)) {
        Write-Warn "$rel not found - skipped"
        continue
    }
    foreach ($var in $tierVars) {
        $tag = Get-ComposeDefault $path $var
        if (-not $tag) { Write-Warn "$rel : $var has no ${...:-default} form - review by hand"; continue }
        $b1Checked++
        $label = "$rel : $var"
        if (-not $KnownSizesGB.ContainsKey($tag)) {
            Write-Warn "$label -> $tag : size unknown, add it to the table in this script"
            continue
        }
        $gb = [double]$KnownSizesGB[$tag]
        $verdict = Get-FitVerdict $gb
        $msg = "$label -> $tag ($('{0:N1}' -f $gb) GB) : $verdict"
        if ($verdict -eq 'OVER_CAP') {
            if ($Strict) { Write-Fail "$msg - this model cannot run on a $AipcVramGB GB card" }
            else { Write-Warn "$msg - exceeds the selected dGPU + RAM budget" }
        } elseif ($verdict -eq 'FITS_WITH_OFFLOAD') {
            Write-Warn "$msg - requires partial system-RAM offload"
        } else {
            Write-Pass $msg
        }
    }
}
if ($b1Checked -eq 0) { Write-Warn 'no tier defaults were read - cannot check B1' }

# ---------------------------------------------------------------------------
# B2. The shipped deer-flow roster: which ACTIVE entries are over-cap.
#
#     Line-oriented and PS 5.1 safe on purpose (the AIPCs have no
#     ConvertFrom-Yaml), matching test-auxiliary-model-pins.ps1. It reads the
#     `models:` block only, and distinguishes an active entry from a commented
#     one, because a commented entry costs nothing - that is the whole point of
#     commenting it out.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'B2  active deer-flow roster entries' -ForegroundColor Cyan

$clientConfig = Resolve-CapacityPath $Config
$activeModels = @()   # @{ name=..; tag=.. }
$commentedModels = @()

if (Test-Path $clientConfig) {
    $lines = [System.IO.File]::ReadAllLines($clientConfig)
    $inModels = $false
    $currentName = $null
    $currentCommented = $false

    foreach ($line in $lines) {
        if ($line -match '^models:\s*$') { $inModels = $true; continue }
        # Any other top-level key ends the block.
        if ($inModels -and $line -match '^[A-Za-z_][A-Za-z0-9_]*:') { break }
        if (-not $inModels) { continue }

        # `  - name: x`   (active)   |   `  # - name: x`  (commented)
        if ($line -match '^\s*-\s+name:\s*(\S+)\s*$') {
            $currentName = $Matches[1]; $currentCommented = $false; continue
        }
        if ($line -match '^\s*#\s*-\s*name:\s*(\S+)\s*$') {
            $currentName = $Matches[1]; $currentCommented = $true; continue
        }
        # `    model: tag`  or  `    # model: tag`
        if ($currentName -and $line -match '^\s*model:\s*(\S+)\s*$') {
            $activeModels += [pscustomobject]@{ Name = $currentName; Tag = $Matches[1] }
            $currentName = $null; continue
        }
        if ($currentName -and $line -match '^\s*#\s*model:\s*(\S+)\s*$') {
            $commentedModels += [pscustomobject]@{ Name = $currentName; Tag = $Matches[1] }
            $currentName = $null; continue
        }
    }
}

# Tags reachable from an ACTIVE roster entry or a tier default: these define
# "referenced" for B3.
$referenced = @{}
foreach ($m in $activeModels) { $referenced[$m.Tag] = $true }
foreach ($rel in $composeFiles) {
    foreach ($var in $tierVars) {
        $t = Get-ComposeDefault (Join-Path $bundleRoot $rel) $var
        if ($t) { $referenced[$t] = $true }
    }
}

if ($activeModels.Count -eq 0) {
    Write-Warn 'no active model entries parsed - cannot check B2'
} else {
    Write-Host "    $($activeModels.Count) active, $($commentedModels.Count) commented out" -ForegroundColor DarkGray
    $overCapActive = 0
    foreach ($m in $activeModels) {
        $tag = $m.Tag
        if (-not $KnownSizesGB.ContainsKey($tag)) {
            Write-Warn "$($m.Name) -> $tag : size unknown, add it to the table in this script"
            continue
        }
        $gb = [double]$KnownSizesGB[$tag]
        $verdict = Get-FitVerdict $gb
        if ($verdict -eq 'OVER_CAP') {
            $overCapActive++
            $msg = "$($m.Name) -> $tag ($('{0:N1}' -f $gb) GB) : OVER_CAP"
            if ($Strict) { Write-Fail $msg } else { Write-Warn "$msg - cannot fit the selected capacity budget" }
        } elseif ($verdict -eq 'FITS_WITH_OFFLOAD') {
            Write-Warn "$($m.Name) -> $tag ($('{0:N1}' -f $gb) GB) : FITS_WITH_OFFLOAD - mixed RAM/dGPU residency required"
        } else {
            Write-Pass "$($m.Name) -> $tag ($('{0:N1}' -f $gb) GB) : FITS_VRAM"
        }
    }
    if ($overCapActive -gt 0) {
        Write-Host ''
        Write-Host "    NOTE: $overCapActive active entr(y/ies) are over-cap. These run fine on the" -ForegroundColor DarkGray
        Write-Host '          96 GiB dev box, which is exactly why they survived review. Whether the' -ForegroundColor DarkGray
        Write-Host '          SHIPPED roster should expose them on a 16 GB client is a product call -' -ForegroundColor DarkGray
        Write-Host '          comment the entry out (the commented ones above cost nothing) or accept' -ForegroundColor DarkGray
        Write-Host '          CPU spill. This gate deliberately does not decide that for you.' -ForegroundColor DarkGray
    }
}

# ---------------------------------------------------------------------------
# B0. The DEFAULT model must fit the host.
#
# B2 below reports over-cap ACTIVE roster entries, and that is the right severity
# for an OPTIONAL entry: a client simply will not pick a model that cannot load.
# `models[0]` is different in kind. It is the default the picker opens on and the
# model a new session starts with, and nothing about it is conditional - so an
# over-cap `models[0]` is not a roster preference, it is a stack that cannot
# answer its first question.
#
# WHY THIS IS NOT HYPOTHETICAL. On 2026-10-05 this box (4 GB Radeon 8060S iGPU)
# ran a stack whose `models[0]` was nemotron-3.5-bolt:e4b-q8_0 at 9.8 GB. Nothing
# failed at install: `ollama pull` succeeded, `ollama list` showed the model,
# `ollama ps` was never consulted, and the install printed [OK] throughout. The
# failure surfaced three stages later as a failed agent run. The shipped config
# hardcodes that default and does not read PACGATE_MODEL_*, so `.env` cannot
# retarget it either.
#
# The gate does not decide the commercial question (see deploy/AIPC-0.2.37-E2E-
# VERIFICATION.md 7.1). It makes the exposure VISIBLE on the host in front of you,
# which is what was missing: the pre-existing report judged the 16 GB REFERENCE
# card while running on a 4 GB machine, so it said FITS about hardware that was
# not there.
#
# Exit 2 (cannot check), never 1: choosing the default is a product decision, and
# a gate that blocks the suite on a commercial question teaches people to ignore
# the suite. The installer is where this becomes a stop - see install.ps1's
# Confirm-ModelCapacityGate.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'B0  default model (models[0]) fits THIS host' -ForegroundColor Cyan

$defaultTag = if ($activeModels.Count -gt 0) { $activeModels[0].Tag } else { '' }
$defaultOverCap = $false

if (-not $defaultTag) {
    Write-Warn 'no active models[0] parsed - cannot check B0'
}
elseif (-not $KnownSizesGB.ContainsKey($defaultTag)) {
    Write-Warn "models[0] -> $defaultTag : size unknown, add it to the table in this script"
}
else {
    $defaultGB = [double]$KnownSizesGB[$defaultTag]
    $defaultVerdict = Get-FitVerdict $defaultGB
    if ($defaultVerdict -ne 'OVER_CAP') {
        if ($defaultVerdict -eq 'FITS_WITH_OFFLOAD') {
            Write-Pass "models[0] -> $defaultTag ($('{0:N1}' -f $defaultGB) GB) : FITS_WITH_OFFLOAD on $AipcVramGB GB dGPU + $SystemRamGB GB RAM"
        } else {
            Write-Pass "models[0] -> $defaultTag ($('{0:N1}' -f $defaultGB) GB) : FITS_VRAM on $AipcVramGB GB dGPU"
        }
    }
    else {
        $defaultOverCap = $true
        $alt = @($KnownSizesGB.GetEnumerator() |
            Where-Object { $_.Key -ne $defaultTag -and $_.Value -gt 0 -and (Get-FitVerdict ([double]$_.Value)) -ne 'OVER_CAP' } |
            Sort-Object Value -Descending | Select-Object -First 3 | ForEach-Object { $_.Key })
        Write-Warn ("models[0] -> {0} ({1:N1} GB) : OVER_CAP on the selected {2} GB dGPU / {3} GB RAM budget - the stack will install and then fail on its first agent run" -f `
            $defaultTag, $defaultGB, $AipcVramGB, $SystemRamGB)
        Write-Host ("         a default that cannot load. Fitting alternatives: {0}" -f `
            $(if ($alt.Count) { $alt -join ', ' } else { 'none in this table - no local tag fits, so the client must choose a :cloud entry deliberately' })) -ForegroundColor Yellow
        Write-Host '         fix: scripts/regen-local-model-override.py --promote <entry>   (machine-local, tracked config untouched)' -ForegroundColor Gray
    }
}

# ---------------------------------------------------------------------------
# B3. Pre-pull waste: over-cap tags ollama-models.txt pulls that nothing
#     references. install.ps1 pulls EVERY uncommented line unconditionally, so
#     these are tens of GB of guaranteed-unused download per client machine.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'B3  pre-pull list: over-cap tags nothing references' -ForegroundColor Cyan

$prePull = Join-Path $bundleRoot 'ollama-models.txt'
if (-not (Test-Path $prePull)) {
    Write-Warn 'ollama-models.txt not found - cannot check B3'
} else {
    $wasteGB = 0.0
    $wasteCount = 0
    $seenPrePull = @{}
    foreach ($line in [System.IO.File]::ReadAllLines($prePull)) {
        if ($line -match '^\s*#' -or $line -match '^\s*$') { continue }
        $tag = $line.Trim()
        # De-duplicate: ollama-models.txt currently lists qwen3.8 twice (once in
        # the tier block, once in the picker-options block). Pulling twice is
        # harmless, but counting it twice would overstate the waste figure.
        if ($seenPrePull.ContainsKey($tag)) { continue }
        $seenPrePull[$tag] = $true
        if (-not $KnownSizesGB.ContainsKey($tag)) {
            Write-Warn "pre-pull $tag : size unknown, add it to the table in this script"
            continue
        }
        $gb = [double]$KnownSizesGB[$tag]
        if ((Get-FitVerdict $gb) -ne 'OVER_CAP') { continue }
        if ($referenced.ContainsKey($tag)) {
            Write-Warn "pre-pull $tag ($('{0:N1}' -f $gb) GB) : over-cap but referenced by an active surface - decide the roster first"
        } else {
            $wasteCount++
            $wasteGB += $gb
            Write-Warn "pre-pull $tag ($('{0:N1}' -f $gb) GB) : over-cap AND unreferenced - $('{0:N1}' -f $gb) GB of guaranteed-unused download"
        }
    }
    if ($wasteCount -eq 0) {
        Write-Pass 'no over-cap unreferenced tags in the pre-pull list'
    } else {
        Write-Host "    => $wasteCount tag(s), $('{0:N1}' -f $wasteGB) GB per client machine." -ForegroundColor DarkGray
    }
}

# ---------------------------------------------------------------------------
# B4. Commented-out roster entries are NOT waste - they document intent. But an
#     over-cap COMMENTED entry whose tag is still pre-pulled is the worst of
#     both: paid for, never usable.
# ---------------------------------------------------------------------------
if ($commentedModels.Count -gt 0) {
    Write-Host ''
    Write-Host 'B4  commented roster entries still being pre-pulled' -ForegroundColor Cyan
    $b4 = 0
    foreach ($m in $commentedModels) {
        if ($referenced.ContainsKey($m.Tag)) { continue }
        $pulled = $false
        if (Test-Path $prePull) {
            foreach ($line in [System.IO.File]::ReadAllLines($prePull)) {
                if ($line.Trim() -eq $m.Tag -and $line -notmatch '^\s*#') { $pulled = $true; break }
            }
        }
        if ($pulled) {
            $b4++
            $gb = if ($KnownSizesGB.ContainsKey($m.Tag)) { [double]$KnownSizesGB[$m.Tag] } else { 0 }
            Write-Warn "commented-out $($m.Name) -> $($m.Tag) ($('{0:N1}' -f $gb) GB) is still pre-pulled but no longer selectable"
        }
    }
    if ($b4 -eq 0) { Write-Pass 'no orphaned commented-and-pulled entries' }
}

# ---------------------------------------------------------------------------
Write-Host ''

# ---------------------------------------------------------------------------
# The SHIPPING OpenViking extractor must fit the reference client card (16 GB).
#
# It is deliberately NOT evaluated against a caller-supplied smaller budget.
# install.ps1 runs this script at the host's real VRAM to decide whether to STOP, and it
# parses the models[0] OVER_CAP line. A second, unrelated FAIL at a tiny synthetic budget
# (4 GB in test-model-default-capacity) made the script exit 1 before B0 could report, so
# the installer printed "install is continuing" where the gate expected a stop. Measured
# 2026-11-28. The shipping check is about the BUNDLE, so it rides the reference card.
#
# WHY (2026-11-25): the extraction model is pinned in ov.conf.template -> vlm.model,
# which is neither a tier roster entry nor a compose default, so nothing guarded
# it. A change to the 24 GB 74B shipped as the default and would not load on an
# HX370/HX470 AIPC (16 GB card). The failure is SILENT: extraction still reports
# memory operations while writing none, so long-term memory stops growing while
# the stack looks healthy.
#
# This checks the TEMPLATE only - i.e. what every client installs. An operator who
# deliberately opts up on a big-memory machine sets OPENVIKING_VLM_MODEL in .env,
# which install.ps1 applies at render time and which this check intentionally
# ignores: the question here is "what does the bundle ship", not "what is this dev
# box running".
$ovTplPath = Join-Path $bundleRoot 'openviking/ov.conf.template'
if ($AipcVramGB -lt 16) {
    Write-Host "  [ .. ] shipping Ov extractor checked against the 16 GB reference card, not this $AipcVramGB GB probe" -ForegroundColor DarkGray
} elseif (-not (Test-Path $ovTplPath)) {
    Write-Warn 'ov.conf.template not found - shipping extractor unchecked'
} else {
    $ovTpl = Get-Content -LiteralPath $ovTplPath -Raw
    $vm = [regex]::Match($ovTpl, '"vlm"\s*:\s*\{[^}]*?"model"\s*:\s*"([^"]+)"', [System.Text.RegularExpressions.RegexOptions]::Singleline)
    if (-not $vm.Success) {
        Write-Warn 'could not read vlm.model from ov.conf.template - shipping extractor unchecked'
    } else {
        $vlmTag = $vm.Groups[1].Value
        if (-not $KnownSizesGB.ContainsKey($vlmTag)) {
            Write-Warn "shipping extractor '$vlmTag' is not in the size table - add its decimal GB to judge fit"
        } else {
            $vlmGB   = [double]$KnownSizesGB[$vlmTag]
            $embedGB = if ($KnownSizesGB.ContainsKey('nomic-embed-text:latest')) { [double]$KnownSizesGB['nomic-embed-text:latest'] } else { 0 }
            if (($vlmGB + $embedGB) -gt $AipcVramGB) {
                Write-Fail ("shipping Ov extractor '{0}' is {1} GB; with the {2} GB embedder it exceeds the {3} GB AIPC card. Extraction fails SILENTLY there - it reports operations but writes no memory. Keep the template at or below the card budget and let a big-memory box opt up via OPENVIKING_VLM_MODEL." -f $vlmTag, $vlmGB, $embedGB, $AipcVramGB)
            } else {
                Write-Pass ("shipping Ov extractor '{0}' is {1} GB and fits the {2} GB AIPC card" -f $vlmTag, $vlmGB, $AipcVramGB)
            }
        }
    }
}

if ($script:failures -gt 0) {
    Write-Host "FAIL: $($script:failures) model(s) in an unconditional path exceed the $AipcVramGB GB AIPC budget." -ForegroundColor Red
    Write-Host '  A model that does not fit does not fail loudly - it spills to CPU or evicts' -ForegroundColor DarkGray
    Write-Host '  the chat model, and the resulting stall looks like an Ollama bug. Fix the' -ForegroundColor DarkGray
    Write-Host '  tier default (compose ${VAR:-default}) or the roster entry, then re-run.' -ForegroundColor DarkGray
    exit 1
}

Write-Host "RESULT: no unconditional over-cap model. ($($script:warnings) warning(s) for review)" -ForegroundColor Green
if ($script:warnings -gt 0 -and -not $Strict) {
    Write-Host '  This script is registered NON-BLOCKING on purpose: the warnings are real' -ForegroundColor DarkGray
    Write-Host '  capacity exposures, but which models the shipped roster offers is a product' -ForegroundColor DarkGray
    Write-Host '  decision. Run with -Strict once that decision is made.' -ForegroundColor DarkGray
}
if ($defaultOverCap) {
    Write-Host ''
    Write-Host '  B0 is the one exposure a client cannot work around: models[0] is the default,' -ForegroundColor Yellow
    Write-Host '  not a choice. install.ps1 refuses to finish on this host unless the operator' -ForegroundColor Yellow
    Write-Host '  passes -AllowCloudDefault - so the failure is a decision, not a 3-stages-later' -ForegroundColor Yellow
    Write-Host '  agent crash.' -ForegroundColor Yellow
}
exit 0
