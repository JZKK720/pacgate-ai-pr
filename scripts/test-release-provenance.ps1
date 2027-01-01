# Asserts that the release TAG identifies the artifacts that were actually
# PUBLISHED - i.e. that the tag is still the recipe for what a client pulls.
#
# WHY THIS EXISTS (the 0.1.28 defect it was written from)
#
# The chain of events had no broken link and no failing check, and still shipped
# a tag that did not identify the release:
#
#   1. `v0.1.28` was tagged at fffec57 and pushed -> build-ghcr.yml fired on the
#      push and published five images, revision fffec57. Correct at the time.
#   2. The OCR weights bake (feat: bake PP-OCRv4 weights) then landed in afe2965,
#      on main, AFTER the tag.
#   3. `workflow_dispatch` was used - correctly, to publish the bake without
#      minting a new version - and build-ghcr.yml was run on main. It OVERWROTE
#      the existing 0.1.28 packages with revision afe2965.
#   4. The tag was never moved. It still pointed at fffec57.
#
# Measured: `git ls-tree -r --name-only 'v0.1.28^{commit}' -- deploy/ocr-service/`
# contains no `warm_up.py`, while every published 0.1.28 image reports
# `org.opencontainers.image.revision = afe29654d05025e2f32eb9bd635be74f292d0df7`.
#
# The published artifacts were correct. The TAG was wrong. That is a real
# release defect: `preflight-release-tag.ps1` refuses to re-tag while the tag and
# the packages exist, so the only way to re-derive 0.1.28 is FROM THE TAG - and a
# rebuild from that tag would have reproduced the BAKE-LESS image. The recipe for
# the release no longer produced the release.
#
# Nothing in this repo could see it. `preflight-release-tag.ps1` only checks
# before a release; `smoke-full-stack.ps1` only asserts that /version carries
# SOME revision, never that it is the tag's. This gate closes that hole from both
# ends: what the registry says the images are (self-contained, works on any
# machine, no local docker), and what the tag would rebuild.
#
# The mechanism that makes it possible, worth stating because it is not obvious:
# `Resolve image tag` in build-ghcr.yml reads `inputs.tag` on a dispatch and
# `github.ref_name` on a push, and `actions/checkout` sets no explicit `ref:`. So
# a dispatch checks out MAIN while still publishing the OLD version number. Any
# dispatch after a tag moves the artifact without moving the tag. This gate is
# the only thing that notices.
#
# Exit codes: 0 pass, 1 real failure, 2 cannot check (pre-publication window).

[CmdletBinding()]
param(
    # Version to check. Empty = the workspace version from Cargo.toml, so a bump
    # needs no edit here.
    [string]$Version = ''
)

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

$script:failures = 0
function Fail($m) { Write-Host "  FAIL  $m" -ForegroundColor Red; $script:failures++ }
function Pass($m) { Write-Host "  PASS  $m" -ForegroundColor Green }
function Info($m) { Write-Host "        $m" -ForegroundColor DarkGray }

. (Join-Path $PSScriptRoot 'lib/Release-ImageState.ps1')

Write-Host '=== release tag vs published artifact provenance ===' -ForegroundColor Cyan

if (-not $Version) { $Version = Get-ReleaseVersion }
if (-not $Version) {
    Fail 'could not read the workspace version from pacgate-ai/Cargo.toml'
    Write-Host ''
    Write-Host 'FAILED: cannot determine which release to check; the gate would pass vacuously' -ForegroundColor Red
    exit 1
}
$tag = "v$Version"
Info "release under test: $Version (tag $tag)"

# ---------------------------------------------------------------------------
# 1. What the registry says the published images are.
# ---------------------------------------------------------------------------

function Get-ImageRevisionLabel {
    <#
    .SYNOPSIS
        Read `org.opencontainers.image.revision` from a published image, straight
        from the registry - no docker, no local pull, no running stack.

    .DESCRIPTION
        Needed because the running container on any given box reports the
        revision it was STARTED from, which may be an older pull (this dev box sat
        on fffec57 while the registry served afe2965). Only the registry is
        authoritative about what a client will pull.

        Registry mechanics that are easy to get wrong and cost real debugging
        time here:
          * Two Accept lists are required, and they are NOT interchangeable. An
            index (multi-arch) manifest is fetched with the index/manifest-list
            types; a CHILD manifest is an OCI *single-image* manifest and 404s if
            you only offer index types.
          * The revision is a LABEL, which lives in the image CONFIG BLOB - so it
            is a third request after the manifest, not a field of it.
          * The second blob GET is authenticated with the SAME token: that token
            already covers its repository. Re-minting is wasted work, and on GHCR
            the blob endpoint is not anonymous.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Namespace,
        [Parameter(Mandatory)][string]$Repository,
        [Parameter(Mandatory)][string]$Tag
    )
    $repo = "$Namespace/$Repository"
    $idxAccept = 'application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json'
    $manAccept = 'application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json'
    $host_ = 'https://ghcr.io'

    # Retry transport failures, because ghcr.io drops them intermittently and this
    # gate now REPORTS an unreadable registry as a FAILURE (it used to skip).
    # Without this, one flaky second turns every run red with a message about
    # provenance that is really about the network.
    #
    # Measured 2026-11-14 on this box: `python scripts/check-ghcr-anon.py` (which
    # retries) succeeded while four consecutive gate runs timed out at 20 s, and a
    # bare `Invoke-RestMethod` to the same token URL then answered in 1.3-2.3 s.
    # The registry was fine; a single unretried GET was not.
    #
    # A 404 is NOT retried: it is a definite answer ("tag absent"), and retrying it
    # just delays the release-window SKIP that answer is supposed to produce.
    $netRetries = 6
    function Invoke-Ghcr {
        param([string]$Uri, [hashtable]$Headers, [string]$Accept)
        for ($attempt = 1; $attempt -le $netRetries; $attempt++) {
            try {
                $h = @{}
                if ($Headers) { foreach ($k in $Headers.Keys) { $h[$k] = $Headers[$k] } }
                if ($Accept) { $h['Accept'] = $Accept }
                return Invoke-RestMethod -Uri $Uri -Method Get -TimeoutSec 20 -Headers $h -ErrorAction Stop
            }
            catch {
                $st = $null
                try { $st = [int]$_.Exception.Response.StatusCode } catch { $st = $null }
                if ($st -eq 404) { throw }
                if ($attempt -eq $netRetries) { throw }
                # DNS failures ("No such host") and read timeouts both recover on a
                # second look on this network, so back off across the whole window
                # (~7 s) rather than assuming the first answer is final.
                Start-Sleep -Milliseconds ([Math]::Min(2000, 300 * $attempt))
            }
        }
    }

    $tok = (Invoke-Ghcr -Uri "$host_/token?scope=repository:$repo`:pull&service=ghcr.io").token
    $man = Invoke-Ghcr -Uri "$host_/v2/$repo/manifests/$Tag" -Headers @{ Authorization = "Bearer $tok" } -Accept $idxAccept
    if ($man.manifests) {
        # Prefer linux/amd64 - the platform the bundle ships. `unknown/unknown`
        # entries appear in these indexes (attestation/SBOM) and are not images.
        $child = @($man.manifests | Where-Object { $_.platform.os -eq 'linux' -and $_.platform.architecture -eq 'amd64' } | Select-Object -First 1)
        if (-not $child) { $child = @($man.manifests | Where-Object { $_.platform.os -eq 'linux' } | Select-Object -First 1) }
        if (-not $child) { throw "no linux child manifest in the index for $repo`:$Tag" }
        $man = Invoke-Ghcr -Uri "$host_/v2/$repo/manifests/$($child[0].digest)" -Headers @{ Authorization = "Bearer $tok" } -Accept $manAccept
    }
    if (-not $man.config.digest) { throw "manifest for $repo`:$Tag carries no config digest" }
    $blob = Invoke-Ghcr -Uri "$host_/v2/$repo/blobs/$($man.config.digest)" -Headers @{ Authorization = "Bearer $tok" }
    return [pscustomobject]@{
        Revision = $blob.config.Labels.'org.opencontainers.image.revision'
        Version  = $blob.config.Labels.'org.opencontainers.image.version'
    }
}

# The image set is DERIVED from the compose pins, not listed here. A hardcoded
# list silently stops covering a new first-party image, which is the one thing a
# completeness check must not do. The semver in the pattern is what excludes the
# digest-pinned third-party image (volcengine/openviking).
$pins = @([regex]::Matches((Get-Content 'deploy/client-bundle/compose.prod.yaml' -Raw),
    'ghcr\.io/(?<ns>[A-Za-z0-9._-]+)/(?<repo>[A-Za-z0-9._-]+):(?<tag>\d+\.\d+\.\d+)') |
    ForEach-Object { [pscustomobject]@{ Ns = $_.Groups['ns'].Value; Repo = $_.Groups['repo'].Value; Tag = $_.Groups['tag'].Value } } |
    Sort-Object Ns, Repo -Unique)
if ($pins.Count -gt 0) {
    $derivedRepos = @('openviking-postgres','qm-pacgate-sandbox-local')
    foreach ($repo in $derivedRepos) {
        $pins += [pscustomobject]@{
            Ns = 'jzkk720'
            Repo = $repo
            Tag = $Version
        }
    }
    $pins = @($pins | Sort-Object Ns, Repo -Unique)
}
if ($pins.Count -eq 0) {
    Fail 'could not derive any first-party image pins from compose.prod.yaml'
    Write-Host ''
    Write-Host 'FAILED: the gate would pass vacuously' -ForegroundColor Red
    exit 1
}
Info "derived $($pins.Count) published image(s) from compose.prod.yaml"

$revisions = @{}
$missing = @()
# Images whose absence is a legitimate, designed outcome rather than a partial
# release. NONE: laya-serve is behind compose profile "laya" for client startup
# choice, but it is a REQUIRED release artifact (2026-12-10 decision and the
# build-ghcr.yml manifest check) and is built before any image is pushed.
#
# Verified 2026-11-09: run 42599365629 published all five required images and
# succeeded, and this gate then declined to answer (exit 2) because the opt-in
# image was absent. A gate that cannot bless a complete release is as misleading as
# one that passes an incomplete one.
$optionalImages = @()
# ABSENT and UNREADABLE are different answers, and conflating them silently
# downgrades a real failure to a skip.
#
# Measured 2026-11-14: this gate FAILS on the v0.2.34 tree (two redactor files
# changed after the tag was built). Run through run-all-checks.ps1 while ghcr.io was
# slow, two images timed out, both were counted as "not published yet", and the gate
# exited 2 - which the runner reports as SKIP CANNOT CHECK and does NOT count as a
# failure. The suite then printed "ALL 69 GATES PASSED" over a known-red gate. A
# timeout had turned a provenance defect into missing coverage.
#
# lib/Release-ImageState.ps1 already states the contract this violated: "404 -> tag
# absent ... NOT YET ASSERTABLE; other/transport error -> UNKNOWN; never silently
# read as 'absent'". So 404 stays a skip (that is the genuine release window), and
# anything else is reported as UNKNOWN and FAILS, because a gate that cannot read
# the registry cannot claim the release is coherent.
$unknown = @()
foreach ($p in $pins) {
    $ref = "$($p.Ns)/$($p.Repo):$($p.Tag)"
    $isOptional = $optionalImages -contains $p.Repo
    try {
        $lab = Get-ImageRevisionLabel -Namespace $p.Ns -Repository $p.Repo -Tag $p.Tag
    }
    catch {
        $status = $null
        try { $status = [int]$_.Exception.Response.StatusCode } catch { $status = $null }
        if ($status -eq 404) {
            if ($isOptional) {
                # Reported, never silent: the provenance claim below must not imply
                # the optional image was verified when it was not.
                Info "$ref is not published (opt-in image, continue-on-error) - excluded from the provenance comparison"
            } else {
                $missing += $ref
                Info "$ref is not published (404) - a genuine release-window absence"
            }
        }
        elseif ($isOptional) {
            Info "$ref could not be read ($($_.Exception.Message)) - optional image, excluded"
        }
        else {
            # Not 404: a transport error, a timeout, a 401/403, or a malformed
            # manifest. This is NOT evidence the image is absent.
            $unknown += $ref
            Info "$ref could not be read: $($_.Exception.Message)"
        }
        continue
    }
    if (-not $lab.Revision) {
        Fail "$ref has no org.opencontainers.image.revision label"
        continue
    }
    $revisions[$ref] = $lab.Revision.Substring(0, [Math]::Min(12, $lab.Revision.Length))
    if ($lab.Version -ne $p.Tag) {
        Fail "$ref carries version label '$($lab.Version)' but is pinned as '$($p.Tag)'"
    }
}

# A FAIL must never be downgraded to a skip. Settle the UNKNOWN verdict BEFORE the
# missing-image skip, because Exit-NotYetAssertable terminates the script: doing it
# the other way round would let an unreadable image hide the failures collected
# above. This ordering is the same rule the "settled first and terminally" comment
# below applies to the multi-revision check.
if ($unknown.Count -gt 0) {
    Fail "$($unknown.Count) published image(s) could not be READ, so the release cannot be verified:"
    $unknown | ForEach-Object { Info "  $_" }
    Info 'this is NOT "not published yet" - the registry did not answer. Re-run; if it persists, the release state is unknown, not green.'
    Info 'the run is deliberately FAILED rather than skipped: a skip here would hide any real provenance defect found above.'
}
if ($script:failures -gt 0) {
    Write-Host ''
    Write-Host "FAILED: $($script:failures) provenance defect(s) in the published artifacts" -ForegroundColor Red
    exit 1
}

# A release window legitimately has unpublished images. Decline to answer rather
# than manufacturing a red - the same contract lib/Release-ImageState.ps1 sets.
if ($missing.Count -gt 0) {
    $reason = if ($revisions.Count -eq 0) {
        "no $Version image is published yet ($($missing -join ', ')) - the release tag has not finished building. Publish the tag, wait for build-ghcr.yml, then re-run."
    } else {
        "only part of $Version is published; missing: $($missing -join ', '). A partially-published release cannot be compared to its tag."
    }
    Exit-NotYetAssertable $reason
}

# ---------------------------------------------------------------------------
# 2. The images must all come from ONE build.
# ---------------------------------------------------------------------------

# @(...) is load-bearing: a one-element pipeline yields a bare STRING, and
# `$string[0]` is its first character, not the element. That silently turned
# "afe29654d05" into "a" while still reporting Count = 1.
$distinct = @($revisions.Values | Sort-Object -Unique)
if ($distinct.Count -eq 1) {
    Pass "all $($revisions.Count) published images share one revision ($($distinct[0]))"
} else {
    # Deliberately FAIL, not "cannot check". The artifacts exist and disagree,
    # which is a stronger signal than the release window (where they do not exist
    # yet): a client pulling RIGHT NOW gets a mixed bundle. The message names both
    # readings so a human mid-build is not misled - an active tag build overwrites
    # the packages one at a time and converges, and a set that stays split is a
    # real divergence.
    Fail "published images came from $($distinct.Count) DIFFERENT builds: $(( $revisions.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ', ')"
    Info 'if a tag build is running, the packages are being overwritten one at a time and this converges when it finishes - re-run then'
    Info 'if no build is running, this is a real divergence: a dispatch overwrote some images and not others'
}

# ORDERING IS LOAD-BEARING. A hard FAIL must never be followed by a
# "cannot check" exit, because run-all-checks.ps1 reads exit 2 as SKIP and the
# real defect would disappear from the report - a gate silently downgrading its
# own failure, which is the exact class of bug this whole file is about. So the
# registry verdict is settled first and terminally.
if ($script:failures -gt 0) {
    Write-Host ''
    Write-Host "FAILED: $($script:failures) provenance defect(s) in the published artifacts" -ForegroundColor Red
    exit 1
}

# ---------------------------------------------------------------------------
# 3. The tag must exist and be annotated.
# ---------------------------------------------------------------------------

$tagType = (& git cat-file -t $tag 2>$null)
if ($tagType -ne 'tag') {
    Fail "tag $tag is missing or is not annotated (git cat-file -t -> '$tagType')"
    Write-Host ''
    Write-Host "FAILED: cannot compare the tag to the published artifacts" -ForegroundColor Red
    exit 1
}
Pass "tag $tag exists and is annotated"

$tagCommit = (& git rev-parse "$tag^{commit}" 2>$null)
if ($LASTEXITCODE -ne 0 -or -not $tagCommit) {
    Fail "could not resolve $tag to a commit"
    exit 1
}

# ---------------------------------------------------------------------------
# 4. Everything changed since the built revision must be unable to reach an image.
# ---------------------------------------------------------------------------

$builtRev = $null
if ($distinct.Count -eq 1) { $builtRev = $distinct[0] }
$resolved = $null
if ($builtRev) { $resolved = (& git rev-parse --verify --quiet "$builtRev^{commit}" 2>$null) }

if (-not $resolved) {
    # The revision label is a 40-char SHA in production, but the local-dev
    # fallback is a short/absent one. Not being able to diff is NOT a failed
    # release; say what could not be checked instead of guessing.
    Exit-NotYetAssertable "published revision label '$builtRev' does not resolve to a commit in this clone (label present but truncated/unknown), so the tag-to-artifact file diff cannot be computed."
}

# THE TAG MUST POINT AT THE COMMIT THE IMAGES WERE BUILT FROM.
#
# This assertion was MISSING, and its absence made the file's own headline claim
# false. Everything below diffs `$resolved..HEAD` - the BUILT revision against the
# working tree - and never compares `$tagCommit` to `$resolved`. So a tag sitting on
# some unrelated commit while the images come from a different commit passed, as
# long as nothing image-affecting had changed since the build.
#
# That is precisely the 0.1.28 defect described in this file's header: a dispatch
# moved the artifacts without moving the tag. The header says the tag "must
# identify the artifacts that were actually PUBLISHED", and the code never tested
# it. Measured 2026-11-14 in a throwaway clone: checked out 5956639 (the real build
# commit), moved v0.2.34 to an unrelated later commit, and the tag-vs-artifact
# comparison had nothing to run - the gate's verdict depended entirely on the
# `$resolved..HEAD` diff, not on where the tag pointed.
#
# This matters most for the recommended release path. `workflow_dispatch` publishes
# from whatever commit the branch points at while accepting ANY tag input, so a
# dispatch followed by a forgotten tag is exactly how the two fall out of step.
if ($tagCommit -ne $resolved) {
    Fail "tag $tag peels to $($tagCommit.Substring(0,12)) but the published images were built from $($resolved.Substring(0,12))"
    Info 'the tag does not identify the published artifacts: re-deriving this release from its own tag would build DIFFERENT images.'
    Info "fix: move $tag to $($resolved.Substring(0,12)) and re-run - but only if that revision is an ancestor of the release branch, and never after clients have pulled."
    Info 'a dispatch publishes from the selected ref while accepting any tag input, so verify this pairing before announcing a release.'
} else {
    Pass "tag $tag peels to the same commit the images were built from ($($resolved.Substring(0,12)))"
}

# Fail now rather than continuing to a diff whose base is already known wrong.
if ($script:failures -gt 0) {
    Write-Host ''
    Write-Host "FAILED: $($script:failures) provenance defect(s) in the published artifacts" -ForegroundColor Red
    exit 1
}

# Per-image build inputs, derived from each Dockerfile's `file:` + `context:` in
# build-ghcr.yml. Only paths INSIDE a build context can reach an image.
#
# Read as: a changed file matching one of these is image-affecting.
$contextPrefixes = @(
    'pacgate-ai/',                     # context: pacgate-ai
    'deploy/pacgate-mcp/',             # context: deploy/pacgate-mcp
    'deploy/ocr-service/',             # context: deploy/ocr-service
    # context: '.' for the two deer-flow images - only their COPY sources reach
    # a layer, so a repo-root context does NOT make every file an input.
    'pacgate-adapters/python/pacgate_deerflow_adapter/',
    'deploy/deer-flow-pacgate/config.yaml',
    'deploy/deer-flow-src/frontend/',
    'deploy/frontend-patches/files/',  # CI copies these INTO the frontend context
    # 2026-11-24: the loop-detection and recursion-cap patches that used to be
    # listed here were retired. deer-flow v2.2.0 absorbed both (windowed, per-run
    # keyed tool-frequency guard; recursion_limit clamped against
    # AppConfig.max_recursion_limit). What DOES reach the image from here is
    # listed below.

    # ADDED 2026-11-06 for the 0.2.31 PDF-outline fix. Both are COPY sources in
    # deploy/deer-flow-pacgate/Dockerfile (L91 and L124) and have no bind mount
    # shadowing them, so their content reaches clients ONLY through the image.
    # That makes them the most dangerous kind of build input to leave untracked:
    # the gate's own failure message named them, which is the correct direction
    # for this gate to err in.
    'deploy/client-bundle/patches/deer-flow-file-outline.py',
    'deploy/client-bundle/memory-prompts/memory_update.chat.yaml',
    'deploy/client-bundle/memory-prompts/staleness_review.yaml',
    'deploy/client-bundle/memory-prompts/consolidation.yaml',
    'deploy/client-bundle/memory-prompts/fact_extraction.yaml',
    'deploy/pacgate-pins/pymupdf4llm.constraints.txt'
)

# A Dockerfile is itself a build input even though it is not a COPY source.
$dockerfiles = @(
    'pacgate-ai/Dockerfile',
    'deploy/pacgate-mcp/Dockerfile',
    'deploy/ocr-service/Dockerfile',
    'deploy/deer-flow-pacgate/Dockerfile',
    'deploy/deer-flow-frontend-pacgate/Dockerfile'
)

# ── SHADOWED INPUTS (added 2026-11-01) ───────────────────────────────────────
#
# A file can be a COPY source AND be bind-mounted read-only over the same path in
# both compose lanes. The mount wins at run time, so the file's content reaches
# clients through compose - not through the image - and changing it does NOT
# invalidate the release.
#
# This distinction was missing, and it cost three release tags in one session.
# deploy/pacgate-mcp/ is in $contextPrefixes above (the Dockerfile COPYs
# server.py), so every edit to it failed this gate and demanded a bump. But both
# lanes mount `../pacgate-mcp/server.py:/app/server.py:ro`, and measured on the
# live stack:
#
#     working tree sha256 == running container /app/server.py sha256
#
# The fix was already serving before the bump that claimed to ship it existed.
#
# Image-affecting now requires BOTH that a COPY can reach the file AND that no
# lane mounts it read-only. The mounts are read from the compose files, not
# assumed.
$shadowed = @{}
$mountPattern = '^\s*-\s*(?<src>[^:\s]+):(?<dst>/[^\s:]+):ro\s*$'
foreach ($lane in @('deploy/client-bundle/compose.prod.yaml', 'deploy/client-bundle/compose.bundle.yaml')) {
    if (-not (Test-Path -LiteralPath $lane)) { continue }
    foreach ($line in (Get-Content -LiteralPath $lane)) {
        $m = [regex]::Match($line, $mountPattern)
        if (-not $m.Success) { continue }
        $dst = $m.Groups['dst'].Value
        $src = $m.Groups['src'].Value
        # ${VAR} sources cannot be resolved to a repo path, so they stay unmapped
        # and their files keep counting as image inputs - the conservative side.
        if ($src -match '\$\{') { continue }
        $norm = ($src -replace '^\.\./', 'deploy/') -replace '^\./', 'deploy/client-bundle/'
        if (-not $norm.StartsWith('deploy/')) { continue }
        if (-not $shadowed.ContainsKey($dst)) { $shadowed[$dst] = @() }
        $shadowed[$dst] += $norm
    }
}

function Get-ShadowedPath([string]$file) {
    foreach ($dst in $shadowed.Keys) {
        if ($shadowed[$dst] -contains $file) { return "$file -> $dst" }
    }
    return $null
}

# .dockerignore genuinely narrows the pacgate-ai context (this is what excluded
# the changed pacgate-ai-assets/render.py from the image). Honouring its
# directory prefixes here keeps the gate's report actionable instead of listing
# files that provably cannot be in the context. Only directory-prefix lines are
# handled; a glob it does not understand stays in the report, which is the
# conservative direction - an over-report asks a human to look, an under-report
# hides a break.
$ignoredPrefixes = @()
if (Test-Path 'pacgate-ai/.dockerignore') {
    $ignoredPrefixes = @(Get-Content 'pacgate-ai/.dockerignore' |
        Where-Object { $_ -and $_ -notmatch '^\s*#' } |
        ForEach-Object { $_.Trim().TrimStart('/') } |
        Where-Object { $_ -match '/$' } |
        ForEach-Object { "pacgate-ai/$_" })
}

$changed = @(& git diff --name-only "$resolved..HEAD" 2>$null | Where-Object { $_ })
$affecting = @()
$benign = @()
$shadowedChanges = @()
foreach ($f in $changed) {
    $isInput = $false
    foreach ($p in $contextPrefixes) { if ($f.StartsWith($p)) { $isInput = $true; break } }
    if ($dockerfiles -contains $f) { $isInput = $true }
    if ($isInput) {
        foreach ($ip in $ignoredPrefixes) { if ($f.StartsWith($ip)) { $isInput = $false; break } }
    }
    if ($isInput) {
        # A COPY-reachable file that both lanes bind-mount read-only cannot change
        # the published artifact: the mount shadows the baked copy at run time.
        $sh = Get-ShadowedPath $f
        if ($sh) { $shadowedChanges += $sh; continue }
        $affecting += $f
    }
    else { $benign += $f }
}

Info "checked $($changed.Count) file(s) changed between $($builtRev) and HEAD"

# Self-check (added 2026-10-28). The prefix list above is maintained by hand, so a
# new COPY source in a Dockerfile can silently land in $benign and the gate reports
# PASS while the image really does change. That happened today: the recursion-cap
# patch was classified benign even though the deer-flow Dockerfile COPYs it.
# Re-derive the deer-flow COPY sources from the Dockerfile itself and fail if one
# is missing from the hand-written list, so the list cannot drift unnoticed.
$deerFlowDf = 'deploy/deer-flow-pacgate/Dockerfile'
if (Test-Path $deerFlowDf) {
    $copySources = @(Get-Content -LiteralPath $deerFlowDf |
        Where-Object { $_ -match '^\s*COPY\s' -and $_ -notmatch '--from=' } |
        ForEach-Object { ($_ -replace '^\s*COPY\s+(?:--\S+\s+)*', '').Trim() -split '\s+' | Select-Object -First 1 } |
        Where-Object { $_ -and $_ -notmatch '^\.?/?$' })
    $unlisted = @()
    foreach ($src in $copySources) {
        $norm = $src.TrimStart('./').TrimEnd('/')
        if (-not $norm) { continue }
        $matched = $false
        foreach ($p in $contextPrefixes) {
            if ($norm.StartsWith($p.TrimEnd('/')) -or $p.StartsWith($norm + '/') -or $norm -eq $p.TrimEnd('/')) { $matched = $true; break }
        }
        if (-not $matched) { $unlisted += $src }
    }
    if ($unlisted.Count -gt 0) {
        Fail "the deer-flow Dockerfile COPYs $($unlisted.Count) source(s) this gate does not track, so it cannot tell whether they changed:"
        $unlisted | ForEach-Object { Info "  $_" }
        Info 'add each one to $contextPrefixes above, or move it out of the image build'
    } else {
        Pass "every deer-flow Dockerfile COPY source is tracked as an image input"
    }
}

if ($affecting.Count -gt 0) {
    Fail "$($affecting.Count) file(s) that CAN reach a built image changed after the published revision was built:"
    $affecting | ForEach-Object { Info "  $_" }
    Info 'the tag does not identify the published artifacts: a rebuild from the tag would differ from what clients pull'

    # The remedy depends on WHICH of the two faults this is, and the old text
    # named the wrong one unconditionally.
    #
    # It said "re-point $tag at the commit the images were built from". Measured
    # 2026-11-14 on v0.2.34: the tag ALREADY peels to 5956639fa1c9, which is exactly
    # the revision every published image reports. Following that instruction is a
    # no-op, so an operator reads a red gate with an impossible remedy and learns
    # to ignore the gate - the failure mode this file exists to prevent.
    #
    # The real distinction:
    #   * tag != built revision -> the tag is wrong, re-point it (the 0.1.28 defect,
    #     where a dispatch moved the artifacts without moving the tag).
    #   * tag == built revision -> the tag is RIGHT and the tree has since moved.
    #     Nothing about the tag can fix it; only a NEW release containing the
    #     change can, because the images are immutable build outputs.
    $tagIsBuiltRev = $tagCommit -and ($tagCommit -eq $resolved)
    if ($tagIsBuiltRev) {
        Info "$tag already peels to the built revision ($($builtRev)), so re-pointing it is not the fix and would move a published tag."
        Info 'this is an UNRELEASED change to a shipped artifact: cut a new release containing it, then re-run this gate against the new tag.'
        Info "do not move $tag, do not suppress this gate, and do not bump the version to make it green - see docs/superpowers/decisions/2026-11-08-no-local-release-cut.md"
    }
    else {
        Info "fix: re-point $tag at the commit the images were built from, or rebuild so they match the tag"
        Info "measured: tag peels to $tagCommit, published images report $resolved - these disagree"
    }
} else {
    Pass "no image-affecting file changed between $($builtRev) and HEAD, so the tag still describes the published artifacts"
    # Reported, not hidden: this is the evidence that the diff was read, and it
    # is what lets a reviewer see the judgement rather than trust a count.
    if ($shadowedChanges.Count -gt 0) {
        Info "$($shadowedChanges.Count) COPY-reachable file(s) changed but a compose lane mounts them read-only, so the mount - not the image - carries the change:"
        $shadowedChanges | ForEach-Object { Info "  $_" }
        Info 'these reach clients through install -Update once the lane is re-rendered; no release tag is needed'
    }
    if ($benign.Count -gt 0) {
        Info "$($benign.Count) file(s) changed but cannot reach an image (docs, gates, CI, ignored context):"
        $benign | ForEach-Object { Info "  $_" }
    }
}

# ---------------------------------------------------------------------------
Write-Host ''
if ($script:failures -gt 0) {
    Write-Host "FAILED: $($script:failures) provenance defect(s)" -ForegroundColor Red
    exit 1
}
Write-Host "PASSED: $tag identifies the $($distinct[0]) artifacts clients will pull" -ForegroundColor Green
exit 0
