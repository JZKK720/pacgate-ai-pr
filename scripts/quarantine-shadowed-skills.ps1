# Quarantine old same-name custom skill copies that would shadow the bundled
# default legal skills.
#
# WHY THIS EXISTS (plan 043, 2026-12-27).
#
# DeerFlow's load_skills() walks public, then custom, integrations, legacy and
# lets a later category OVERWRITE a same-name earlier one. A broken partial
# custom copy of baichen-legal-docx / pacgate-legal-quotation / ima-skill left
# on a client box (the text-only import that produced a 4-byte `test` logo)
# therefore keeps shadowing the new read-only seed forever after an update.
#
# This script MOVES (never deletes) any same-name custom or projection copy for
# the three bundled names into a timestamped quarantine directory under the
# deer-flow data volume, prints what it moved and how to restore it.
#
# Usage:
#   pwsh -File scripts/quarantine-shadowed-skills.ps1
#   pwsh -File scripts/quarantine-shadowed-skills.ps1 -WhatIf
#   pwsh -File scripts/quarantine-shadowed-skills.ps1 -DataDir <path>
#
# Exit: 0 = nothing to do or quarantined; 1 = a move failed.

[CmdletBinding()]
param(
    [string]$DataDir = '',
    [string[]]$Names = @('baichen-legal-docx', 'pacgate-legal-quotation', 'ima-skill'),
    [switch]$WhatIf
)

$ErrorActionPreference = 'Stop'
# Repo checkout (deploy/client-bundle/) or extracted client bundle (scripts/
# beside install.ps1). Same probe as test-aipc-capacity-fit.ps1.
$repoRoot = Split-Path -Parent $PSScriptRoot
$bundleRoot = Join-Path $repoRoot 'deploy/client-bundle'
if (-not (Test-Path -LiteralPath (Join-Path $bundleRoot 'deer-flow-config.yaml'))) {
    if (Test-Path -LiteralPath (Join-Path $repoRoot 'deer-flow-config.yaml')) { $bundleRoot = $repoRoot }
}
if (-not $DataDir) { $DataDir = Join-Path $bundleRoot 'data/deer-flow' }
# $rel below is a substring of the RESOLVED path; a relative -DataDir would
# otherwise slice inside the full path and move the skill to a mangled name.
$DataDir = [System.IO.Path]::GetFullPath($DataDir)

Write-Host '=== quarantine shadowed custom skill copies ==='
if (-not (Test-Path -LiteralPath $DataDir)) {
    Write-Host "  [ .. ] no deer-flow data directory at $DataDir - nothing to quarantine" -ForegroundColor DarkGray
    exit 0
}

# Relative patterns that can hold a same-name copy which shadows a public seed.
# - skills/custom/<name>                    legacy global custom
# - users/<id>/skills/custom/<name>         per-user custom (2.2.0 home)
# - users/<id>/skills_view/custom/<name>    per-user projection
# - skills_view/custom/<name>               global projection
# - users/<id>/threads/<t>/user-data/skills_custom/<name>  thread workspace copies
# - users/<id>/threads/<t>/user-data/skills/<name>
# - users/<id>/threads/<t>/skills_view/custom/<name>       thread projection
$found = @()
foreach ($name in $Names) {
    $candidates = @()
    $candidates += Get-ChildItem -LiteralPath $DataDir -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -eq 'skills' -or $_.Name -eq 'skills_view' } |
        ForEach-Object { Join-Path $_.FullName "custom/$name" }
    $usersDir = Join-Path $DataDir 'users'
    if (Test-Path -LiteralPath $usersDir) {
        foreach ($u in Get-ChildItem -LiteralPath $usersDir -Directory -ErrorAction SilentlyContinue) {
            $candidates += Join-Path $u.FullName "skills/custom/$name"
            $candidates += Join-Path $u.FullName "skills_view/custom/$name"
            $threadsDir = Join-Path $u.FullName 'threads'
            if (Test-Path -LiteralPath $threadsDir) {
                foreach ($t in Get-ChildItem -LiteralPath $threadsDir -Directory -ErrorAction SilentlyContinue) {
                    $candidates += Join-Path $t.FullName "user-data/skills_custom/$name"
                    $candidates += Join-Path $t.FullName "user-data/skills/$name"
                    $candidates += Join-Path $t.FullName "skills_view/custom/$name"
                }
            }
        }
    }
    foreach ($c in $candidates) {
        if (Test-Path -LiteralPath $c) { $found += (Get-Item -LiteralPath $c) }
    }
}

if ($found.Count -eq 0) {
    Write-Host '  [PASS] no same-name custom copies found - the bundled seeds are not shadowed' -ForegroundColor Green
    exit 0
}

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$quarantineRoot = Join-Path $DataDir "_quarantine_skills_$stamp"
$failed = 0
foreach ($item in $found) {
    $rel = $item.FullName.Substring($DataDir.Length).TrimStart('\', '/')
    $dest = Join-Path $quarantineRoot $rel
    if ($WhatIf) {
        Write-Host "  [whatif] would move $rel" -ForegroundColor Yellow
        continue
    }
    try {
        $destDir = Split-Path -Parent $dest
        New-Item -ItemType Directory -Path $destDir -Force | Out-Null
        Move-Item -LiteralPath $item.FullName -Destination $dest -Force
        Write-Host "  [PASS] moved to quarantine: $rel" -ForegroundColor Green
    }
    catch {
        Write-Host "  [FAIL] could not move $rel : $($_.Exception.Message)" -ForegroundColor Red
        $failed++
    }
}

if (-not $WhatIf) {
    Write-Host ''
    Write-Host "  quarantined: $($found.Count) item(s) -> $quarantineRoot" -ForegroundColor Cyan
    Write-Host "  restore: move an item back under $DataDir with its original relative path" -ForegroundColor DarkGray
}
if ($failed -gt 0) { exit 1 }
exit 0
