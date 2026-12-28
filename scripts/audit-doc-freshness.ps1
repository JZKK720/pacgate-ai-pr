# Guard against stale documentation.
#
# WHY THIS EXISTS: deploy/DEPLOYMENT-GUIDE.md regressed TWICE. Plan 004 fixed it
# once, and by 2026-09-21 it again asserted 'every pin is 0.1.14' while the real
# release was 0.1.17, and named a build-input tag (`deer-flow-backend:2.1.0`) that
# does not exist on GHCR. Both classes of rot are mechanical, so a gate should
# catch them.
#
# SCOPE DISCIPLINE (learned by testing this guard against the real doc):
#   * Behaviour, not prose. An earlier version scanned every bare `0.1.x` and
#     failed on legitimate text: the `time` crate version (0.3.55), the historical
#     "reset from the 0.1.3 era", and the deliberate note that
#     `ghcr.io/jzkk720/qm-pacgate` was NEVER published. A guard that always fires
#     gets ignored, so prose is out of scope.
#   * Only two things are checked: (a) our pin surfaces agree with each other and
#     the doc mentions the current release, and (b) every image tag the doc uses as
#     a BUILD INPUT resolves. A doc may freely say an image does not exist - refs
#     within +/-2 lines of such a disclaimer are skipped.
#
# Exit codes: 0 = consistent and resolvable;  1 = stale/missing reference;
#             2 = CANNOT CHECK (no stale reference, but a tag probe could not reach ghcr.io)
#
# Usage:
#   pwsh -File scripts/audit-doc-freshness.ps1
#   pwsh -File scripts/audit-doc-freshness.ps1 -SkipRemote

[CmdletBinding()]
param(
    # SCOPE: the client-facing docs, not just the deployment guide. Scoping this
    # to one file is why the guard read GREEN while README.md/README-ZH.md and the
    # two handbooks still advertised the superseded `pacgate-ai` namespace at
    # 0.1.0/0.1.3/0.1.14 - one of those tags does not exist at all. A guard that
    # cannot see a file cannot fail on it.
    [string[]]$Docs = @(
        'deploy/DEPLOYMENT-GUIDE.md',
        'README.md',
        'README-ZH.md',
        'deploy/AIPC-DEPLOYMENT-HANDBOOK.md',
        'deploy/AIPC-DEPLOYMENT-HANDBOOK-ZH.md',
        'deploy/SETUP-AND-OPERATIONS.md',
        'deploy/SETUP-AND-OPERATIONS-ZH.md',
        # The CLIENT front page. It states its own release in the H1
        # ("# Pacgate-ai Client Bundle vX.Y.Z") and was in neither this list nor
        # bump-release-version.ps1's targets, so nothing could ever fail on it.
        # MEASURED 2026-11-07: it read v0.1.14 against a 0.2.32 release - wrong
        # for eighteen consecutive tags. That is the exact "a guard that cannot
        # see a file cannot fail on it" failure this param's own comment names.
        'deploy/client-bundle/README-client.md'
    ),
    [string]$Compose = 'deploy/client-bundle/compose.prod.yaml',
    [switch]$SkipRemote
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

$script:failures = 0
$script:unresolved = 0
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failures++ }
function Pass($m) { Write-Host "  [ok]   $m" -ForegroundColor Green }

# ── remote tag resolution: retry, and never report a transport failure as 404 ──
#
# `docker buildx imagetools inspect` makes ONE network call. Measured 2026-12-27:
# the same tag that resolved on 6 of 8 attempts returned
#   ERROR: failed to do request: Head "https://ghcr.io/v2/...": dial tcp: lookup ghcr.io: no such host
# on the others. The old loops treated any output without 'digest' as
# "does not resolve (404/missing)", so one dropped packet made a current doc look
# stale (35 false failures on a release whose images were all public). A genuinely
# missing tag prints `not found`. Classify from that:
#   resolves     - digest present
#   missing      - the registry said not found / 404 / manifest unknown
#   unreachable  - anything else after the retries (DNS, timeout, TLS, docker error)
# 'unreachable' is CANNOT CHECK, not a doc defect: the run exits 2 (the repo-wide
# convention for CANNOT CHECK) when no real failure was found but a probe never got
# an answer.
function Resolve-ImageTag([string]$Ref, [int]$Attempts = 4) {
    $last = ''
    for ($a = 1; $a -le $Attempts; $a++) {
        $o = & docker buildx imagetools inspect $Ref --format '{{json .Manifest}}' 2>&1 | Out-String
        if ($o -match 'digest') { return 'resolves' }
        $last = ($o -replace '\s+', ' ').Trim()
        if ($last -match '(?i)\bnot found\b|\b404\b|manifest unknown|name_unknown') { return 'missing' }
        if ($a -lt $Attempts) { Start-Sleep -Seconds 3 }
    }
    $script:unresolved++
    $shown = if ($last.Length -gt 160) { $last.Substring(0, 160) } else { $last }
    Write-Host "  [skip] $Ref - registry unreachable after $Attempts attempt(s): $shown" -ForegroundColor Yellow
    return 'unreachable'
}

Write-Host '=== 1. pin surfaces agree ===' -ForegroundColor Cyan
$cargo = Get-Content 'pacgate-ai/Cargo.toml' -Raw
$mv = [regex]::Match($cargo, '(?m)^version\s*=\s*"([^"]+)"')
if (-not $mv.Success) { Fail 'cannot read version from pacgate-ai/Cargo.toml'; exit 1 }
$authoritative = $mv.Groups[1].Value

$composeText = Get-Content $Compose -Raw
# @(...) IS LOAD-BEARING: Sort-Object -Unique collapses a single distinct value to
# a bare [string], and indexing a string yields its first CHARACTER - so [0]
# silently became "0" instead of "0.1.17". Same trap as
# scripts/detect-literal-credentials.ps1.
$composeVersions = @([regex]::Matches($composeText, 'ghcr\.io/[A-Za-z0-9._-]+/[A-Za-z0-9._-]+:([0-9]+\.[0-9]+\.[0-9]+)') |
                     ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)

Write-Host "  Cargo.toml  : $authoritative"
Write-Host "  compose     : $($composeVersions -join ', ')"

if ($composeVersions.Count -ne 1) {
    Fail "compose pins more than one version: $($composeVersions -join ', ')"
} elseif ($composeVersions[0] -ne $authoritative) {
    Fail "Cargo.toml ($authoritative) and compose ($($composeVersions[0])) disagree"
} else {
    Pass "pin surfaces agree ($authoritative)"
}

Write-Host ''
Write-Host '=== 2. pinned images (from compose) ===' -ForegroundColor Cyan
$pinnedImages = @([regex]::Matches($composeText, 'ghcr\.io/[A-Za-z0-9._-]+/[A-Za-z0-9._-]+:[0-9]+\.[0-9]+\.[0-9]+') |
                  ForEach-Object { ($_.Value -split ':')[0] } | Sort-Object -Unique)
if ($pinnedImages.Count -eq 0) { Fail "no versioned image pins found in $Compose"; exit 1 }
$pinnedImages | ForEach-Object { Write-Host "  $_" }

Write-Host ''
Write-Host '=== 3. docs mention the current release ===' -ForegroundColor Cyan
foreach ($doc in $Docs) {
    if (-not (Test-Path $doc)) { Fail "doc not found: $doc"; continue }
    if ((Get-Content $doc -Raw) -match [regex]::Escape($authoritative)) {
        Pass "$doc mentions $authoritative"
    } else {
        Fail "$doc never mentions the current release $authoritative"
    }
}

Write-Host ''
Write-Host '=== 4. pinned images resolve at the release version ===' -ForegroundColor Cyan
if ($SkipRemote) {
    Write-Host '  (skipped -SkipRemote)' -ForegroundColor DarkGray
} else {
    # laya-serve is OPT-IN: compose puts it behind profile "laya", its build step is
    # continue-on-error, and preflight-install does not require the tag. A missing
    # opt-in tag is therefore not a broken doc - it is the designed outcome of a
    # release where the weight download did not finish.
    #
    # Verified 2026-11-09: run 42599365629 published all five required images and
    # succeeded, and this loop was the only thing still red. It is reported, never
    # silently dropped, so a reader can see the optional image was not checked.
    $optionalImages = @('laya-serve')
    foreach ($img in $pinnedImages) {
        $ref = "$img`:$authoritative"
        $r = Resolve-ImageTag $ref
        if ($r -eq 'resolves') {
            Pass $ref
        } elseif ($r -eq 'unreachable') {
            continue   # already reported as [skip]; counted as CANNOT CHECK, not a doc defect
        } elseif ($optionalImages -contains $img) {
            Write-Host "  [note] $ref is not published (opt-in image) - not a doc defect" -ForegroundColor DarkGray
        } else {
            Fail "$ref does not resolve (404/missing)"
        }
    }
}

Write-Host ''
Write-Host '=== 5. build-input tags named in docs resolve ===' -ForegroundColor Cyan
if ($SkipRemote) {
    Write-Host '  (skipped -SkipRemote)' -ForegroundColor DarkGray
} else {
    $instruct = '(?i)(^\s*#?\s*FROM\b|\bdocker\s+(build|pull|push)\b|^\s*#?\s*-?\s*image\s*:)'
    $disclaim = '(?i)(404|never published|not published|does not exist|do not exist|MISS\b)'

    foreach ($doc in $Docs) {
        if (-not (Test-Path $doc)) { continue }
        $lines = Get-Content $doc
        $checked = 0

        for ($i = 0; $i -lt $lines.Count; $i++) {
            if ($lines[$i] -notmatch $instruct) { continue }

            # skip when the doc is describing non-existence. Window is ±4 lines:
            # the real doc puts the disclaimer two lines above the tag inside a
            # comment block, so a tighter window produced a false positive.
            $lo = [Math]::Max(0, $i - 4); $hi = [Math]::Min($lines.Count - 1, $i + 4)
            if ((($lines[$lo..$hi]) -join ' ') -match $disclaim) { continue }

            foreach ($mm in [regex]::Matches($lines[$i], 'ghcr\.io/[A-Za-z0-9._-]+/[A-Za-z0-9._-]+:[A-Za-z0-9._-]+')) {
                $ref = $mm.Value
                $checked++
                $r = Resolve-ImageTag $ref
                if ($r -eq 'resolves') { Pass $ref }
                elseif ($r -eq 'unreachable') { continue }   # [skip] already printed; CANNOT CHECK
                elseif ($optionalImages -contains (($ref -split '/')[-1] -split ':')[0]) {
                    # Same opt-in distinction as the pin loop above. Docs legitimately
                    # name laya-serve's pin; a release that skipped its optional weight
                    # download has not made those docs wrong.
                    Write-Host "  [note] $doc L$($i+1): $ref is not published (opt-in image) - not a doc defect" -ForegroundColor DarkGray
                }
                else { Fail "$doc L$($i+1): build input $ref does not resolve" }
            }
        }
        if ($checked -eq 0) { Write-Host "  ($doc names no build-input tags)" -ForegroundColor DarkGray }
    }
}

# ── 6. namespace consistency ─────────────────────────────────────────────
#
# WHY THIS CHECK EXISTS - the previous five could not catch the bug they were
# meant to catch. README.md declared `ghcr.io/pacgate-ai/*` to be "the ONLY image
# namespace" and said `jzkk720` "publishes no images - mostly 404", which is the
# exact INVERSE of the truth and was misdirecting clients. None of the checks
# above flagged it:
#   * check 3 only asserts the doc mentions the current VERSION (0.1.17). The
#     README still mentioned 0.1.17 elsewhere, so it passed.
#   * check 5 only asserts referenced tags RESOLVE. `pacgate-ai/pacgate-api:0.1.3`
#     genuinely still resolves - it is just superseded - so it passed too.
# "A stale-but-working reference" is invisible to both. Only a namespace check
# sees it.
#
# The expected namespace is DERIVED from the compose pins (see the pattern note
# above: the semver tag is what excludes the digest-pinned third-party image).
# A doc may legitimately name the legacy namespace while describing HISTORY, so
# references within +/-3 lines of a history marker are exempt - the same
# close-proximity exemption idiom used by check 5 for non-existence claims.
Write-Host ''
Write-Host '=== 6. image namespace consistency ===' -ForegroundColor Cyan

$expectedNs = [regex]::Match($composeText,
    'ghcr\.io/(?<ns>[A-Za-z0-9._-]+)/[a-z0-9\-]+:\d+\.\d+\.\d+').Groups['ns'].Value
if (-not $expectedNs) {
    Fail 'cannot derive the expected image namespace from the compose pins'
} else {
    Pass "expected namespace derived from compose: $expectedNs"
    # BILINGUAL BY NECESSITY. Every other pattern in this file is English-only,
    # and on this repo that is a bug: README-ZH.md, AIPC-DEPLOYMENT-HANDBOOK-ZH.md
    # and SETUP-AND-OPERATIONS-ZH.md are real, maintained surfaces. A header
    # reading "历史发布表（保留以追溯，已被取代）" (historical, superseded) matched
    # nothing in an English-only marker set, so four deliberately-historical rows
    # were reported as stale. Same class of mistake as the CJK credential
    # encoding bug: assuming ASCII where the data is not ASCII.
    $historyMark = '(?i)(histor|legacy|superseded|deprecat|previous|renamed|plan 016|no longer|corrected 20|never published|not published|does not exist|do not exist|the \d+\.\d+\.\d+ era|when the namespace was|历史|已被取代|从未发布|不再发布|已弃用|追溯)'
    # Third-party namespaces are legitimate and never "stale". Keep this list
    # explicit rather than inferring it: a silent allowlist is how a check stops
    # checking. `v2` is NOT a namespace - it is the registry API path in URLs like
    # https://ghcr.io/v2/<repo>/manifests/<ref>, and it was a false positive
    # until this exclusion was added.
    $thirdParty = @('volcengine', 'bytedance', 'yc-software', 'v2')
    foreach ($doc in $Docs) {
        if (-not (Test-Path $doc)) { continue }
        $lines = @(Get-Content $doc)
        # SECTION STATE, not line proximity.
        #
        # A proximity window was tried first and was WRONG in both directions: at
        # +/-3 and +/-6 it flagged my own deliberately-historical table rows, and
        # at +/-8 it reached DOWN into the adjacent "Historical release table"
        # heading and exempted genuine staleness in the current table sitting just
        # above it. The two tables are adjacent, so no window can separate them.
        #
        # Instead: entering a heading that names history opens an exempt section,
        # and the next heading closes it. That is what "historical" actually means
        # in a document - a span of lines, not a radius.
        $headingRe = '^(#{1,6}\s|\*\*[^*]+\*\*\s*$|>\s*\*\*)'
        $inHistory = $false
        for ($i = 0; $i -lt $lines.Count; $i++) {
            # A line that NAMES history is itself a historical statement, so it is
            # exempt and it opens an exempt section. Checking this BEFORE the
            # heading test matters: my own correction notes are bold blockquotes
            # like "**`ghcr.io/jzkk720/*` is the ONLY ... `pacgate-ai` is a legacy
            # mirror**" which contain inline asterisks and so never matched the
            # `\*\*[^*]+\*\*\s*$` heading shape - they were reported as stale
            # while saying the opposite.
            if ($lines[$i] -match $historyMark) { $inHistory = $true; continue }
            if ($lines[$i] -match $headingRe) { $inHistory = $false; continue }
            if ($inHistory) { continue }

            $found = @([regex]::Matches($lines[$i], 'ghcr\.io/(?<ns>[A-Za-z0-9._-]+)/') |
                       ForEach-Object { $_.Groups['ns'].Value } |
                       Where-Object { $_ -ne $expectedNs -and $thirdParty -notcontains $_ } |
                       Select-Object -Unique)
            if ($found.Count -eq 0) { continue }

            Fail "$doc L$($i+1): names '$($found -join ', ')', expected '$expectedNs' (pins use it). Put it under a heading that names history if this is deliberate."
        }
    }
}

Write-Host ''
Write-Host '=== 7. docs agree on HOW the AIPC installs ===' -ForegroundColor Cyan
#
# WHY THIS CHECK EXISTS (2026-10-29)
#
# Two client-facing docs described DIFFERENT installs for the SAME machines:
#
#   AIPC-DEPLOYMENT-HANDBOOK.md : git clone -> C:\pacgate-ai-pr\deploy\client-bundle
#   SETUP-AND-OPERATIONS.md     : Expand-Archive -> C:\pacgate
#
# Both said "for Cubecloud engineers, on-site at Pacgate-law", both were edited the
# same week, and neither was wrong on its own - so a reader believed whichever they
# opened last. That is exactly what happened here: an update instruction was written
# against C:\pacgate and would have failed on AIPC 1 and 2, which are clones
# (confirmed by handbook Stage 1, plans/027 note 1, and README-client.md step 3).
#
# A stale version number is caught by checks 1-6. A wrong INSTALL SHAPE was not,
# because shape is not a version string. This closes that gap: the deploy step for
# the AIPC must name the clone path, and any zip instruction must be marked as the
# no-git fallback rather than left to read as the primary path.
$clonePath = 'C:\pacgate-ai-pr\deploy\client-bundle'
# A doc can describe the clone either way: absolutely (C:\pacgate-ai-pr\...), or
# relatively after a `git clone` (`cd pacgate-ai-pr\deploy\client-bundle`). README.md
# and README-ZH.md use the relative form, and demanding the absolute path flagged
# them wrongly - the same over-reach that makes a check get deleted rather than fixed.
$cloneRelative = 'deploy[\\/]client-bundle'
$zipMarker = '(?i)(no git|without git|no-git|cannot clone|git is unavailable|if git|无法 git|无法克隆|not the path for AIPC|仅用于无法)'

foreach ($doc in $Docs) {
    if (-not (Test-Path $doc)) { continue }
    $lines = @(Get-Content $doc)

    $namesClone = $false
    $bareZip = @()
    # SECTION STATE, not a proximity radius: the "only if git is unavailable"
    # heading sits ~10 lines above its zip block, so a 6-line window missed it.
    #
    # FENCE AWARENESS is also required. Inside a ```powershell block every comment
    # (`# 1. Install Docker Desktop`) matches '^#{1,6}\s', so a naive heading scan
    # reset the exemption on the line above the zip and the check still cried wolf
    # on a correctly-labelled fallback. Track the fence and only honour headings
    # outside it.
    $inFence = $false
    $sectionExempt = $false
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $t = $lines[$i]
        if ($t -match '^\s*```') { $inFence = -not $inFence; continue }
        if (-not $inFence -and $t -match '^#{1,6}\s') { $sectionExempt = ($t -match $zipMarker) }
        if ($t -match [regex]::Escape($clonePath) -or $t -match $cloneRelative) { $namesClone = $true }

        if ($t -match 'Expand-Archive.*-DestinationPath\s+C:\\pacgate\s*$') {
            if (-not $sectionExempt) { $bareZip += ($i + 1) }
        }
    }

    if (-not $namesClone) {
        Fail "$doc never names the client-bundle path ($clonePath or deploy\client-bundle) - the AIPC deploy step must clone, not unzip (AIPC 1/2 are git clones)"
    } elseif ($bareZip.Count -gt 0) {
        Fail "$doc L$($bareZip -join ', '): a zip install into C:\pacgate is presented as the primary path. Mark it as the no-git fallback or remove it."
    } else {
        Pass "$doc deploy path is consistent (clone path named; no unqualified zip install)"
    }
}

Write-Host ''
if ($script:failures -gt 0) {
    Write-Host "RESULT: $($script:failures) stale/missing reference(s)." -ForegroundColor Red
    exit 1
}
if ($script:unresolved -gt 0) {
    Write-Host "RESULT: CANNOT CHECK - no stale reference found, but $($script:unresolved) tag probe(s) could not reach the registry. Re-run when ghcr.io is reachable." -ForegroundColor Yellow
    exit 2
}
Write-Host 'RESULT: pin surfaces agree, docs are current, every referenced tag resolves, and both AIPC docs agree on the install shape.' -ForegroundColor Green
exit 0
