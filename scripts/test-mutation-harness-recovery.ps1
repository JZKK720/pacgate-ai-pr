# Gate: the mutation harness must not restore a STALE backup over later edits.
#
# WHY THIS EXISTS (2026-12-29). scripts/lib/mutation-harness.ps1 auto-recovers
# from an interrupted run by restoring `.git/mutation-guard-backup`. The backup
# is a byte-perfect snapshot of the tree as it was WHEN THAT RUN STARTED. A run
# killed in an earlier session leaves a backup whose pre-mutation bytes are from
# THEN - so the next suite that starts later "restores" those old bytes over
# every legitimate edit made since. That is data loss, not recovery.
#
# Observed: test-coherence-mutations.ps1 printed `[recover] restored install.ps1`
# and overwrote install.ps1 (plus four other guarded files) with a stale
# snapshot, silently erasing the install.ps1 regression fix.
#
# The fix: the harness journals the sha256 of the MUTATED bytes it is about to
# write. Recovery restores a file only when the bytes on disk still match that
# recorded hash (own residue) or are unchanged from pristine. If the file was
# edited after the crash, recovery REFUSES (throws) and keeps the current bytes.
# A backup dir with no manifest is an abandoned PRE-mutation snapshot: discard.
#
# Cases asserted against the REAL harness in a throwaway git repo:
#   A. own residue     -> restores pristine and removes the backup
#   B. edited since    -> throws, keeps the later edit
#   C. no journal      -> throws, keeps the later edit (old-format backup)
#   D. empty backup    -> discards the dir, proceeds on current bytes
#
# Exit: 0 = pass; 1 = a real defect.

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$Harness = Join-Path $repoRoot 'scripts/lib/mutation-harness.ps1'
if (-not (Test-Path -LiteralPath $Harness)) {
    Write-Host "CANNOT CHECK: missing $Harness" -ForegroundColor Yellow
    exit 2
}

$script:passed = 0
$script:failed = 0
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    if ($ok) { $script:passed++; Write-Host "  [PASS] $name" -ForegroundColor Green }
    else { $script:failed++; Write-Host "  [FAIL] $name  $detail" -ForegroundColor Red }
}

$root = Join-Path ([System.IO.Path]::GetTempPath()) ("mh-rec-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force -Path (Join-Path $root 'scripts/lib'), (Join-Path $root 'tests') | Out-Null
Copy-Item -LiteralPath $Harness -Destination (Join-Path $root 'scripts/lib/mutation-harness.ps1')
Set-Content -Path (Join-Path $root 'target.txt') -Value "PRISTINE-CONTENT`nline2" -NoNewline
Set-Content -Path (Join-Path $root 'tests/trivial.ps1') -Value "Write-Host '[PASS] trivial'; exit 0"

$null = & git -C $root init -q 2>$null
$null = & git -C $root config user.email t@t.t
$null = & git -C $root config user.name T
$null = & git -C $root add -A
$null = & git -C $root commit -qm init 2>$null

$target = Join-Path $root 'target.txt'
$backup = Join-Path $root '.git/mutation-guard-backup'
$suite = Join-Path $root 'tests/trivial.ps1'

. (Join-Path $root 'scripts/lib/mutation-harness.ps1')

$muts = @(@{ N = 'change pristine'; File = $target; From = 'PRISTINE-CONTENT'; To = 'MUTATED-CONTENT'; Want = 'trivial' })

function Reset-Target([string]$content) { Set-Content -NoNewline -Path $target -Value $content }
function Get-FileHashText([string]$text) {
    [System.BitConverter]::ToString(
        [System.Security.Cryptography.SHA256]::HashData([System.Text.Encoding]::UTF8.GetBytes($text))
    ).Replace('-', '').ToLowerInvariant()
}
function New-FakeBackup([string]$pristine, [string]$onDisk, [string]$mutatedRecorded, [switch]$NoJournal) {
    if (Test-Path -LiteralPath $backup) { Remove-Item -LiteralPath $backup -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $backup | Out-Null
    Set-Content -NoNewline -Path (Join-Path $backup 'f1.bin') -Value $pristine
    $manifest = @{}; $manifest[$target] = (Join-Path $backup 'f1.bin')
    $manifest | ConvertTo-Json | Set-Content -Path (Join-Path $backup 'manifest.json')
    if (-not $NoJournal) {
        $j = @{}
        if ($mutatedRecorded) { $j[$target] = $mutatedRecorded }
        $j | ConvertTo-Json | Set-Content -Path (Join-Path $backup 'journal.json')
    }
    Reset-Target $onDisk
}

function Invoke-Harness {
    # Run in a child so a thrown recovery-refusal is observable (a child that
    # throws exits non-zero and prints the message on stderr).
    $runner = Join-Path $root 'run-harness.ps1'
    @"
. '$root/scripts/lib/mutation-harness.ps1'
`$muts = @(@{ N = 'change pristine'; File = '$target'; From = 'PRISTINE-CONTENT'; To = 'MUTATED-CONTENT'; Want = 'trivial' })
try {
    `$null = Invoke-MutationSuite -Mutations `$muts -SuiteScript '$suite' -GuardPaths @('$target')
    Write-Host 'NO-THROW'
} catch {
    Write-Host "THREW: `$(`$_.Exception.Message)"
    exit 1
}
"@ | Set-Content -Path $runner -Encoding UTF8
    $out = & pwsh -NoProfile -File $runner 2>&1 | Out-String
    return $out
}

try {
    Write-Host '=== mutation harness recovery must not clobber later edits ==='

    # Case A: crash mid-mutation -> disk is the mutated bytes, journal hash matches.
    New-FakeBackup -pristine 'PRISTINE-CONTENT' -onDisk 'MUTATED-CONTENT' -mutatedRecorded (Get-FileHashText 'MUTATED-CONTENT')
    $null = Invoke-Harness
    $nowA = (Get-Content -LiteralPath $target -Raw)
    Check 'A: own residue (disk == recorded mutation) restores the pristine bytes' ($nowA -match 'PRISTINE-CONTENT') "disk=$nowA"
    Check 'A: backup removed after a clean restore' (-not (Test-Path -LiteralPath $backup))

    # Case B: stale backup, edited after the crash.
    New-FakeBackup -pristine 'PRISTINE-CONTENT' -onDisk 'LATER-LEGIT-EDIT' -mutatedRecorded (Get-FileHashText 'MUTATED-CONTENT')
    $outB = Invoke-Harness
    $nowB = (Get-Content -LiteralPath $target -Raw)
    Check 'B: stale backup REFUSES instead of overwriting a later edit' ($nowB -match 'LATER-LEGIT-EDIT') "disk=$nowB"
    Check 'B: refusal is loud (throws through Invoke-MutationSuite)' ($outB -match 'Stale mutation backup') "out=$($outB.Trim())"

    # Case C: old-format backup with no journal.
    New-FakeBackup -pristine 'PRISTINE-CONTENT' -onDisk 'LATER-LEGIT-EDIT' -NoJournal
    $null = Invoke-Harness
    $nowC = (Get-Content -LiteralPath $target -Raw)
    Check 'C: a backup without a journal cannot prove ownership and REFUSES' ($nowC -match 'LATER-LEGIT-EDIT') "disk=$nowC"

    # Case D: empty backup dir (no manifest) -> abandoned pre-mutation snapshot.
    if (Test-Path -LiteralPath $backup) { Remove-Item -LiteralPath $backup -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $backup | Out-Null
    Reset-Target 'PRISTINE-CONTENT'
    $null = Invoke-Harness
    $nowD = (Get-Content -LiteralPath $target -Raw)
    Check 'D: an empty backup dir is discarded and the run proceeds' ($nowD -match 'PRISTINE-CONTENT') "disk=$nowD"
    Check 'D: empty backup removed' (-not (Test-Path -LiteralPath $backup))
}
finally {
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
$colour = if ($script:failed -gt 0) { 'Red' } else { 'Green' }
Write-Host "RESULT: $($script:passed) passed, $($script:failed) failed" -ForegroundColor $colour
if ($script:failed -gt 0) { exit 1 } else { exit 0 }
