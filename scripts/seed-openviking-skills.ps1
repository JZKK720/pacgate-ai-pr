# Seed the bundled default legal skills into OpenViking.
#
# WHY THIS EXISTS (plan 043, Q3 full legal journey).
#
# The bundled skills under deploy/client-bundle/deer-flow-skills/ are mounted
# read-only into deer-flow's skills root and served as a catalog by pacgate-api
# (GET /api/skills) and pacgate-mcp (pacgate_list_skills / pacgate_read_skill).
# OpenViking keeps its OWN skill store (viking://user/<service>/skills/<name>);
# installing the same bundled skills there lets ov-search recall them in the qm
# and deer-flow memory lanes.
#
# Idempotent: re-installing an existing name replaces SKILL.md and adds files.
# Best-effort by design in the installer, but this script exits non-zero on
# failure so a gate can call it.
#
# Usage:
#   pwsh -File scripts/seed-openviking-skills.ps1
#   pwsh -File scripts/seed-openviking-skills.ps1 -OpenVikingUrl http://localhost:1933
#   pwsh -File scripts/seed-openviking-skills.ps1 -Only baichen-legal-docx,ima-skill

[CmdletBinding()]
param(
    [string]$OpenVikingUrl = 'http://localhost:1933',
    [string]$EnvFile = '',
    [string]$SkillsDir = '',
    [string[]]$Only = @()
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $EnvFile) { $EnvFile = Join-Path $repoRoot 'deploy/client-bundle/.env' }
if (-not $SkillsDir) { $SkillsDir = Join-Path $repoRoot 'deploy/client-bundle/deer-flow-skills' }

if (-not (Test-Path -LiteralPath $EnvFile)) {
    Write-Host "CANNOT CHECK: credentials file not found: $EnvFile" -ForegroundColor Yellow
    exit 2
}
if (-not (Test-Path -LiteralPath $SkillsDir)) {
    Write-Host "FAIL: skills directory not found: $SkillsDir" -ForegroundColor Red
    exit 1
}

$envVars = @{}
foreach ($line in Get-Content -LiteralPath $EnvFile) {
    if ($line -match '^\s*([A-Z0-9_]+)\s*=\s*(.*)$') { $envVars[$Matches[1]] = $Matches[2].Trim() }
}
$svcKey = $envVars['OPENVIKING_SERVICE_KEY']
if (-not $svcKey) { $svcKey = $envVars['OPENVIKING_USER_API_KEY'] }
if (-not $svcKey) {
    Write-Host "CANNOT CHECK: OPENVIKING_SERVICE_KEY / OPENVIKING_USER_API_KEY not in $EnvFile" -ForegroundColor Yellow
    exit 2
}

# Liveness first: a closed port means the stack is not up, not that seeding failed.
try {
    $health = Invoke-RestMethod -Uri "$OpenVikingUrl/health" -TimeoutSec 10
    if (-not ($health.status -eq 'ok' -or $health.healthy -eq $true)) { throw 'not healthy' }
}
catch {
    Write-Host "CANNOT CHECK: OpenViking not reachable at $OpenVikingUrl ($($_.Exception.Message))" -ForegroundColor Yellow
    exit 2
}

$headers = @{ 'X-API-Key' = $svcKey }
$skills = @(Get-ChildItem -LiteralPath $SkillsDir -Directory | Sort-Object Name)
if ($Only.Count -gt 0) { $skills = @($skills | Where-Object { $Only -contains $_.Name }) }
if ($skills.Count -eq 0) {
    Write-Host "FAIL: no skill directories found in $SkillsDir" -ForegroundColor Red
    exit 1
}

# Existing skills: re-seeding an existing name goes through PUT (update) so
# repeated installs are idempotent instead of a 409 conflict.
$existing = @()
try {
    $listResp = Invoke-RestMethod -Uri "$OpenVikingUrl/api/v1/skills" -Headers $headers -TimeoutSec 30
    if ($listResp.result -and $listResp.result.skills) { $existing = @($listResp.result.skills | ForEach-Object { $_.name }) }
}
catch {
    Write-Host "CANNOT CHECK: could not list OpenViking skills: $($_.Exception.Message)" -ForegroundColor Yellow
    exit 2
}

function Invoke-SkillUpload([string]$Path, [string]$FileName) {
    Add-Type -AssemblyName System.Net.Http
    $client = New-Object System.Net.Http.HttpClient
    $client.DefaultRequestHeaders.Add('X-API-Key', $svcKey)
    $content = New-Object System.Net.Http.MultipartFormDataContent
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    $fileContent = New-Object System.Net.Http.ByteArrayContent(, $bytes)
    $fileContent.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse('application/zip')
    $content.Add($fileContent, 'file', $FileName)
    $resp = $client.PostAsync("$OpenVikingUrl/api/v1/resources/temp_upload", $content).Result
    $text = $resp.Content.ReadAsStringAsync().Result
    if (-not $resp.IsSuccessStatusCode) { throw "temp_upload HTTP $([int]$resp.StatusCode): $text" }
    return ($text | ConvertFrom-Json)
}

$failed = 0
foreach ($s in $skills) {
    $skillMd = Join-Path $s.FullName 'SKILL.md'
    if (-not (Test-Path -LiteralPath $skillMd)) {
        Write-Host "  [FAIL] $($s.Name): no SKILL.md" -ForegroundColor Red
        $failed++
        continue
    }
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("ov-skill-{0}-{1}.zip" -f $s.Name, [guid]::NewGuid().ToString('N').Substring(0, 6))
    try {
        Compress-Archive -Path $s.FullName -DestinationPath $tmp -Force
        $uploadJson = Invoke-SkillUpload -Path $tmp -FileName "$($s.Name).zip"
        $tempId = $uploadJson.result.temp_file_id
        if (-not $tempId) { throw "temp_upload returned no temp_file_id" }

        $body = @{ temp_file_id = $tempId; wait = $false } | ConvertTo-Json -Compress
        $isExisting = $existing -contains $s.Name
        $method = if ($isExisting) { 'Put' } else { 'Post' }
        $uri = if ($isExisting) { "$OpenVikingUrl/api/v1/skills/$($s.Name)" } else { "$OpenVikingUrl/api/v1/skills" }

        $installResp = $null
        $lastErr = $null
        for ($attempt = 1; $attempt -le 3; $attempt++) {
            try {
                $installResp = Invoke-RestMethod -Uri $uri -Method $method -Headers $headers -ContentType 'application/json' -Body $body -TimeoutSec 180
                $lastErr = $null
                break
            }
            catch {
                $lastErr = $_
                $code = $null
                try { $code = $_.Exception.Response.StatusCode.value__ } catch { }
                # 409 on POST = installed concurrently; retry on PUT (lock busy is retryable per OpenViking).
                if ($attempt -lt 3) { Start-Sleep -Seconds (1 * $attempt); continue }
                if ($code -eq 409 -and $isExisting) { break }  # already present; accept
            }
        }

        if ($installResp -and $installResp.status -eq 'ok' -and $installResp.result.status -eq 'success') {
            $verb = if ($isExisting) { 'updated' } else { 'installed' }
            Write-Host "  [PASS] $($s.Name) $verb -> $($installResp.result.root_uri) (aux files: $($installResp.result.auxiliary_files))" -ForegroundColor Green
        }
        elseif ($isExisting -and $lastErr) {
            Write-Host "  [WARN] $($s.Name) already installed; update skipped ($($lastErr.Exception.Message))" -ForegroundColor Yellow
        }
        else {
            $detail = if ($installResp) { $installResp | ConvertTo-Json -Depth 4 -Compress } else { "$($lastErr.Exception.Message)" }
            Write-Host "  [FAIL] $($s.Name): $detail" -ForegroundColor Red
            $failed++
        }
    }
    catch {
        Write-Host "  [FAIL] $($s.Name): $($_.Exception.Message)" -ForegroundColor Red
        $failed++
    }
    finally {
        Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
        $existing = @($existing) + @($s.Name)
    }
}

if ($failed -gt 0) {
    Write-Host "RESULT: $failed skill(s) failed to seed into OpenViking." -ForegroundColor Red
    exit 1
}
Write-Host "RESULT: seeded $($skills.Count) bundled skill(s) into OpenViking at $OpenVikingUrl." -ForegroundColor Green
exit 0
