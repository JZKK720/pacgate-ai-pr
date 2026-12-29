# Pre-flight before creating a release tag. Aborts on any failure.
# Written as a file because multi-line commands get split line-by-line in the
# interactive terminal, and leading '#' lines then read as separate commands.
#
# The version is DERIVED from pacgate-ai/Cargo.toml, never hardcoded. This script
# previously named 0.1.18 in 13 places and was run for a 0.1.19 release, where it
# checked the WRONG version end to end: it validated that the pins read 0.1.18
# (they read 0.1.19), looked for tag v0.1.18, and queried GHCR for 0.1.18. Every
# one of those checks passed vacuously because 0.1.18 was already a finished
# release with its tag and images in place. A pre-flight that cannot fail on the
# version it is releasing is not a pre-flight.
$ErrorActionPreference = 'Continue'
Set-Location (Split-Path -Parent $PSScriptRoot)

$fail = 0
function Ok($m)   { Write-Host "  [ok]   $m" -ForegroundColor Green }
function Bad($m)  { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:fail++ }
function Warn($m) { Write-Host "  [warn] $m" -ForegroundColor Yellow }

# 0. Resolve the version being released, from the single source of truth.
$cargoLine = (Select-String -Path 'pacgate-ai/Cargo.toml' -Pattern '^version\s*=' | Select-Object -First 1).Line
if (-not $cargoLine -or $cargoLine -notmatch '(\d+\.\d+\.\d+)') {
    Write-Host '=== PRE-FLIGHT: cannot determine the release version ===' -ForegroundColor Red
    Write-Host "  [FAIL] no `version = \"x.y.z\"` found in pacgate-ai/Cargo.toml" -ForegroundColor Red
    Write-Host '' -ForegroundColor Red
    Write-Host 'FAILED (1) - refusing to run with an unknown version' -ForegroundColor Red
    exit 1
}
$version = $Matches[1]
$tag = "v$version"

Write-Host "=== PRE-FLIGHT: release $version ===" -ForegroundColor Cyan
Ok "version $version derived from pacgate-ai/Cargo.toml (not hardcoded)"

# 1. working tree clean, ignoring this script's own file (it is tooling, not release content)
$thisScript = 'scripts/preflight-release-tag.ps1'
$s = @(git status --porcelain | Where-Object { $_ -notmatch [regex]::Escape($thisScript) })
if ($s) { Bad "working tree dirty:`n$($s -join "`n")" } else { Ok 'working tree clean (this script ignored)' }

# 2. synced with origin/main
git fetch origin 2>&1 | Out-Null
$ab = (git rev-list --left-right --count origin/main...HEAD) -split '\s+'
if ($ab[0] -eq '0' -and $ab[1] -eq '0') { Ok 'origin/main and HEAD are in sync (0/0)' }
else { Bad "out of sync with origin/main: behind=$($ab[0]) ahead=$($ab[1])" }

# 3. record the exact commit being released
$head = git rev-parse HEAD
Ok "HEAD = $($head.Substring(0,7))  $(git log --oneline -1 --format=%s)"

# 4. version pins must all read the version being released.
$cargo = (Select-String -Path 'pacgate-ai/Cargo.toml' -Pattern '^version' | Select-Object -First 1).Line
if ($cargo -match [regex]::Escape($version)) { Ok "Cargo.toml -> $($cargo.Trim())" } else { Bad "Cargo.toml is not $version`: $cargo" }

foreach ($f in @('deploy/client-bundle/compose.prod.yaml', 'deploy/client-bundle/compose.bundle.yaml')) {
    # Match ONLY an `image:` pin with a semver tag:  image: ghcr.io/<ns>/<name>:0.1.18
    #
    # The first version of this matched `ghcr\.io/[^:]+:([0-9.]+)` anywhere on the
    # line, which also hit `ghcr.io/volcengine/openviking@sha256:46f9...` and
    # extracted "46" - reporting a false failure against a correct file. Anchor on
    # `image:` and require the version to be the whole tag, and skip `@sha256:`
    # digest references, which are pinned by digest on purpose (a third-party
    # upstream image we do not version).
    $pins = @(Select-String -Path $f -Pattern '(?m)^\s*image:\s+ghcr\.io/([^/\s]+)/([^\s:@]+):(\d+\.\d+\.\d+)\s*$' |
        ForEach-Object { $_.Matches[0].Groups[3].Value } | Sort-Object -Unique)
    if ($pins.Count -eq 1 -and $pins[0] -eq $version) { Ok "$f pins only $version" }
    elseif ($pins.Count -eq 0) { Bad "$f has no semver image pin found (regex or file changed)" }
    else { Bad "$f pins multiple/other versions: $($pins -join ', ')" }
}

# 5. the tag must not already exist
#
# A network failure is NOT evidence the tag exists. The previous form tested
# truthiness of the COMBINED output, so a "Failed to connect" message made -not
# $rt false and the gate reported "0.2.0 already exists" - a false blocker that
# looks exactly like a real one. Distinguish the two: only a ref line means the
# tag is present; anything else means we could not check.
$lt = git rev-parse -q --verify "refs/tags/$tag" 2>&1
if ($lt) {
    Bad "$tag already exists locally ($lt)"
} else {
    $rt = git ls-remote --tags origin $tag 2>&1 | Out-String
    if ($rt -match "refs/tags/$([regex]::Escape($tag))(\^\{)?\s*$") {
        Bad "$tag already exists on origin"
    } elseif ($rt -match 'failed to connect|unable to access|could not resolve|Connection was reset|Could not connect') {
        # Cannot verify. Report it as unknown rather than as either verdict, and
        # stop the release: tagging blind is how a duplicate tag gets published.
        Bad "$tag existence on origin UNVERIFIED (network): $($rt.Trim())"
    } else {
        Ok "$tag absent locally and on origin"
    }
}

# 6. the images must not already exist
#
# A network failure is NOT evidence the images exist. The previous form tested
# only for 'NOT public|404' and treated EVERYTHING else as "already has images",
# so a transient SSL EOF (the traceback's last line) blocked a release that was
# in fact unpublished. Same defect the tag check above was already fixed for.
# Now: an unreadable answer is reported as UNVERIFIED and stops the release
# without claiming the images exist.
#
# HOWEVER, "already published" is NOT by itself a reason to refuse the tag, and
# 2026-12-01 proved it. The workflow pushes `:${tag}` with no existence guard, so
# it REBUILDS AND OVERWRITES that tag from a single github.sha. A tag that is
# already populated is therefore not a duplicate-release risk - it is the state
# the workflow resolves.
#
# What the check exists to catch is a version that would publish WITHOUT being
# rebuilt, i.e. a release whose artifacts nobody regenerated. The distinguishing
# fact is whether the published images agree on one revision. If they do, the
# release is consistent and re-tagging is a no-op or a safe overwrite. If they do
# not, the pins are pointing at a mixture and tagging would stamp one version on
# several different builds - which is exactly what
# scripts/test-release-provenance.ps1 refuses, and it does so from the artifacts
# themselves rather than from a guess about intent.
$ghcr = python scripts/check-ghcr-anon.py $version 2>&1 | Select-Object -Last 1
if ($ghcr -match 'NOT public|404') {
    Ok "GHCR $version not published yet ($($ghcr.Trim()))"
} elseif ($ghcr -match 'UNKNOWN|transport error|no token') {
    Bad "GHCR $version publication state UNVERIFIED (network): $($ghcr.Trim())"
} else {
    # Published. The question is not "does it exist" but "is it CONSISTENT".
    #
    # Delegate to the gate that reads the artifacts themselves rather than
    # inferring intent: it fails on a mixed version label, a split revision, or a
    # missing revision label, and it exits non-zero for all of them. Using its
    # exit code avoids re-deriving its verdict from a message pattern - my first
    # attempt grepped for "DIFFERENT builds" and therefore reported "one build"
    # on a release the gate was failing with "carries version label '0.3.0'",
    # which is precisely the false green this checkpoint exists to prevent.
    #
    # ONE failure is expected here and must not block: the gate also compares the
    # artifacts against the git tag, and preflight runs BEFORE that tag exists.
    # Blocking on "tag v0.3.1 is missing" would make this checkpoint unsatisfiable
    # by design - it gates the very action that creates the tag. Post-tagging, the
    # gate runs again with the tag present and that comparison becomes meaningful.
    $provOut = & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'test-release-provenance.ps1') -Version $version 2>&1
    $provFails = @($provOut | Select-String -Pattern 'FAIL ')
    $tagAbsent = @($provFails | Where-Object { $_.Line -match 'is missing or is not annotated' })
    $realFails = @($provFails | Where-Object { $_.Line -notmatch 'is missing or is not annotated' })
    if ($realFails.Count -gt 0) {
        Bad "GHCR $version fails provenance - the artifact set is not self-consistent yet:"
        $realFails | ForEach-Object { Write-Host "           $($_.Line.Trim())" -ForegroundColor DarkGray }
    }
    elseif ($tagAbsent.Count -gt 0) {
        Ok "GHCR $version artifacts are self-consistent (one revision, version labels match); the tag comparison runs after tagging"
    }
    else {
        Warn "GHCR $version already published and CONSISTENT; the workflow will rebuild and overwrite it in place (no existence guard)"
    }
}

# 7. the workflow must still trigger on THIS release's tag pattern
# Derived from $version, not hardcoded: the previous form checked "v0.1.*" while
# releasing 0.1.19, so it would pass vacuously for any later minor. A preflight
# that cannot fail on the tag it is releasing is not a preflight (see the header).
$wf = Get-Content '.github/workflows/build-ghcr.yml' -Raw
$minorPattern = 'v' + (($version -split '\.')[0..1] -join '.') + '.*'
$minorRegex = '"' + ([regex]::Escape($minorPattern)) + '"'
if ($wf -match $minorRegex) { Ok "workflow still triggers on $minorPattern" }
else { Bad "workflow does not trigger on $minorPattern - a tag push for $tag would do NOTHING" }

# 8. namespace must resolve identically on both paths
if ($wf -match '(?m)^\s*GHCR_NAMESPACE:\s*(\S+)') { Ok "GHCR_NAMESPACE = $($Matches[1]) (used by BOTH tag push and dispatch)" }
else { Bad 'GHCR_NAMESPACE not found in the workflow' }

Write-Host ''
# 9. the document engine must not be stale.
#
# Document generation is this product's primary job, and officecli no longer
# self-updates at runtime (OFFICECLI_SKIP_UPDATE=1), so the pin is the version a
# client actually runs. Shipping a quietly-stale document engine is a decision,
# not an accident - this makes it a deliberate one: the check reports the gap and
# -FailIfBehind turns it into a refusal at release time.
$upstream = Join-Path $PSScriptRoot 'check-officecli-upstream.ps1'
if (Test-Path $upstream) {
    $ocJson = & pwsh -NoProfile -File $upstream -Json 2>$null
    if ($ocJson) {
        $oc = $ocJson | ConvertFrom-Json
        if ($oc.status -eq 'current') { Ok "officecli pin $($oc.pinned) == latest upstream release" }
        elseif ($oc.status -eq 'behind') { Bad "officecli pin $($oc.pinned) is BEHIND upstream $($oc.latest) - bump it (scripts/bump-officecli.ps1) before shipping a legal document engine" }
        elseif ($oc.status -eq 'ahead') { Warn "officecli pin $($oc.pinned) is AHEAD of upstream latest $($oc.latest) - confirm this is deliberate" }
        else { Warn "officecli upstream currency could not be resolved ($($oc.detail))" }
    }
    else { Warn 'officecli upstream currency could not be resolved (no output)' }
}
else { Warn 'scripts/check-officecli-upstream.ps1 missing - cannot verify the document engine is current' }

# 10. the installer's dirty-tree guard must not count UNTRACKED files.
#
# WHY THIS EXISTS. commit f6b5b2f (chore(release): 0.3.26, 2026-12-18) changed
# `$dirty = @(git status --porcelain --untracked-files=no)` back to
# `$dirty = @(git status --porcelain)` while the comment three lines above it
# still said the flag is what narrows the check. The release gate run at the
# time did not include scripts/test-install-repo-pull.ps1, so it shipped in
# 0.3.26, 0.3.27, 0.3.28 and 0.3.29: on any client box with one untracked file
# (an `upgrade-snapshot-*` from the runbook, a scratch file), `install.ps1
# -Update` silently skipped the repo refresh, updated only images, and the
# bind-mounted patches / config / skills stayed at the old release. That is the
# field report of "full stack versions are not equal".
#
# The full behaviour test is scripts/test-install-repo-pull.ps1 (38 assertions);
# this is the cheap release-time assertion that the flag is still present, so
# the same one-line revert cannot be tagged again.
$installerTxt = Get-Content 'deploy/client-bundle/install.ps1' -Raw
$dirtyGuard = [regex]::Match($installerTxt, '(?m)^\s*\$dirty\s*=\s*@\(git status --porcelain[^\r\n]*\)')
if ($dirtyGuard.Success -and $dirtyGuard.Value -match '--untracked-files=no') {
    Ok 'install.ps1 dirty-tree guard ignores untracked files (--untracked-files=no)'
} elseif ($dirtyGuard.Success) {
    Bad "install.ps1 dirty-tree guard counts untracked files again: '$($dirtyGuard.Value.Trim())' - restore --untracked-files=no (the 0.3.26-0.3.29 regression; run scripts/test-install-repo-pull.ps1)"
} else {
    Bad 'install.ps1 has no $dirty = @(git status --porcelain ...) guard - the repo-refresh guard moved or was removed; run scripts/test-install-repo-pull.ps1'
}

if ($fail -eq 0) {
    Write-Host 'PRE-FLIGHT PASSED - safe to tag' -ForegroundColor Green
    Write-Host "  release commit: $head"
    exit 0
}
Write-Host "PRE-FLIGHT FAILED ($fail problem(s)) - do NOT tag" -ForegroundColor Red
exit 1
