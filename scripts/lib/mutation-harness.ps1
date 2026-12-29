# Shared mutation-testing engine.
#
# WHY THIS EXISTS AS A MODULE
#
# "A check that cannot fail is worse than no check, because it reports as
# coverage." Three checks in this work were unfalsifiable before mutation testing
# existed here, and the first version of the mutant runner itself had two bugs
# (plain $passed/$failed incremented inside a function, so it printed
# "0 passed, 0 failed" after a genuine failure and exited 0; and a "caught" test
# that matched the [PASS] line's own text). Writing that logic twice invites the
# same bugs twice, so it lives here once.
#
# The contract for a caller:
#   - a list of mutations, each naming the assertion that MUST go red
#   - each mutation is applied, the suite is run, the mutation is reverted
#   - an unapplied mutation is reported as a FAILURE, never silently skipped
#
# That last point is the one that matters most. An unapplied mutation is
# indistinguishable from an undetectable defect, and silently treating it as a
# pass is exactly how a check becomes decoration.

function Test-MutationBackupStale {
    # Was the leftover backup from a run interrupted BEFORE it finished writing
    # `manifest.json`? The writer builds the dir (New-Item) and then writes
    # f1.bin..fn.bin and manifest.json last, so a directory with no manifest is
    # an abandoned PRE-MUTATION snapshot: no file was touched, nothing needs
    # restoring, and deleting it is safe. A dir WITH a manifest is a different
    # thing - a run that died mid-mutation - and is handled by the recovery
    # path inside Invoke-MutationSuite, not here.
    param([Parameter(Mandatory)][string]$BackupPath)

    $manifest = Join-Path $BackupPath 'manifest.json'
    if (Test-Path -LiteralPath $manifest) { return $false }
    return (Test-Path -LiteralPath $BackupPath)
}

function Invoke-MutationSuite {
    [CmdletBinding()]
    param(
        # Each: @{ N = name; From = literal; To = replacement; Rx = regex; Want = assertion text }
        [Parameter(Mandatory)][array]$Mutations,

        # Script to run after each mutation. Must print "[PASS] <text>" / "[FAIL] <text>".
        [Parameter(Mandatory)][string]$SuiteScript,
        # Extra args for the suite, e.g. -StaticOnly.
        [string[]]$SuiteArgs = @(),

        # Files to restore from a byte snapshot afterwards.
        [Parameter(Mandatory)][string[]]$GuardPaths
    )

    $script:mutPassed = 0
    $script:mutFailed = 0

    # EVERY file any mutation names is guarded, in addition to the caller's list.
    #
    # This is not a convenience - it prevents data loss. The first version
    # snapshotted only -GuardPaths, so a mutation naming a DIFFERENT file (the
    # coverage mutations target install.ps1 while the suite guards the workflow
    # and compose) was applied to a file that was never snapshotted and therefore
    # never restored. It silently left install.ps1 mutated, and the next suite
    # then reported failures caused by the corruption rather than by the code.
    #
    # A mutation harness that edits files it will not restore is worse than no
    # harness. Deriving the guard set from the mutations themselves makes the two
    # impossible to disagree.
    $guard = [System.Collections.Generic.HashSet[string]]::new()
    foreach ($p in $GuardPaths) { [void]$guard.Add((Resolve-Path -LiteralPath $p).Path) }
    foreach ($m in $Mutations) {
        if ($m.File) { [void]$guard.Add((Resolve-Path -LiteralPath $m.File).Path) }
    }

    function Check($name, $good, $detail) {
        if ($good) { $script:mutPassed++; Write-Host "  [PASS] $name" -ForegroundColor Green }
        else {
            $script:mutFailed++
            Write-Host "  [FAIL] $name" -ForegroundColor Red
            if ($detail) { Write-Host "         $detail" -ForegroundColor DarkGray }
        }
    }

    $pwshArgs = @('-NoProfile', '-File', $SuiteScript) + $SuiteArgs

    # Snapshot every guarded file so restoration never depends on git state -
    # the harness must work on a dirty tree.
    $snapshots = @{}
    foreach ($p in $guard) {
        $snapshots[$p] = [System.IO.File]::ReadAllBytes($p)
    }

    # ── CRASH SAFETY ──────────────────────────────────────────────────────────
    #
    # A run killed mid-mutation (Ctrl-C, a backgrounded-and-killed terminal, a
    # hard timeout) skips the finally block, so the guarded files are left
    # MUTATED on disk. The next run then snapshots the CORRUPTED file as its
    # "original" and faithfully restores it to that state - silently committing
    # the mutation as if it were the real source.
    #
    # That is not hypothetical. It happened on 2026-09-17: a killed run left
    # install.ps1 with its guard reverted to the exact defect it was written to
    # fix, and the corrupted file became local commit e4dfa94 - a commit whose
    # message described a fix whose code was absent.
    #
    # So: write the pristine bytes to disk BEFORE any mutation, and delete the
    # backups only after a clean restore.
    #
    # If a marker is present at startup, the previous run died. It USED to throw
    # here and demand a manual `git checkout` - which is what turned a
    # rare crash into a recurring one, because the operator (or the next
    # automated run) had to notice the marker, know the incantation, and run it.
    # But the backup dir is not a warning; it is the RECOVERY DATA. It holds the
    # pristine bytes, written before any mutation, keyed by path in manifest.json.
    # So recover from it automatically, then proceed. This can never restore a
    # corrupted file: the backup is only ever written from a pre-mutation
    # snapshot, and a completed run deletes it.
    # A linked worktree has a .git FILE, not a directory, so building the backup
    # path from the repo root yields <repo>/.git/mutation-guard-backup, which
    # cannot be created (New-Item: parent is a file) and every mutation suite
    # then dies before testing a single mutation. Ask git for the real git dir
    # instead; fall back to the naive path for non-git exports.
    $repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    # A missing git executable (source export / minimal runner) must not
    # terminate the script before the fallback below can take effect.
    $gitDir = $null
    try {
        $gitDir = (& git -C $repoRoot rev-parse --absolute-git-dir 2>$null)
        if ($LASTEXITCODE -ne 0) { $gitDir = $null }
    }
    catch {
        $gitDir = $null
    }
    if (-not $gitDir) { $gitDir = Join-Path $repoRoot '.git' }
    # A source export ships a .git directory that is not a real git dir; treat
    # that as "not a repository" rather than nesting the backup inside it.
    elseif (-not (Test-Path -LiteralPath $gitDir)) { $gitDir = Join-Path $repoRoot '.git' }
    $backupPath = Join-Path $gitDir 'mutation-guard-backup'
    $recoveredManifest = Join-Path $backupPath 'manifest.json'
    $journalPath = Join-Path $backupPath 'journal.json'
    if (Test-Path -LiteralPath $recoveredManifest) {
        # A previous run died MID-MUTATION: its backup holds the pre-mutation
        # bytes of the files it was about to corrupt. Restore them only when the
        # on-disk bytes are still the exact residue that dead run wrote (its
        # journal records the sha256 of the mutated bytes). If the file was
        # legitimately edited after the crash, restoring the old snapshot would
        # silently erase that work - which is what happened on 2026-12-29, when
        # an old backup overwrote a fresh install.ps1 fix. In that case refuse
        # and make the operator decide, instead of picking the stale bytes.
        Write-Host '  [recover] leftover mutation backup found; checking whether disk still holds the mutated bytes' -ForegroundColor Yellow
        $recovered = Get-Content -LiteralPath $recoveredManifest -Raw | ConvertFrom-Json
        $journal = $null
        if (Test-Path -LiteralPath $journalPath) {
            try { $journal = Get-Content -LiteralPath $journalPath -Raw | ConvertFrom-Json } catch { $journal = $null }
        }
        $mismatched = @()
        foreach ($prop in $recovered.PSObject.Properties) {
            $orig = $prop.Name
            $bin = $prop.Value
            if (-not ((Test-Path -LiteralPath $orig) -and (Test-Path -LiteralPath $bin))) { continue }
            $pristine = [System.IO.File]::ReadAllText($bin)
            $onDisk = [System.IO.File]::ReadAllText($orig)
            if ($onDisk -eq $pristine) { continue }   # untouched by the dead run
            $onDiskHash = [System.BitConverter]::ToString(
                [System.Security.Cryptography.SHA256]::HashData([System.Text.Encoding]::UTF8.GetBytes($onDisk))
            ).Replace('-', '').ToLowerInvariant()
            $recorded = if ($journal -and $journal.PSObject.Properties.Match($orig).Count -gt 0) { $journal.$orig } else { $null }
            if (-not $recorded -or $recorded -ne $onDiskHash) { $mismatched += (Split-Path $orig -Leaf) }
        }
        if ($mismatched.Count -gt 0) {
            throw ("Stale mutation backup at '$backupPath' was NOT restored: $($mismatched -join ', ') " +
                   "has changed since that run was interrupted, so restoring the old snapshot would erase " +
                   "current edits. Inspect `git diff -- $($mismatched -join ' ')`, keep the bytes you want, then " +
                   "delete '$backupPath' and re-run.")
        }
        foreach ($prop in $recovered.PSObject.Properties) {
            $orig = $prop.Name
            $bin = $prop.Value
            if ((Test-Path -LiteralPath $orig) -and (Test-Path -LiteralPath $bin)) {
                [System.IO.File]::WriteAllBytes($orig, [System.IO.File]::ReadAllBytes($bin))
                Write-Host "  [recover] restored $(Split-Path $orig -Leaf)" -ForegroundColor Yellow
            }
        }
        Remove-Item -LiteralPath $backupPath -Recurse -Force -ErrorAction SilentlyContinue
        # Re-snapshot from the now-restored files so the run below is based on
        # pristine bytes, not the mutated ones that were on disk a moment ago.
        foreach ($p in $guard) { $snapshots[$p] = [System.IO.File]::ReadAllBytes($p) }
    }
    elseif (Test-MutationBackupStale -BackupPath $backupPath) {
        # A dir with no manifest is an abandoned PRE-mutation snapshot: written
        # before any file was touched, so there is nothing to restore. Remove it
        # and carry on with the current (legitimate) disk contents.
        Write-Host '  [recover] discarding an empty leftover mutation backup (previous run died before mutating)' -ForegroundColor Yellow
        Remove-Item -LiteralPath $backupPath -Recurse -Force -ErrorAction SilentlyContinue
    }
    New-Item -ItemType Directory -Path $backupPath -Force | Out-Null
    $manifest = @{}
    $i = 0
    foreach ($p in $snapshots.Keys) {
        $i++
        $dest = Join-Path $backupPath ("f$i.bin")
        [System.IO.File]::WriteAllBytes($dest, $snapshots[$p])
        $manifest[$p] = $dest
    }
    $manifest | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath (Join-Path $backupPath 'manifest.json') -Encoding UTF8

    function Clear-Backup {
        if (Test-Path -LiteralPath $backupPath) { Remove-Item -LiteralPath $backupPath -Recurse -Force -ErrorAction SilentlyContinue }
    }

    function Restore-All {
        foreach ($k in $snapshots.Keys) { [System.IO.File]::WriteAllBytes($k, $snapshots[$k]) }
    }

    function Set-MutationJournal([string]$Path, [string]$MutatedText) {
        $hash = [System.BitConverter]::ToString(
            [System.Security.Cryptography.SHA256]::HashData([System.Text.Encoding]::UTF8.GetBytes($MutatedText))
        ).Replace('-', '').ToLowerInvariant()
        $existing = @{}
        if (Test-Path -LiteralPath $journalPath) {
            try { (Get-Content -LiteralPath $journalPath -Raw | ConvertFrom-Json).PSObject.Properties | ForEach-Object { $existing[$_.Name] = $_.Value } } catch { }
        }
        $existing[$Path] = $hash
        $existing | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath $journalPath -Encoding UTF8
    }

    try {
        foreach ($m in $Mutations) {
            Restore-All

            # A mutation may name its own suite and args, so one runner can cover
            # several targets without assuming they share an entry point.
            $thisSuite = if ($m.Suite) { $m.Suite } else { $SuiteScript }
            $thisArgs = @('-NoProfile', '-File', $thisSuite) + $(if ($m.SuiteArgs) { $m.SuiteArgs } else { $SuiteArgs })

            # Which file does this mutation target? A mutation may name it.
            $target = if ($m.File) { (Resolve-Path -LiteralPath $m.File).Path } else { $snapshots.Keys | Select-Object -First 1 }
            $body = [System.IO.File]::ReadAllText($target)

            # Apply, and PROVE it changed something before trusting any result.
            $mutated = $null
            if ($m.Rx) {
                $mutated = [regex]::Replace($body, $m.Rx, $m.To,
                    [System.Text.RegularExpressions.RegexOptions]::Singleline)
                if ($mutated -eq $body) {
                    Check "mutation applied: $($m.N)" $false "regex matched nothing in $(Split-Path $target -Leaf): $($m.Rx)"
                    continue
                }
            }
            else {
                if (-not $body.Contains($m.From)) {
                    Check "mutation applied: $($m.N)" $false "anchor not found in $(Split-Path $target -Leaf): $($m.From)"
                    continue
                }
                $mutated = $body.Replace($m.From, $m.To)
            }

            # Journal the exact mutated bytes BEFORE writing them, so a run
            # killed here leaves proof of what it wrote and recovery can tell
            # its own residue from edits made later.
            Set-MutationJournal -Path $target -MutatedText $mutated
            [System.IO.File]::WriteAllText($target, $mutated)
            try {
                $out = & pwsh @thisArgs 2>&1 | Out-String
                $suiteExit = $LASTEXITCODE
                # EXIT CODE is the authoritative signal, not a text pattern. The
                # first version matched '0 failed', which only works for suites
                # that happen to print that string - audit-qm-bootstrap prints
                # "RESULT: 7 of 7 checks passed" and no "0 failed" anywhere, so
                # the harness reported a RESTORED, PERFECTLY HEALTHY file as
                # failing. A cross-suite harness cannot assume one suite's
                # summary format; the exit code is the contract.
                #
                # Only [FAIL] lines count towards "caught", because the suite
                # prints "[PASS] <same text>" on a healthy run - matching the
                # assertion text anywhere would report every mutation as caught.
                $failedNames = @($out -split "`n" | Where-Object { $_ -match '\[FAIL\]' } | ForEach-Object { $_.Trim() })
                # Two ways to express "the suite noticed":
                #   - $m.Output : a regex on the FULL output, for suites that do
                #     not use the [FAIL] convention (audit-aipc-update-coverage
                #     prints a table with GAP and exits 1 - a report, not a suite).
                #   - otherwise: the assertion text must appear on a [FAIL] line.
                # Either way the EXIT CODE must be non-zero, so a suite that
                # prints a scary message and still exits 0 is not counted.
                $caught = if ($m.Output) {
                    ($suiteExit -ne 0) -and ($out -match $m.Output)
                }
                else {
                    ($suiteExit -ne 0) -and ($failedNames -match [regex]::Escape($m.Want))
                }
                Check "caught: $($m.N)" $caught "expected '$($m.Want)' to FAIL; exit=$suiteExit; saw: $(($failedNames -join ' | ').Trim())"
            }
            finally { Restore-All }
        }
    }
    finally {
        Restore-All
        # Only AFTER a verified restore. Leaving this behind is what makes the
        # next run refuse instead of silently re-snapshotting a mutated tree.
        Clear-Backup
        Write-Host ''
        Write-Host 'Files restored.' -ForegroundColor DarkGray
    }

    # Restored files must be green again, or the harness corrupted something.
    # Exit code again - see the note above on why a text pattern does not work
    # across suites.
    $out = & pwsh @pwshArgs 2>&1 | Out-String
    $suiteExit = $LASTEXITCODE
    $leftOver = @($out -split "`n" | Where-Object { $_ -match '\[FAIL\]' } | ForEach-Object { $_.Trim() })
    Check 'restored files pass the full suite' ($suiteExit -eq 0) "exit=$suiteExit; $(($leftOver -join ' | ').Trim())"

    # Write-Host, NOT Write-Output.
    #
    # Write-Output writes to the SUCCESS stream, and a function's return value is
    # the collection of everything written to that stream. So `Write-Output ''`
    # followed by `return $false` made the caller receive @('', $False) - an array
    # of two elements. `-not $ok` on a NON-EMPTY ARRAY is $false regardless of
    # contents, so `if (-not $ok) { exit 1 }` never fired and EVERY mutation suite
    # exited 0 even when mutations went undetected.
    #
    # Verified directly: a function that does Write-Output ''; return $false
    # yields an Object[] of '/False', and -not on it is False.
    #
    # This is the same failure mode the harness exists to catch - a check that
    # cannot fail - living inside the checker. A mutation suite that cannot report
    # its own failure is worse than none, because it is trusted. Write-Host goes
    # to the HOST stream, which is not captured by assignment, so the boolean
    # return survives intact.
    Write-Host ''
    Write-Host ("{0} passed, {1} failed" -f $script:mutPassed, $script:mutFailed)
    return ($script:mutFailed -eq 0)
}
