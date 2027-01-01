# Guard: the published QM wrapper must carry the current tracked Pacgate tools.
[CmdletBinding()]
param(
    [string]$Image = ''
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$dockerfilePath = Join-Path $repo 'deploy\qm-pacgate\sandbox-local\Dockerfile'
$workflowPath = Join-Path $repo '.github\workflows\build-ghcr.yml'
$setupPath = Join-Path $repo 'deploy\client-bundle\setup-qm.ps1'
$pacgateSource = Join-Path $repo 'deploy\qm-pacgate\sandbox\tools\pacgate-qm\pacgate_qm.py'
$firecrawlSource = Join-Path $repo 'deploy\qm-pacgate\sandbox\tools\firecrawl-qm\firecrawl_qm.py'
$script:failed = 0
$script:passed = 0

function Get-PacgateFileSha256 {
    param([Parameter(Mandatory = $true)][string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $fs = New-Object System.IO.FileStream((Resolve-Path -LiteralPath $Path).Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        return ([System.BitConverter]::ToString($sha.ComputeHash($fs)) -replace '-', '').ToLowerInvariant()
    } finally {
        $fs.Dispose()
        $sha.Dispose()
    }
}

function Check([string]$Name, [bool]$Condition, [string]$Detail = '') {
    if ($Condition) {
        $script:passed++
        Write-Host "  [PASS] $Name" -ForegroundColor Green
        return
    }
    $script:failed++
    Write-Host "  [FAIL] $Name" -ForegroundColor Red
    if ($Detail) { Write-Host "         $Detail" -ForegroundColor DarkGray }
}

Write-Host '=== qm sandbox wrapper source parity ===' -ForegroundColor Cyan
$dockerfile = Get-Content -LiteralPath $dockerfilePath -Raw
$workflow = Get-Content -LiteralPath $workflowPath -Raw
$setup = Get-Content -LiteralPath $setupPath -Raw

Check 'wrapper copies the current pacgate-qm launcher' `
    ($dockerfile -match 'COPY sandbox/tools/pacgate-qm/pacgate-qm')
Check 'wrapper copies the current pacgate_qm.py implementation' `
    ($dockerfile -match 'COPY sandbox/tools/pacgate-qm/pacgate_qm\.py')
Check 'wrapper copies the current firecrawl_qm.py implementation' `
    ($dockerfile -match 'COPY sandbox/tools/firecrawl-qm/firecrawl_qm\.py')
Check 'release workflow builds from the qm deployment context' `
    ($workflow -match '(?m)^\s+context: deploy/qm-pacgate\s*$')
Check 'release workflow pushes the verified candidate (not a rebuild)' `
        ($workflow -match '(?m)^\s+docker push "\$\{\{ steps\.ns\.outputs\.prefix \}\}/qm-pacgate-sandbox-local:' -and
         $workflow -notmatch '(?m)^\s+- name: Build & push qm-pacgate-sandbox-local') `
        'Pushing via a fresh build-push-action rebuild could publish a wrapper different from the hash-checked candidate.'
Check 'release workflow loads and verifies the candidate before push' `
    ($workflow -match '(?m)^\s+load: true\s*$' -and
     $workflow -match 'test-qm-sandbox-wrapper\.ps1') `
    'A published wrapper must be hash-checked before it is pushed.'
Check 'local fallback builds the same Dockerfile and context as CI' `
    ($setup -match '-f sandbox-local/Dockerfile' -and $setup -match '-t \$sandboxImage \.')

if ($Image) {
    function Invoke-ImageCommand {
        param([string]$Command)
        $stderrPath = Join-Path ([IO.Path]::GetTempPath()) ("qm-wrapper-" + [guid]::NewGuid().ToString('N') + ".err")
        try {
            $stdout = & docker run --rm --entrypoint /bin/sh $Image -lc $Command 2> $stderrPath
            return @{
                ExitCode = $LASTEXITCODE
                Stdout = ($stdout | Out-String)
                Stderr = (Get-Content -LiteralPath $stderrPath -Raw -ErrorAction SilentlyContinue)
            }
        }
        finally {
            Remove-Item -LiteralPath $stderrPath -Force -ErrorAction SilentlyContinue
        }
    }

    $pacgateHelpRun = Invoke-ImageCommand 'pacgate-qm --help 2>&1'
    $pacgateHelp = $pacgateHelpRun.Stdout + $pacgateHelpRun.Stderr
    Check 'image advertises the current pacgate-qm skills command' `
        ($pacgateHelpRun.ExitCode -eq 0 -and
         $pacgateHelp -match '\bskills\b' -and
         $pacgateHelp -match '\bskill\b')

    $imagePacgateHashRun = Invoke-ImageCommand 'sha256sum /usr/local/bin/pacgate_qm.py'
    $imagePacgateHash = ($imagePacgateHashRun.Stdout.Trim() -split '\s+')[0]
    $sourcePacgateHash = (Get-PacgateFileSha256 -Path $pacgateSource).ToLowerInvariant()
    Check 'image pacgate_qm.py matches tracked source' `
        ($imagePacgateHashRun.ExitCode -eq 0 -and $imagePacgateHash -eq $sourcePacgateHash) `
        "image=$imagePacgateHash source=$sourcePacgateHash"

    $imageFirecrawlHashRun = Invoke-ImageCommand 'sha256sum /usr/local/bin/firecrawl_qm.py'
    $imageFirecrawlHash = ($imageFirecrawlHashRun.Stdout.Trim() -split '\s+')[0]
    $sourceFirecrawlHash = (Get-PacgateFileSha256 -Path $firecrawlSource).ToLowerInvariant()
    Check 'image firecrawl_qm.py matches tracked source' `
        ($imageFirecrawlHashRun.ExitCode -eq 0 -and $imageFirecrawlHash -eq $sourceFirecrawlHash) `
        "image=$imageFirecrawlHash source=$sourceFirecrawlHash"
    $firecrawlVersionRun = Invoke-ImageCommand 'grep -q "api.firecrawl.dev/v2" /usr/local/bin/firecrawl_qm.py'
    Check 'image Firecrawl tool targets v2' `
        ($firecrawlVersionRun.ExitCode -eq 0)
}

Write-Host ''
if ($script:failed -eq 0) {
    Write-Host "RESULT: $($script:passed) passed, 0 failed" -ForegroundColor Green
    exit 0
}
Write-Host "RESULT: $($script:passed) passed, $($script:failed) failed" -ForegroundColor Red
exit 1
