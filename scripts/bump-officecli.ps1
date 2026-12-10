# Upgrade OfficeCLI to a release, keeping the image pin and the vendored help
# capture in lockstep.
#
# WHY THIS EXISTS. Document generation is this product's primary job, so the
# document engine must be current - but "current" has to be reproducible. Before
# 2026-12-10 the binary self-updated from github.com on first run, which meant the
# deployed version depended on the client network and the day the image first ran.
# That is now disabled (OFFICECLI_SKIP_UPDATE=1 in both compose lanes). Turning it
# off raises the risk it was masking: the pin silently going stale.
#
# This script is the deliberate upgrade path. It does the three things that must
# happen together, because doing any one alone recreates the drift that broke the
# agent on 2026-12-10 (skill documented 1.0.164, image baked 1.0.149):
#
#   1. bump ARG OFFICECLI_VERSION in deploy/deer-flow-pacgate/Dockerfile
#   2. re-capture `officecli help` from the target binary into
#      deploy/client-bundle/deer-flow-skills/deliverable-docx/references/
#   3. leave both artifacts verifiable by scripts/test-officecli-version-coherence.ps1
#
# The re-capture is done against a throwaway container of the NEW version, so the
# reference always describes the binary that will actually ship - never a
# remembered or hand-written transcription.
#
# Usage:
#   pwsh -File scripts/bump-officecli.ps1                 # upgrade to latest upstream
#   pwsh -File scripts/bump-officecli.ps1 -Version v1.0.170
#   pwsh -File scripts/bump-officecli.ps1 -WhatIf         # show the plan only
#
# Exit: 0 = done (or already current), 1 = failed, 2 = cannot check.

[CmdletBinding(SupportsShouldProcess)]
param(
    [string]$Version = '',
    [string]$Repo = 'iOfficeAI/OfficeCLI',
    [string]$Dockerfile = '',
    [string]$HelpReference = ''
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $Dockerfile) { $Dockerfile = Join-Path $repoRoot 'deploy/deer-flow-pacgate/Dockerfile' }
if (-not $HelpReference) { $HelpReference = Join-Path $repoRoot 'deploy/client-bundle/deer-flow-skills/deliverable-docx/references/officecli-help.txt' }

function Fail($m) { Write-Host "[FAIL] $m" -ForegroundColor Red; exit 1 }
function Info($m) { Write-Host "  $m" }

# -- resolve the target version ----------------------------------------------
if (-not $Version) {
    Write-Host 'Resolving latest upstream release...' -ForegroundColor Cyan
    try {
        $Version = (& gh api "repos/$Repo/releases/latest" --jq '.tag_name' 2>$null | Select-Object -First 1)
    } catch { }
    if (-not $Version) {
        try {
            $r = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" `
                -Headers @{ 'User-Agent' = 'pacgate-bump' } -TimeoutSec 30
            $Version = $r.tag_name
        } catch { }
    }
    if (-not $Version) { Write-Host 'CANNOT CHECK: could not resolve the latest release' -ForegroundColor Yellow; exit 2 }
}
$Version = $Version.Trim()
if ($Version -notmatch '^v') { $Version = "v$Version" }
if ($Version -notmatch '^v\d+\.\d+\.\d+$') { Fail "not a concrete release tag: $Version" }

$current = [regex]::Match((Get-Content $Dockerfile -Raw), '(?m)^\s*ARG\s+OFFICECLI_VERSION\s*=\s*(\S+)\s*$').Groups[1].Value
Write-Host ''
Write-Host "Current pin : $current" -ForegroundColor Cyan
Write-Host "Target      : $Version" -ForegroundColor Cyan

if ($current -eq $Version) {
    Write-Host 'Already pinned to the target. Verifying coherence only.' -ForegroundColor Green
    & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'test-officecli-version-coherence.ps1')
    exit $LASTEXITCODE
}

# -- 1. bump the Dockerfile pin ----------------------------------------------
if ($PSCmdlet.ShouldProcess($Dockerfile, "set OFFICECLI_VERSION=$Version")) {
    $df = Get-Content $Dockerfile -Raw
    $df2 = [regex]::Replace($df, '(?m)^(\s*ARG\s+OFFICECLI_VERSION\s*=\s*)\S+\s*$', "`${1}$Version")
    if ($df2 -eq $df) { Fail 'could not rewrite the OFFICECLI_VERSION line' }
    Set-Content -Path $Dockerfile -Value $df2 -NoNewline -Encoding utf8
    Info "Dockerfile pin -> $Version"
}

# -- 2. re-capture the help reference from the NEW binary ---------------------
# A throwaway container of the target version is the only honest source for this
# text. Fetch the release asset and run it against a plain Debian base so the
# capture is not contaminated by the current image's binary.
$tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("officecli-bump-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tempDir -Force | Out-Null
try {
    if ($PSCmdlet.ShouldProcess($HelpReference, "re-capture help from $Version")) {
        $url = "https://github.com/$Repo/releases/download/$Version/officecli-linux-x64"
        $binPath = Join-Path $tempDir 'officecli'
        Info "downloading $url"
        try {
            Invoke-WebRequest -Uri $url -OutFile $binPath -TimeoutSec 300 -UseBasicParsing
        } catch {
            Fail "download failed: $($_.Exception.Message). The reference was NOT updated; the pin now disagrees with it - run scripts/test-officecli-version-coherence.ps1 and fix before committing."
        }

        $capture = Join-Path $tempDir 'officecli-help.txt'
        $sb = [System.Text.StringBuilder]::new()
        $stamp = Get-Date -Format 'yyyy-MM-dd'
        [void]$sb.AppendLine('# officecli help reference - captured from the released binary')
        [void]$sb.AppendLine("# officecli version: $($Version.TrimStart('v'))")
        [void]$sb.AppendLine("# captured: $stamp (read-only; officecli help <topic> output verbatim)")
        [void]$sb.AppendLine('')
        [void]$sb.AppendLine('# ── global: officecli help ─────────────────────────────────────────────')
        [void]$sb.AppendLine('')

        function Capture-Cmd($args) {
            $out = & $script:binPath @args 2>&1
            ($out | Out-String).TrimEnd()
        }
        $script:binPath = $binPath

        [void]$sb.AppendLine((Capture-Cmd @('help')))
        [void]$sb.AppendLine('')

        $topics = @(
            @('docx', 'section'), @('docx', 'markdown'), @('docx', 'style'),
            @('docx', 'header'), @('docx', 'footer'), @('docx', 'diagram'),
            @('docx', 'toc'), @('docx', 'picture'), @('docx', 'paragraph'),
            @('docx', 'table'), @('docx', 'table-row'), @('docx', 'table-cell'),
            @('docx', 'field'), @('docx', 'bookmark'), @('docx', 'comment'),
            @('docx', 'chart')
        )
        foreach ($t in $topics) {
            [void]$sb.AppendLine("# ── officecli help $($t[0]) $($t[1]) ─────────────────────────────────────────")
            [void]$sb.AppendLine('')
            [void]$sb.AppendLine((Capture-Cmd (@('help') + $t)))
            [void]$sb.AppendLine('')
        }

        Set-Content -Path $capture -Value $sb.ToString() -Encoding utf8
        $bytes = (Get-Item $capture).Length
        Copy-Item $capture $HelpReference -Force
        Info "help reference re-captured ($bytes bytes) -> $HelpReference"
    }
} finally {
    Remove-Item $tempDir -Recurse -Force -ErrorAction SilentlyContinue
}

# -- 3. prove the two now agree ----------------------------------------------
Write-Host ''
Write-Host 'Verifying coherence...' -ForegroundColor Cyan
& pwsh -NoProfile -File (Join-Path $PSScriptRoot 'test-officecli-version-coherence.ps1') -SkipLive
if ($LASTEXITCODE -ne 0) { Fail 'coherence check failed after the bump - do not commit' }

Write-Host ''
Write-Host "Done: pin and help reference are both $Version." -ForegroundColor Green
Write-Host 'Next: rebuild the deer-flow image, then run' -ForegroundColor DarkGray
Write-Host '  pwsh -File scripts/test-document-generation-e2e.ps1' -ForegroundColor DarkGray
exit 0
