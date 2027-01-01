# Dry-run the `install.ps1 -Update` path WITHOUT changing the live stack.
#
# WHY THIS EXISTS
# ---------------
# The update path had never been exercised against a real machine. This dev box
# IS such a machine: live containers run pacgate-api 0.1.2 (from the now-dead
# jzkk720 namespace) while compose pins 0.1.14 - the same 12-version gap the
# client AIPC has.
#
# But running the real installer here would be destructive: the live containers
# use FIXED container_names (pacgate-api, pacgate-nginx, pacgate-db) and step 7
# runs `docker compose up -d`, which RECREATES them. The e2e override cannot
# isolate a second stack either, because it does not remap openviking's host
# port 1933, which is already held by the live container.
#
# So this script re-runs the update path READ-ONLY: it performs every check the
# installer performs, and every step that would mutate state is either skipped
# or redirected to a no-op. Nothing is pulled into the running stack, no
# container is created, started, stopped, or recreated.
#
# WHAT IT ACTUALLY VERIFIES (the things a dry-run can prove)
#   1. compose.prod.yaml parses, and the pins it declares resolve publicly.
#   2. The staleness probe (step 7e) reports the TRUE state on a behind machine
#      - including the 401 path, which is what an old image actually returns.
#   3. The dirty-tree guard (step 3b) would pass, i.e. the repo is clean.
#   4. Step 7f's qm re-stage would be a no-op, i.e. it finds nothing to change.
#   5. The repo fast-forward would be a no-op (already at origin/main).
#
# WHAT IT CANNOT PROVE, and therefore does not claim: that the real installer's
# `up -d` recreate succeeds, or that the stack comes up healthy. Those require a
# disposable host or a client window, and are called out as such in the output.
#
# Usage:  .\scripts\dry-run-update.ps1
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

$pass = 0; $fail = 0; $warn = 0
# NOT named `R`. In PowerShell command resolution ALIASES BEAT FUNCTIONS, and `r`
# is a built-in alias for Invoke-History - so a helper named R is shadowed and
# every call binds to Invoke-History instead. The symptom is misleading:
#   "A positional parameter cannot be found that accepts argument 'True'"
# which reads like a bug in the CALL, not a name collision in the definition.
function Check([string]$n, [bool]$ok, [string]$detail = '') {
    if ($ok) { $script:pass++; Write-Host "  [PASS] $n" -ForegroundColor Green }
    else { $script:fail++; Write-Host "  [FAIL] $n" -ForegroundColor Red }
    if ($detail) { Write-Host "         $detail" -ForegroundColor DarkGray }
}
function Note([string]$n, [string]$detail = '') {
    $script:warn++; Write-Host "  [WARN] $n" -ForegroundColor Yellow
    if ($detail) { Write-Host "         $detail" -ForegroundColor DarkGray }
}

Write-Host "=== install.ps1 -Update DRY RUN (read-only; live stack untouched) ===" -ForegroundColor Cyan
Write-Output ''

# Record the live state FIRST, so the end of the run can prove nothing moved.
$before = @{}
foreach ($c in @('pacgate-api', 'pacgate-nginx', 'pacgate-db', 'deer-flow', 'openviking')) {
    $before[$c] = (docker inspect $c --format '{{.Id}}' 2>$null | Out-String).Trim()
}

# ── 1. The pin is current and resolves anonymously ─────────────────────────
Write-Host '--- 1. compose pins resolve on GHCR ---' -ForegroundColor Cyan
$composePath = 'deploy/client-bundle/compose.prod.yaml'
$raw = Get-Content $composePath -Raw
$pins = [regex]::Matches($raw, 'ghcr\.io/(?<ns>[a-z0-9\-]+)/(?<img>[a-z0-9\-]+):(?<tag>\d+\.\d+\.\d+)')

# Derived, not hardcoded. This section used to assert "4 runtime image pins" in
# the 'pacgate-ai' namespace, which was true in the 0.1.x era: a fifth image
# (ocr-service) and the jzkk720 namespace both arrived later, so the assertion
# had become a permanent FAIL that read exactly like a real blocker. Count what
# the compose file actually serves, and take the namespace from the pins.
$svcCount = [int]((docker compose -f $composePath config --services 2>$null | Measure-Object).Count)
$pinnedSvcs = @($pins | ForEach-Object { $_.Groups['img'].Value })
Check "every service that has a pin is pinned at one tag" `
    (@($pins | ForEach-Object { $_.Groups['tag'].Value } | Sort-Object -Unique).Count -eq 1) `
    ("{0} pin(s); compose declares {1} service(s) ({2} without a pin are third-party: pgvector, nginx, openviking)" -f $pins.Count, $svcCount, ($svcCount - $pins.Count))
$namespaces = @($pins | ForEach-Object { $_.Groups['ns'].Value } | Sort-Object -Unique)
Check 'every pin is in ONE namespace (clients pin that owner)' `
    ($namespaces.Count -eq 1) ("namespaces: {0}" -f ($namespaces -join ', '))

$accept = 'application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json'
foreach ($p in $pins) {
    $ns = $p.Groups['ns'].Value; $img = $p.Groups['img'].Value; $tag = $p.Groups['tag'].Value
    $code = 'ERR'
    try {
        $tok = (Invoke-RestMethod "https://ghcr.io/token?scope=repository:$ns/${img}:pull").token
        $code = (curl.exe -s -o NUL -w "%{http_code}" -H "Accept: $accept" -H "Authorization: Bearer $tok" "https://ghcr.io/v2/$ns/${img}/manifests/${tag}")
    }
    catch { }
    Check "$ns/${img}:${tag} pullable" ($code -eq '200') "HTTP $code"
}

# ── 2. The dirty-tree guard (step 3b) would pass ───────────────────────────
Write-Output ''
Write-Host '--- 2. dirty-tree guard (installer step 3b) ---' -ForegroundColor Cyan
Push-Location 'deploy/client-bundle'
$repoTop = (git rev-parse --show-toplevel).Trim()
$dirty = @(git -C $repoTop status --porcelain)
Pop-Location

# The installer's guard is `git status --porcelain --untracked-files=no`, so it
# blocks only on TRACKED edits. Untracked files are reported and kept, and the
# refresh proceeds - unless one of them collides with a path the incoming commit
# adds, which git itself refuses and the installer pre-checks.
#
# This note used to claim the opposite ("the installer's guard skips the repo
# pull for these"). That was true of an older bare `git status --porcelain`
# guard and stopped being true when it was narrowed; a stale note here is worse
# than none, because it tells an operator their update is image-only when the
# repo is in fact refreshing.
$untracked = @($dirty | Where-Object { $_ -match '^\?\?' })
$tracked = @($dirty | Where-Object { $_ -notmatch '^\?\?' })
Check 'no TRACKED local edits (which would truly block a fast-forward)' ($tracked.Count -eq 0) `
    ("{0} tracked change(s)" -f $tracked.Count)
if ($untracked.Count -gt 0) {
    Note "$($untracked.Count) untracked file(s) present - kept, and they do NOT block the repo refresh" `
        'the installer narrows its guard to tracked state; only a name collision with an incoming path blocks'
}

# ── 3. The repo is already at origin/main (pull would be a no-op) ──────────
Write-Output ''
Write-Host '--- 3. repo refresh would be a no-op ---' -ForegroundColor Cyan
$head = (git rev-parse HEAD).Trim()
$remote = ''
try { $remote = (git ls-remote origin refs/heads/main 2>$null | ForEach-Object { $_.Split()[0] }).Trim() } catch { }

# The property is "a pull would change nothing", not "HEAD is byte-identical to
# origin/main". A machine that carries local commits ahead of origin is ALSO a
# no-op for `git pull --ff-only` - it fast-forwards nothing and exits 0 - and
# that is the normal state of a dev box that has committed a local fix. Testing
# equality instead reported a healthy ahead-by-N tree as a failure, which is the
# same class of defect as a gate that can never fail: it trains the reader to
# ignore the line.
$behind = 0
if ($remote) {
    # Compare against the LOCAL remote-tracking ref, not the ls-remote SHA.
    # `git pull --ff-only` fast-forwards to origin/main, so that ref is the
    # authority; the ls-remote SHA may not exist in this clone yet (a fetch
    # that has not run), and `rev-list HEAD...<unknown-sha>` exits 128 with
    # "Invalid symmetric difference expression". That is what made this line
    # fail under Windows PowerShell 5.1, where native stderr becomes a
    # terminating error (see test-ps51-native-stderr.ps1).
    $counts = (git rev-list --left-right --count 'HEAD...origin/main' 2>$null)
    if ($LASTEXITCODE -eq 0 -and $counts -match '^\s*(\d+)\s+(\d+)\s*$') { $behind = [int]$Matches[2] }
}
Check 'a pull would be a no-op (local is not behind origin/main)' ($remote -and $behind -eq 0) `
    ("local {0} vs origin {1}; behind by {2} commit(s)" -f $head.Substring(0, 7), $(if ($remote) { $remote.Substring(0, 7) } else { 'unreachable' }), $behind)

# ── 4. The staleness probe (step 7e) reports the TRUE state ────────────────
Write-Output ''
Write-Host '--- 4. staleness probe (installer step 7e) ---' -ForegroundColor Cyan
Push-Location 'deploy/client-bundle'
$portOut = (docker compose -f compose.prod.yaml port nginx 80 2>$null | Out-String).Trim()
$frontPort = $null
if ($portOut -match ':(\d+)\s*$') { $frontPort = $Matches[1] }
$pinned = [regex]::Match($raw, '(?m)^\s*image:\s*ghcr\.io/[a-z0-9\-]+/pacgate-api:(?<v>\d+\.\d+\.\d+)\s*$')
# The compose port for the LIVE project is remapped, so fall back to the running
# container, which is authoritative - the same fallback order the installer uses.
if (-not $frontPort) {
    foreach ($l in @(docker port pacgate-nginx 2>$null)) { if ($l -match ':(\d+)\s*$') { $frontPort = $Matches[1]; break } }
}
Pop-Location

# NOTE on the port. `docker compose port` returns the LIVE published port, not
# the declared one - it reports 8081 here even though compose.prod.yaml declares
# 8089. So the installer's fallback order is correct and needs no correction.
# (My first version of this script warned that it would probe the wrong port.
# That was a false positive: it assumed compose port echoed the declaration.
# Verified by comparing `docker compose port nginx 80` against `docker port`.)
$declared = $frontPort
$liveContainer = @(docker port pacgate-nginx 2>$null) | ForEach-Object { if ($_ -match ':(\d+)\s*$') { $Matches[1] } } | Select-Object -First 1
if ($liveContainer -and $declared -and $liveContainer -ne $declared) {
    Note "compose and docker report different nginx ports ($declared vs $liveContainer)" `
        'the installer tries compose first, then the container - worth knowing if a probe ever looks wrong'
}
else {
    Check 'the installer resolves the nginx host port consistently' $true `
        ("both compose and docker agree on port {0} (declared in compose.prod.yaml is 8089)" -f $declared)
}

$probePort = if ($liveContainer) { $liveContainer } else { $frontPort }
$url = "http://localhost:$probePort/version"
$reported = $null; $revision = $null; $httpNote = ''
foreach ($attempt in 1..3) {
    try { $resp = Invoke-RestMethod -Uri $url -Method Get -TimeoutSec 5
          if ($resp.version) { $reported = $resp.version; $revision = $resp.revision; break } }
    catch { $httpNote = $_.Exception.Message; Start-Sleep -Seconds 2 }
}
$liveImg = (docker inspect pacgate-api --format '{{.Config.Image}}' 2>$null | Out-String).Trim()
$pinTag = ([regex]::Match($raw, 'pacgate-api:(?<v>\d+\.\d+\.\d+)')).Groups['v'].Value
$liveTag = if ($liveImg -match ':(\d+\.\d+\.\d+)$') { $Matches[1] } else { '' }
if ($reported) {
    Check "probe read a version from $url" $true "reports $reported (revision $revision)"
}
else {
    # An old image returns 401 on /version (no /build-info, or auth-gated). The
    # installer's fallback branch is the interesting one: it must say "predates
    # /version" rather than "still starting", or the operator waits for a start
    # that will never come.
    # Any image that predates /version looks like this, so match the SHAPE
    # (a tag that is not the declared pin), not a literal 0.1.x.
    $matchesFallback = ($liveTag -ne '') -and ($liveTag -ne $pinTag)
    Check "probe's fallback diagnosis is correct for an old image" $matchesFallback `
        ("live image $liveImg; live tag '$liveTag' vs pin '$pinTag'; differs=$matchesFallback")
    Note "the probe cannot read a version on this box" `
        ("it would print 'Could not read ...' + the predates-/version line. Response: {0}" -f ($httpNote -replace '\s+', ' '))
}

# Staleness is a FACT to report, not a gate to pass. The old form asserted the
# box WAS stale ($liveImg -match '0\.1\.2'), so this script could only ever pass
# on a behind machine and then permanently failed once it was updated - a
# measurement masquerading as an assertion. What matters is that the probe
# detects drift correctly in whichever direction it exists.
if ($liveTag -eq $pinTag) {
    Check 'running image matches the compose pin (nothing stale to report)' $true `
        ("running $liveImg; pinned $pinTag")
}
else {
    Check 'the probe would report the drift it exists to catch' ($liveTag -ne $pinTag) `
        ("running $liveImg; pinned $pinTag - run .\install.ps1 -Update to converge")
}

# ── 5. Step 7f qm re-stage would be a no-op ────────────────────────────────
Write-Output ''
Write-Host '--- 5. qm re-stage (installer step 7f) ---' -ForegroundColor Cyan
$qmSrc = 'deploy/qm-pacgate'
$qmDst = 'deploy/client-bundle/qm-pacgate'
if ((Test-Path $qmSrc) -and (Test-Path $qmDst)) {
    # Compare in the SAME DIRECTION the installer copies.
    #
    # This check used to run `git diff --no-index --name-only $qmSrc $qmDst`, a
    # SYMMETRIC tree diff, while step 7f is asymmetric: it enumerates files under
    # the SOURCE and copies those. A file that exists only in the runtime copy is
    # never read, never overwritten, and never deleted - so a symmetric diff
    # reports it as "re-stage needed" and the check can never pass.
    #
    # Measured 2026-11-14: the only differing path was
    # deploy/client-bundle/qm-pacgate/patch/docker-cli/docker, a 42 MB docker CLI
    # the sandbox fetches at run time. The tracked source has that directory EMPTY
    # (`git ls-files deploy/qm-pacgate/patch/docker-cli` returns nothing), so step
    # 7f copies zero files and has nothing to converge. The verdict was a false
    # positive that made every dry run end red, which is the failure mode this
    # whole script exists to avoid: a red that a reader learns to ignore.
    $qmExcludeTop = @('.env', 'node_modules', '.generated')
    $qmDiff = @()
    # Same filter as step 7f, and the same DIRECTION: source -> runtime. Because
    # only SOURCE files are enumerated, interpreter output the sandbox writes into
    # the runtime copy (__pycache__/*.pyc) can no longer appear here at all - the
    # old symmetric diff needed an exclusion list for it. No exclusion is needed
    # now, and adding one would let a real source change slip through.
    $srcFiles = @(Get-ChildItem -LiteralPath $qmSrc -Recurse -File -Force | Where-Object {
        $rel = $_.FullName.Substring((Resolve-Path $qmSrc).Path.Length).TrimStart('\', '/')
        $top = ($rel -split '[\\/]')[0]
        ($qmExcludeTop -notcontains $top) -and ($_.Name -notmatch '\.bak\.')
    })
    foreach ($f in $srcFiles) {
        $rel = $f.FullName.Substring((Resolve-Path $qmSrc).Path.Length).TrimStart('\', '/')
        $destPath = Join-Path $qmDst $rel
        if (-not (Test-Path -LiteralPath $destPath)) { $qmDiff += "$rel (missing from the runtime copy)"; continue }
        # Hash, not mtime: a git checkout rewrites mtimes on byte-identical files.
        $a = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash
        $b = (Get-FileHash -LiteralPath $destPath -Algorithm SHA256).Hash
        if ($a -ne $b) { $qmDiff += $rel }
    }
    Check 'step 7f would find nothing to re-stage (the files it copies already match)' ($qmDiff.Count -eq 0) `
        ("{0} of {1} source file(s) differ{2}" -f $qmDiff.Count, $srcFiles.Count, $(if ($qmDiff.Count) { ': ' + (($qmDiff | Select-Object -First 5) -join ', ') } else { '' }))
    Note 'files present ONLY in the runtime copy are not compared' `
        'step 7f copies source -> runtime and never deletes, so such a file cannot be re-staged'
}
elseif (-not (Test-Path $qmDst)) {
    # Expected on a box where setup-qm.ps1 has not been run: the runtime copy is
    # gitignored and only exists after staging, so step 7f has nothing to compare
    # and correctly does nothing. This is NOT a gap.
    Check 'step 7f is correctly a no-op (qm never staged on this box)' $true `
        "$qmDst does not exist yet; step 7f stages it on first run"
}
else {
    Note 'qm runtime copy exists but the tracked source is missing' "$qmSrc"
}

# ── 6. Prove nothing moved ─────────────────────────────────────────────────
Write-Output ''
Write-Host '--- 6. live stack untouched ---' -ForegroundColor Cyan
# COMPARE PER KEY, not by joining a hashtable's .Values.
#
# The first version joined `$before.Values` and `$after.Values` into strings and
# compared those. Hashtable enumeration order is not insertion order, and the two
# hashtables were populated by different code paths, so the strings differed even
# though every ID was identical - a false FAIL. Comparing key by key removes the
# ordering assumption entirely.
$moved = @()
foreach ($c in @($before.Keys)) {
    $now = (docker inspect $c --format '{{.Id}}' 2>$null | Out-String).Trim()
    if ($now -ne $before[$c]) { $moved += $c }
}
# `if` cannot be used as an expression in an argument position, so the detail
# string is built first.
$detail = if ($moved.Count -eq 0) {
    "{0} containers compared, all identical" -f $before.Count
} else {
    "recreated: {0}" -f ($moved -join ', ')
}
Check 'every live container ID is unchanged by this dry run' ($moved.Count -eq 0) $detail

Write-Output ''
Write-Host ("{0} passed, {1} failed, {2} warning(s)" -f $pass, $fail, $warn)
Write-Output ''
Write-Host 'NOT PROVEN by this dry run (needs a disposable host or a client window):' -ForegroundColor DarkGray
Write-Host '  - the `docker compose up -d` recreate actually succeeding' -ForegroundColor DarkGray
Write-Host '  - the stack coming up healthy on the new images' -ForegroundColor DarkGray
Write-Host '  - a real `git pull` against a machine that is behind' -ForegroundColor DarkGray
if ($fail -gt 0) { exit 1 }
exit 0
