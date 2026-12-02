# Target commands must be recreated WITHOUT their dependency closure.
#
# WHY THIS EXISTS
#
# `docker compose up -d --force-recreate <service>` recreates <service> AND its
# `depends_on` closure. So an instruction that reads
#
#     docker compose -f compose.prod.yaml up -d --force-recreate deer-flow
#
# also recreates pacgate-api / openviking / pacgate-mcp / ... - everything
# deer-flow depends on - even though the operator only asked for deer-flow.
# The recreated dependencies come back with whatever the current compose file +
# .env resolve to, which is NOT necessarily what was running before. On the 0.3.9
# upgrade a scoped `-Update` step silently recreated the OpenViking and API
# containers as a side effect of restarting one service.
#
# The operator-facing form is `--no-deps`. This gate scans every tracked file
# that a human or installer might copy a command from, and fails if a targeted
# `up --force-recreate` is missing it.
#
# Scope note: lines that deliberately name their whole intended closure are
# fine with --no-deps too, and are updated to match. Broad multi-service lines
# (`up -d` with no --force-recreate) are not in scope - those are full-stack
# operations by intent.
#
# Usage:  pwsh -File scripts/test-compose-recreate-deps.ps1
# Exit:   0 = every targeted recreate uses --no-deps, 1 = at least one does not,
#         2 = could not check.

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

# Tracked files that may carry an operator-facing compose command.
# Excluded: archives and dated point-in-time records (benchmark reports,
# session plans, idea notes). Those document what was true on the day and are
# not instructions an operator should copy today.
$files = @(& git ls-files -- '*.ps1' '*.md' '*.yaml' '*.yml' '*.jsonc' '*.txt') |
    Where-Object {
        $_ -notmatch '^(deploy/archive/|docs/archive/|docs/superpowers/|plans/)' -and
        $_ -notmatch '20\d\d-\d{2}-\d{2}' -and
        # Closed defect/investigation records quote the command as it was run, not
        # as guidance to run now.
        $_ -notmatch '^deploy/defects/' -and
        $_ -notmatch '^deploy/handbooks/'
    }

if (-not $files -or $files.Count -eq 0) {
    Write-Host 'RESULT: ERROR - no tracked files matched; check RepoRoot.' -ForegroundColor Red
    exit 2
}

$offenders = New-Object System.Collections.Generic.List[string]

foreach ($file in $files) {
    $lineNo = 0
    foreach ($line in Get-Content -LiteralPath $file -ErrorAction SilentlyContinue) {
        $lineNo++
        if ($line -notmatch 'up\s+-d\b') { continue }
        if ($line -notmatch '--force-recreate') { continue }
        if ($line -match '--no-deps') { continue }
        # Comment lines describe a command, they are not instructions to copy it.
        # Markdown/yaml comments start with # or #; PowerShell comments start with # too.
        $trimmed = $line.Trim()
        if ($trimmed.StartsWith('#')) { continue }
        $offenders.Add(("{0}:{1}: {2}" -f $file, $lineNo, $line.Trim()))
    }
}

if ($offenders.Count -gt 0) {
    Write-Host "=== targeted 'up -d --force-recreate' WITHOUT --no-deps ===" -ForegroundColor Red
    foreach ($o in $offenders) { Write-Host "  $o" -ForegroundColor Red }
    Write-Host ''
    Write-Host 'Add --no-deps, or make the line an intentionally full-closure operation and say so.' -ForegroundColor Yellow
    Write-Host "RESULT: $($offenders.Count) line(s) would recreate dependencies unasked." -ForegroundColor Red
    exit 1
}

Write-Host 'RESULT: every targeted compose recreate uses --no-deps.' -ForegroundColor Green
exit 0
