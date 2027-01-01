# Collects a non-secret machine-readable attestation for a Pacgate AIPC release.
#
# WHY THIS EXISTS (Plan 045 Tasks 10-12, 2027-01-01)
#
# Two remote client AIPCs have no inbound SSH/WinRM, so verification evidence
# comes from local agents running on each AIPC and reporting back. Prose
# summaries ("all green", "updated to 0.3.32") cannot distinguish:
#   - a clean checkout of the release commit from a dirty/diverged tree whose
#     `install.ps1 -Update` skipped `git pull` and pulled images from an old
#     compose.prod.yaml (staying on 0.3.31 while bind-mounted files changed);
#   - a real OpenViking Nemotron VLM config from an un-restarted OpenViking still
#     using qwen4:35b-a3b;
#   - a delivered document from HTTP 200 without generate_docx succeeding.
#
# This script records RAW values (never secret values: env values matching
# KEY/TOKEN/PASSWORD/SECRET are NEVER emitted, only file hashes and non-secret
# model tags) and runs the real acceptance gates. Exit 0 ONLY when every gate
# passes AND expected-version / expected-sha / ov-vlm checks hold.
#
# Usage (run from the repo checkout root on the AIPC):
#   pwsh -NoProfile -File scripts/collect-client-attestation.ps1 `
#       -ExpectedVersion 0.3.32 -ExpectedSha <release commit SHA> `
#       -ExpectedDeerFlowYamlSha256 <sha256> -OutFile C:\pacgate-evidence\aipc1.json
#
# Pass -SkipGenerative ONLY for a fast pre-check; final acceptance must run WITH
# generative gates (the default).

[CmdletBinding()]
param(
    [string]$ExpectedVersion = '',
    [string]$ExpectedSha = '',
    [string]$ExpectedDeerFlowYamlSha256 = '',
    [string]$ExpectedOpenVikingVlm = 'nemotron-3.5-bolt:e4b-q8_0',
    [string]$OutFile = '',
    [string]$RepoRoot = '',
    [switch]$SkipGenerative
)

$ErrorActionPreference = 'Continue'
if (-not $RepoRoot) { $RepoRoot = Split-Path -Parent $PSScriptRoot }
$repoRoot = (Resolve-Path $RepoRoot).Path
$bundleDir = Join-Path $repoRoot 'deploy\client-bundle'
$report = [ordered]@{
    collected_at       = (Get-Date).ToUniversalTime().ToString('o')
    computer_name      = $env:COMPUTERNAME
    expected_version   = $ExpectedVersion
    expected_sha       = $ExpectedSha
    git                = [ordered]@{}
    versions           = [ordered]@{}
    images             = @()
    model_config       = [ordered]@{}
    config_hashes      = [ordered]@{}
    gates              = [ordered]@{}
    pass               = $false
}
$failures = [System.Collections.Generic.List[string]]::new()

function Sha256-Text([string]$Text) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        return ([BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($Text))) -replace '-', '').ToLowerInvariant()
    } finally { $sha.Dispose() }
}

function Sha256-File([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $fs = [IO.File]::OpenRead((Resolve-Path -LiteralPath $Path))
    try {
        return ([BitConverter]::ToString($sha.ComputeHash($fs)) -replace '-', '').ToLowerInvariant()
    } finally { $fs.Dispose(); $sha.Dispose() }
}

# ── 1. Git identity ───────────────────────────────────────────────────────
Push-Location $repoRoot
try {
$report.git['head'] = (git rev-parse HEAD 2>$null | Out-String).Trim()
$report.git['branch'] = (git rev-parse --abbrev-ref HEAD 2>$null | Out-String).Trim()
$report.git['dirty_tracked'] = @(git status --porcelain --untracked-files=no 2>$null | Where-Object { $_ })
$report.git['origin_main'] = (git rev-parse origin/main 2>$null | Out-String).Trim()
if ($ExpectedSha) {
    # Allow the exact release commit (tag checkout) OR a clean fast-forward
    # origin/main descendant that only added non-image scripts (e.g. this
    # collector). Compose pins and /version checks below independently verify
    # images were built from the release commit and carry $ExpectedVersion.
    $anc = $false
    if ($report.git['head'] -eq $ExpectedSha) { $anc = $true }
    else {
        git cat-file -e "$ExpectedSha^{commit}" 2>$null
        if ($LASTEXITCODE -eq 0) {
            git merge-base --is-ancestor $ExpectedSha HEAD 2>$null
            if ($LASTEXITCODE -eq 0) { $anc = $true }
        }
    }
    if (-not $anc) {
        $failures.Add("git HEAD $($report.git['head']) neither equals nor descends from release commit $ExpectedSha")
    }
}
if ($report.git['dirty_tracked'].Count -gt 0) {
    $failures.Add("tracked files are locally modified (install.ps1 -Update skips repo refresh on dirty trees): $($report.git['dirty_tracked'] -join '; ')")
}
} finally { Pop-Location }

# ── 2. Running versions and image digests ─────────────────────────────────
try {
    $ver = Invoke-RestMethod -Uri 'http://localhost:8089/version' -TimeoutSec 20
    $report.versions['pacgate_version'] = [string]$ver.version
    $report.versions['pacgate_revision'] = [string]$ver.revision
    if ($ExpectedVersion -and $report.versions['pacgate_version'] -ne $ExpectedVersion) {
        $failures.Add("/version reports $($report.versions['pacgate_version']), expected $ExpectedVersion (repo/compose pins did not update)")
    }
    if ($ExpectedSha -and $report.versions['pacgate_revision'] -ne $ExpectedSha) {
        $failures.Add("/version revision $($report.versions['pacgate_revision']) != release commit $ExpectedSha")
    }
} catch {
    $failures.Add("GET http://localhost:8089/version failed: $($_.Exception.Message)")
}

$imgLines = & docker ps --format '{{.Names}}|{{.Image}}|{{.ImageID}}' 2>$null
foreach ($l in @($imgLines)) {
    $p = $l -split '\|'
    if ($p.Count -ge 3 -and $p[0] -in @('pacgate-api', 'pacgate-mcp', 'ocr-service', 'laya', 'deer-flow', 'deer-flow-frontend', 'openviking', 'qm-pacgate-core')) {
        $report.images += [ordered]@{ name = $p[0]; image = $p[1]; image_id = $p[2] }
        if ($ExpectedVersion -and $p[0] -ne 'qm-pacgate-core' -and $p[1] -match '^ghcr\.io/jzkk720/') {
            $failures.Add("container $($p[0]) runs image $($p[1]), expected tag :$ExpectedVersion")
        }
    }
}
$report.versions['laya_running'] = [bool](@($report.images | Where-Object { $_.name -eq 'laya' }).Count -gt 0)

# ── 3. Model + rendered config parity ─────────────────────────────────────
$dfYaml = Join-Path $bundleDir 'deer-flow-config.aipc-32g.yaml'
if (-not (Test-Path $dfYaml)) { $dfYaml = Join-Path $bundleDir 'deer-flow-config.yaml' }
$dfHash = Sha256-File $dfYaml
$report.config_hashes['deer_flow_yaml_file'] = [IO.Path]::GetFileName($dfYaml)
$report.config_hashes['deer_flow_yaml_sha256'] = $dfHash
if ($ExpectedDeerFlowYamlSha256 -and $dfHash -ne $ExpectedDeerFlowYamlSha256.ToLowerInvariant()) {
    $failures.Add("DeerFlow YAML sha256 $dfHash != expected $ExpectedDeerFlowYamlSha256")
}

$ovConfPath = Join-Path $bundleDir 'openviking\ov.conf'
$ovVlmFile = $null
if (Test-Path $ovConfPath) {
    try { $ovVlmFile = (Get-Content $ovConfPath -Raw -Encoding UTF8 | ConvertFrom-Json).vlm.model } catch { }
}
$report.model_config['ov_conf_file_vlm'] = $ovVlmFile
$ovVlmLive = (docker exec openviking python -c "import json; print(json.load(open('/app/.openviking/ov.conf'))['vlm']['model'])" 2>$null | Out-String).Trim()
if (-not $ovVlmLive) { $ovVlmLive = $null }
$report.model_config['ov_conf_container_vlm'] = $ovVlmLive
$ovVlmEnv = $null
$envText = Get-Content (Join-Path $bundleDir '.env') -Encoding UTF8 -ErrorAction SilentlyContinue
foreach ($line in @($envText)) {
    if ($line -match '^\s*OPENVIKING_VLM_MODEL\s*=\s*(.+)$') { $ovVlmEnv = $Matches[1].Trim() }
    if ($line -match '^\s*PACGATE_MODEL_MAIN\s*=\s*(.+)$') { $report.model_config['env_main_tag'] = $Matches[1].Trim() }
    if ($line -match '^\s*DEER_FLOW_CONFIG_FILE\s*=\s*(.+)$') { $report.model_config['env_deer_flow_config_file'] = $Matches[1].Trim() }
}
$report.model_config['env_ov_vlm'] = $ovVlmEnv
if ($ExpectedOpenVikingVlm) {
    if ($ovVlmEnv -ne $ExpectedOpenVikingVlm) {
        $failures.Add(".env OPENVIKING_VLM_MODEL is '$ovVlmEnv', expected '$ExpectedOpenVikingVlm'")
    }
    if ($ovVlmFile -ne $ExpectedOpenVikingVlm) {
        $failures.Add("openviking/ov.conf vlm.model is '$ovVlmFile', expected '$ExpectedOpenVikingVlm'")
    }
    if ($ovVlmLive -ne $ExpectedOpenVikingVlm) {
        $failures.Add("container /app/.openviking/ov.conf vlm.model is '$ovVlmLive', expected '$ExpectedOpenVikingVlm' (openviking not restarted or mount stale)")
    }
}

# Hash of deer-flow YAML + OpenViking vlm/embedding block, for cross-AIPC comparison
$dfRaw = if (Test-Path $dfYaml) { [IO.File]::ReadAllText((Resolve-Path $dfYaml)) } else { '' }
$report.config_hashes['deer_flow_yaml_sha256'] = Sha256-Text ($dfRaw -replace "`r`n", "`n")

# ── 4. Acceptance gates ───────────────────────────────────────────────────
$gates = @(
    @{ name = 'qm_currentness'; script = 'scripts\test-qm-currentness.ps1'; args = @('-RequireManifest') }
    @{ name = 'qm_local_windows'; script = 'scripts\test-qm-local-windows.ps1'; args = @() }
    @{ name = 'qm_sandbox_live'; script = 'scripts\test-qm-sandbox-live.ps1'; args = @() }
    @{ name = 'lane_connectivity'; script = 'scripts\test-lane-connectivity.ps1'; args = @() }
    @{ name = 'connector_registry'; script = 'scripts\test-connector-registry.ps1'; args = @() }
    @{ name = 'credential_audit'; script = 'scripts\audit-e2e-credentials.ps1'; args = @() }
    @{ name = 'agent_mcp_soak'; script = 'scripts\test-agent-mcp-e2e-soak.ps1'; args = @('-Attempts', '3') }
    @{ name = 'legal_journey'; script = 'scripts\test-legal-journey.ps1'; args = @('-RequireAllLanes') }
)
if (-not $SkipGenerative) {
    $gates += @{ name = 'docgen_e2e_soak8'; script = 'scripts\test-document-generation-e2e.ps1'; args = @('-FailureRateRuns', '8', '-MaxFailures', '0') }
}

$launcher = if (Get-Command pwsh -ErrorAction SilentlyContinue) { 'pwsh' } else { 'powershell' }
foreach ($g in $gates) {
    $p = Join-Path $repoRoot $g.script
    if (-not (Test-Path $p)) {
        $report.gates[$g.name] = [ordered]@{ exit_code = 99; summary = 'script missing from checkout' }
        $failures.Add("gate script missing: $($g.script)")
        continue
    }
    Push-Location $repoRoot
    try {
        $out = & $launcher -NoProfile -ExecutionPolicy Bypass -File $p @($g.args) 2>&1 | Out-String
        $code = $LASTEXITCODE
    } finally { Pop-Location }
    $tail = @($out -split "`r?`n" | Where-Object { $_.Trim() } | Select-Object -Last 3) -join ' | '
    $report.gates[$g.name] = [ordered]@{ exit_code = $code; summary = $tail }
    if ($code -ne 0) { $failures.Add("gate $($g.name) failed with exit ${code}: $tail") }
}

$report['failures'] = @($failures)
$report.pass = ($failures.Count -eq 0)
$json = $report | ConvertTo-Json -Depth 8
if ($OutFile) {
    $dir = Split-Path -Parent $OutFile
    if ($dir -and -not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    [IO.File]::WriteAllText($OutFile, $json, (New-Object Text.UTF8Encoding($false)))
    Write-Host "Attestation written to $OutFile" -ForegroundColor Cyan
}
Write-Host $json
if ($report.pass) { exit 0 }
exit 1
