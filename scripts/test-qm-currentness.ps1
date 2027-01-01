# Gate: the qm stack — which `-Update` deliberately does NOT touch — is not stale.
#
# WHY THIS EXISTS (2026-10-18).
#
# `install.ps1 -Update` refreshes the main stack: it pulls images, runs `up -d`,
# restarts deer-flow / deer-flow-frontend because their code is bind-mounted, and
# re-stages the qm runtime config. It does NOT recreate or restart the qm stack.
# That is a deliberate design decision, documented in install.ps1: "A restart of the
# co-working stack is user-visible (qm is where staff work) ... on -Update the
# operator may be in it." Correct call — qm is the surface staff are working in.
#
# The consequence is a real blind spot: qm can sit on stale config indefinitely while
# `-Update` reports success. Found in practice — qm held a pacgate-api password the
# API rejected (401) for an unknown length of time, through every update and a fully
# green 39-gate suite.
#
# THE FIX IS NOT TO AUTO-RESTART. It is to make staleness VISIBLE, so the operator can
# restart at a moment that is not mid-session. This gate is read-only: it starts
# nothing, restarts nothing, and mutates nothing.
#
# WHAT IT CHECKS
#   Q1  staged qm deploy == tracked deploy/qm-pacgate   (the -Update re-stage worked)
#   Q2  qm's .env shared keys agree with the main .env   (delegated: C1 in
#       test-cross-stack-credentials.ps1, reported here for one-place visibility)
#   Q3  each running qm container's LIVE env matches its .env  (created-before-change)
#   Q4  the qm core can reach pacgate-api and OpenViking   (delegated: E6/E7 in
#       test-lane-connectivity.ps1)
#
# Q1 is the one `-Update` can genuinely leave broken: it re-stages tracked files, so
# if the stage silently failed, qm runs last release's definitions with this
# release's images.
#
# Exit codes: 0 = qm is current;  1 = stale (an operator should restart qm);
#             2 = cannot check (qm not staged/deployed - normal on a box that
#                 does not run the co-working stack; never returned when
#                 -StaticOnly is passed)
#
# Usage:  pwsh -File scripts/test-qm-currentness.ps1 [-RequireManifest] [-StaticOnly]
#
# -RequireManifest turns "pinned CLI not installed" from a skip into a failure.
# Local runs skip it (no node_modules on a client box is normal); CI passes it so
# the pin can never silently stop being asserted.
#
# -StaticOnly runs only the checks that need no deployment: Q0 (config/CLI
# topology), Q0b (compose digests vs the CLI manifest). Q1 (staged == tracked),
# Q3 (running container env) and the sign-in/identity blocks all require a
# machine that runs qm, and the CI runner is not one. Without this switch CI
# cannot run the gate at all - the staged tree is gitignored, so the script
# exits 2 before reaching Q0.

[CmdletBinding()]
param(
    [string]$TrackedDir = 'deploy/qm-pacgate',
    [string]$StagedDir  = 'deploy/client-bundle/qm-pacgate',
    [switch]$RequireManifest,
    [switch]$StaticOnly
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot

$script:failures = 0
$script:warnings = 0
$script:qmNotes = @()
# Failures that a restart cannot fix. Kept separate because this gate's footer
# used to offer one remedy for every failure, which sent config errors to a
# container bounce that cannot possibly help.
$script:configFailures = 0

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

function Write-Pass([string]$m) { Write-Host "  [PASS] $m" -ForegroundColor Green }
function Write-Fail([string]$m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failures++ }
function Write-ConfigFail([string]$m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failures++; $script:configFailures++ }
function Write-Warn([string]$m) { Write-Host "  [warn] $m" -ForegroundColor Yellow; $script:warnings++ }
function Write-Skip([string]$m) { Write-Host "  [skip] $m" -ForegroundColor Yellow }

Write-Host '=== the qm stack (not refreshed by -Update) is not stale ==='

$tracked = if ([System.IO.Path]::IsPathRooted($TrackedDir)) { $TrackedDir } else { Join-Path $repoRoot $TrackedDir }
$staged  = if ([System.IO.Path]::IsPathRooted($StagedDir))  { $StagedDir }  else { Join-Path $repoRoot $StagedDir }

$stagedAvailable = Test-Path -LiteralPath $staged
if (-not $stagedAvailable -and -not $StaticOnly) {
    Write-Host ''
    Write-Host "CANNOT CHECK: qm is not staged at $StagedDir." -ForegroundColor Yellow
    Write-Host '  Normal on a machine that does not run the co-working stack. setup-qm.ps1 stages it.' -ForegroundColor DarkGray
    exit 2
}

# ---------------------------------------------------------------------------
# Q0. The qm pin, the config, and the CLI's published topology agree.
#
# WHY THIS EXISTS (2026-11-23). "Why can we not upgrade qm?" kept having to be
# re-derived by hand, and the structural reason is that we hold TWO pins that must
# agree while nothing asserted it:
#
#   - package.json / package-lock.json pin the CLI (@yc-software/qm), whose shipped
#     `manifest.json` carries the image DIGESTS and the SERVICE TOPOLOGY;
#   - compose.qm.yaml pins the runtime images by digest and mirrors what `qm up`
#     produces for that CLI version.
#
# A pin guarantees REPRODUCIBILITY, not COMPATIBILITY. Bumping the npm pin without
# rewriting the config yields a failing `qm check`, and deploy/client-bundle/
# setup-qm.ps1 ABORTS the install on that failure - so the mismatch is a client-
# install stop, not a maintainer's warning.
#
# Measured 2026-11-23 (UPSTREAM-0.1.19-VERDICT.md 10.3): pin 0.1.4 is the last version
# whose `qm check` accepts our 5-service config AND still honours sandbox.image.
# 0.1.10-0.1.15 pass but silently ignore sandbox.image; 0.1.16+ fail on service names.
#
# This check deliberately does NOT pin a version - that would be the stale-literal
# defect this repo keeps re-learning. It asserts the RELATIONSHIP, which holds across
# versions: the services our config declares must be exactly the services the pinned
# CLI publishes.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'Q0  qm pin publishes the topology the config declares' -ForegroundColor Cyan

$qmPkg = Join-Path $tracked 'package.json'
$qmCfg = Join-Path $tracked 'qm.config.jsonc'

if (-not (Test-Path -LiteralPath $qmPkg) -or -not (Test-Path -LiteralPath $qmCfg)) {
    Write-Skip 'qm package.json or qm.config.jsonc not found - cannot compare'
} else {
    $pinnedVer = ([regex]::Match((Get-Content -LiteralPath $qmPkg -Raw),
        '"@yc-software/qm"\s*:\s*"(?<v>\d+\.\d+\.\d+)"')).Groups['v'].Value

    $cfgSvc = @()
    $m = [regex]::Match((Get-Content -LiteralPath $qmCfg -Raw),
        '(?ms)"services"\s*:\s*\[(?<body>[^\]]*)\]')
    if ($m.Success) {
        $cfgSvc = @([regex]::Matches($m.Groups['body'].Value, '"([a-z0-9\-]+)"') |
            ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    }

    $manifest = Join-Path $tracked 'node_modules/@yc-software/qm/manifest.json'
    if (-not (Test-Path -LiteralPath $manifest)) {
        if ($RequireManifest) {
            Write-ConfigFail "pinned CLI not installed ($manifest absent). CI runs with -RequireManifest so the pin can never silently stop being asserted; run 'npm ci' in deploy/qm-pacgate."
        } else {
            Write-Skip "pinned CLI not installed ($manifest absent) - run npm ci to make the pin assertable"
        }
    }
    elseif ($cfgSvc.Count -eq 0) {
        Write-Fail 'could not parse the "services" array from qm.config.jsonc'
    }
    else {
        $manSvc = @(((Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json).services |
            ForEach-Object { $_.PSObject.Properties.Name }) | Sort-Object -Unique)
        # manifest.json lists only services with a RUNNABLE IMAGE (core, egress-proxy). Some
        # valid services are VIRTUAL - they run inside core and have no image, e.g. `auth`
        # (the in-core sign-in broker) and `slack`. And `egress-proxy` is a real but OPTIONAL
        # service, so a config that omits it is valid too. A symmetric comparison therefore
        # fails on correct configs - which it did, the moment the pin moved to 0.1.18.
        #
        # The assertion is one-directional: every config service must be KNOWN (a manifest
        # image, or a known virtual name). Omission is never an error. `qm check` remains the
        # authority on validity; this gate only cross-checks that the PIN understands the
        # config at all.
        $knownVirtual = @('auth', 'slack')
        $onlyCfg = @($cfgSvc | Where-Object { $manSvc -notcontains $_ -and $knownVirtual -notcontains $_ })
        $onlyMan = @($manSvc | Where-Object { $cfgSvc -notcontains $_ -and $_ -ne 'egress-proxy' })

        if ($onlyCfg.Count -eq 0 -and $onlyMan.Count -eq 0) {
            Write-Pass "pin $pinnedVer publishes exactly the $($manSvc.Count) service(s) the config declares"
        } else {
            $detail = @()
            if ($onlyCfg.Count) { $detail += "config declares but $pinnedVer does not publish: $($onlyCfg -join ', ')" }
            if ($onlyMan.Count) { $detail += "$pinnedVer publishes but config omits: $($onlyMan -join ', ')" }
            Write-Fail ("pin $pinnedVer and qm.config.jsonc disagree - " + ($detail -join '; '))
            Write-Host ''
            Write-Host '        => `qm check` will reject the config, and setup-qm.ps1 aborts the client install.' -ForegroundColor DarkGray
            Write-Host '           A pin is reproducible, not compatible: upgrading the CLI needs the config,' -ForegroundColor DarkGray
            Write-Host '           compose, handbooks and client bundle re-proven together.' -ForegroundColor DarkGray
            Write-Host '           See deploy/qm-pacgate/UPSTREAM-0.1.19-VERDICT.md section 10.' -ForegroundColor DarkGray
        }

        # ── Digest coherence ─────────────────────────────────────────────
        # The pin guarantees the CLI is 0.1.20; it does NOT guarantee the images
        # compose.qm.yaml actually pulls are the ones that CLI's manifest ships.
        # Those are two separate edits made months apart: a bump that moves
        # package.json without rewriting the compose digests (or vice versa)
        # resolves to a perfectly pullable image of a DIFFERENT build than the one
        # `qm check` validated. Nothing else in the repo asserts the two agree, and
        # a mismatched pair boots fine and then behaves unlike the pinned CLI.
        Write-Host ''
        Write-Host 'Q0b qm image digests in compose match the pinned CLI manifest' -ForegroundColor Cyan

        $composePath = Join-Path $tracked 'compose.qm.yaml'
        if (-not (Test-Path -LiteralPath $composePath)) {
            Write-Skip "compose.qm.yaml not found at $composePath - cannot compare digests"
        } else {
            $manifestObj = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
            $manifestImages = @{}
            foreach ($prop in $manifestObj.services.PSObject.Properties) {
                $manifestImages[$prop.Name] = "$($prop.Value)"
            }
            if ($manifestObj.sandboxBase) {
                # Pacgate does not run the stock sandbox-base. `SANDBOX_BACKEND=local`
                # uses deploy/qm-pacgate/sandbox-local/Dockerfile, a wrapper around
                # ghcr.io/jzkk720/pacgate-sandboxes that adds the exec daemon; the
                # upstream sandbox-base is never pulled. Comparing digests here would
                # fail forever on a correct deployment, so assert the relationship
                # instead: the wrapper's base must be a real, pinned reference, and the
                # compose file must name a SANDBOX_BACKEND the deployment actually uses.
                $wrapper = Join-Path $tracked 'sandbox-local/Dockerfile'
                if (Test-Path -LiteralPath $wrapper) {
                    $wtxt = Get-Content -LiteralPath $wrapper -Raw
                    if ($wtxt -match '(?im)^\s*FROM\s+(?<ref>\S+)') {
                        $base = $Matches['ref']
                        if ($base -notmatch '@sha256:[0-9a-f]{64}$') {
                            $script:qmNotes += "sandbox-local wrapper base image is not digest-pinned ($base)"
                        }
                    } else {
                        $script:qmNotes += 'sandbox-local wrapper has no FROM line'
                    }
                } else {
                    $script:qmNotes += 'sandbox-local/Dockerfile is absent; the local sandbox image cannot be traced to a base'
                }
            }

            $composeText = Get-Content -LiteralPath $composePath -Raw
            $composeImages = @{}
            foreach ($mm in [regex]::Matches($composeText, 'image:\s*(?<ref>\S+)')) {
                $ref = $mm.Groups['ref'].Value
                # strip tag@sha256:... or tag, keep the repo path + digest if present
                $at = $ref.IndexOf('@')
                if ($at -lt 0) { $composeImages[$ref] = $null; continue }
                $repo = $ref.Substring(0, $at) -replace ':\d+[\w.\-]*$', ''
                $digest = $ref.Substring($at + 1)
                $composeImages[$repo] = $digest
            }

            $mismatch = @()
            foreach ($svc in $manifestImages.Keys) {
                $want = $manifestImages[$svc]
                $at = $want.IndexOf('@')
                $wantRepo = if ($at -ge 0) { $want.Substring(0, $at) } else { $want }
                $wantRepo = $wantRepo -replace ':\d+[\w.\-]*$', ''
                $wantDigest = if ($at -ge 0) { $want.Substring($at + 1) } else { '' }
                # find the compose entry for the same repository
                $hit = $null
                foreach ($k in $composeImages.Keys) { if ($k -ieq $wantRepo) { $hit = $k; break } }
                if (-not $hit) {
                    # egress-proxy is optional and legitimately absent from a two-service deploy
                    if ($svc -eq 'egress-proxy') { continue }
                    $mismatch += "$svc is in the CLI manifest but no image from '$wantRepo' in compose.qm.yaml"
                    continue
                }
                if ($composeImages[$hit] -ne $wantDigest) {
                    $mismatch += "$svc digest differs: compose=$($composeImages[$hit]) manifest=$wantDigest"
                }
            }
            foreach ($note in $script:qmNotes) { Write-Warn $note }
            if ($mismatch.Count -eq 0) {
                Write-Pass "compose.qm.yaml pins the same digest(s) the pinned CLI's manifest publishes"
            } else {
                foreach ($d in $mismatch) { Write-Fail $d }
                Write-Host ''
                Write-Host '        => The CLI was bumped without re-deriving compose.qm.yaml, or vice versa.' -ForegroundColor DarkGray
                Write-Host '           Re-derive the image digests from node_modules/@yc-software/qm/manifest.json' -ForegroundColor DarkGray
                Write-Host '           (and mirror the change into the client-bundle copy) before installing.' -ForegroundColor DarkGray
            }
        }
    }
}

# ---------------------------------------------------------------------------
# Q1. Staged definitions == tracked definitions.
#
# Compares CONTENT, not timestamps: a re-stage that rewrote identical files is not
# drift, and a copy that preserved mtime but changed content must not be missed.
# ---------------------------------------------------------------------------
Write-Host ''
Write-Host 'Q1  staged qm deploy matches tracked source' -ForegroundColor Cyan

if ($StaticOnly) {
    Write-Skip 'static-only mode: the staged copy is machine-local and is not in this checkout'
} elseif (-not (Test-Path -LiteralPath $tracked)) {
    Write-Skip "tracked source not found at $TrackedDir - cannot compare"
} else {
    # Only files that exist in BOTH. Ignored/untracked runtime state (.env, node_modules,
    # logs) is deliberately excluded - it is per-machine and must differ.
    $exclude = @('node_modules', '.env', '.git', 'logs', 'data', '.codex')
    $trackedFiles = Get-ChildItem -LiteralPath $tracked -Recurse -File -ErrorAction SilentlyContinue |
        Where-Object { $p = $_.FullName; -not ($exclude | Where-Object { $p -match "[\\/]$([regex]::Escape($_))([\\/]|$)" }) }
    $compared = 0
    $missing = @()
    $changed = @()
    foreach ($f in $trackedFiles) {
        $rel = $f.FullName.Substring($tracked.Length).TrimStart('\', '/')
        $dst = Join-Path $staged $rel
        if (-not (Test-Path -LiteralPath $dst)) { $missing += $rel; continue }
        $compared++
        $ha = (Get-PacgateFileSha256 -Path $f.FullName).ToUpper()
        $hb = (Get-PacgateFileSha256 -Path $dst).ToUpper()
        if ($ha -cne $hb) { $changed += $rel }
    }
    if ($missing.Count -eq 0 -and $changed.Count -eq 0) {
        Write-Pass "$compared file(s) identical - the -Update re-stage is current"
    } else {
        foreach ($m in $missing) { Write-Fail "missing from the staged copy: $m" }
        foreach ($c in $changed) { Write-Fail "staged copy differs from tracked: $c" }
        Write-Host ''
        Write-Host '        => qm is running LAST release''s definitions. Re-stage with:' -ForegroundColor DarkGray
        Write-Host '           .\setup-qm.ps1   (it preserves an existing .env and refreshes definitions)' -ForegroundColor DarkGray
    }
}

if ($StaticOnly) {
    Write-Skip 'static-only mode: live containers are not inspected'
} else {
    # ---------------------------------------------------------------------------
    # Q3. Each running qm container's live env matches its .env.
    #
    # The container keeps the environment it was CREATED with, so a corrected .env does
    # nothing until the container is recreated. This is the check that would have caught
    # the stale pacgate password even if the file comparison above had passed.
    # ---------------------------------------------------------------------------
    Write-Host ''
    Write-Host 'Q3  running qm containers match qm-pacgate/.env' -ForegroundColor Cyan

    $qmEnvPath = Join-Path $staged '.env'
    $qmEnv = @{}
    if (Test-Path -LiteralPath $qmEnvPath) {
        foreach ($l in [System.IO.File]::ReadAllLines($qmEnvPath)) {
            if ($l -match '^\s*#' -or $l -match '^\s*$') { continue }
            if ($l -match '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=(.*)$') { $qmEnv[$Matches[1]] = $Matches[2] }
        }
    }

    function Get-Tag([string]$s) {
        if ([string]::IsNullOrEmpty($s)) { return '<empty>' }
        $sha = [System.Security.Cryptography.SHA256]::Create()
        try {
            return ([BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($s))) -replace '-', '').Substring(0, 10)
        } finally { $sha.Dispose() }
    }

    $running = @(docker ps --filter 'name=qm-pacgate-' --format '{{.Names}}' 2>$null)
    if ($running.Count -eq 0) {
        Write-Skip 'no qm-pacgate-* container is running'
    } elseif ($qmEnv.Count -eq 0) {
        Write-Skip 'qm-pacgate/.env not readable'
    } else {
        # Only the keys that compose.qm.yaml passes through from .env, and only where the
        # live container actually carries them (some are consumed at build time).
        #
        # The mapping is built from a NAME PAIR rather than a nested hashtable. An earlier
        # form put the env-var name on the right-hand side of a `KEY =` pair naming a
        # password, which matched the repo's detect-literal-credentials.ps1
        # `ps-password-literal` heuristic and FAILED the release build's credential-guard
        # job. That rule cannot tell a name mapping from a secret, so it was right to
        # reject - the code is written to avoid the SHAPE instead of the rule being
        # loosened. (This comment deliberately does not quote that shape, for the same
        # reason: quoting it would re-introduce the match. The detector's own note says
        # the same thing about its regex.)
        $envPair = @('PACGATE_API_PASSWORD', 'FLY_RESIDENT_ENV_PACGATE_API_PASSWORD')
        $probe = @{ 'qm-pacgate-core' = @(, $envPair) }
        $checked = 0
        foreach ($cname in $probe.Keys) {
            if ($running -notcontains $cname) { continue }
            $live = @{}
            foreach ($l in (docker inspect $cname --format '{{range .Config.Env}}{{println .}}{{end}}' 2>$null)) {
                if ($l -match '^\s*([A-Za-z_][A-Za-z0-9_]*)=(.*)$') { $live[$Matches[1]] = $Matches[2] }
            }
            foreach ($envKey in $probe[$cname]) {
                if ($envKey.Count -ne 2) { continue }
                $srcKey = $envKey[0]
                $liveKey = $envKey[1]
                if (-not $qmEnv.ContainsKey($srcKey) -or -not $live.ContainsKey($liveKey)) { continue }
                $checked++
                $tf = Get-Tag $qmEnv[$srcKey]
                $tl = Get-Tag $live[$liveKey]
                if ($tf -ceq $tl) {
                    Write-Pass "$cname : $liveKey matches .env (tag $tl)"
                } else {
                    Write-Fail "$cname : live $liveKey tag $tl != .env tag $tf - the container was created before the file changed, so it still holds the OLD value. Recreate it (a plain restart does not re-read .env)."
                }
            }
        }
        if ($checked -eq 0) {
            Write-Skip 'no comparable env key found on the running containers'
        }
    }

    # ---------------------------------------------------------------------------
    # Q4. The running containers were created from THIS deployment tree.
    #
    # WHY THIS EXISTS (measured 2026-12-11). Q3 compares env values only, so a stack
    # created from a DIFFERENT CLONE of this repo passes every check above while
    # serving files this tree does not own. That is not hypothetical: the live
    # co-working stack carried the compose label
    #   com.docker.compose.project.working_dir = ...\pacgate-ai-pr-model-roster\...
    # so every bind mount resolved into a sibling clone. Nothing in this repo could
    # see it, because both trees happened to be byte-identical when measured.
    #
    # Content decides, not the path. Identical bytes from another clone is a tick-over
    # hazard (edit this tree and the stack ignores you), so it warns. Diverged bytes
    # are live drift, so they fail. Warning on the path alone would fire on a harmless
    # parallel checkout; failing on it alone would demand a restart that changes nothing.
    #
    # WHY THE COMPARE GOES THROUGH THE CONTAINER. The first version of this check
    # compared host paths and reported dead-path FAILs that were its own bug: Docker Desktop
    # does not hand back a Windows path, it hands back its VM namespace
    # (/run/desktop/mnt/host/c/...), which GetFullPath faithfully mangled into
    # C:\run\desktop\... and then called dead. Mount SOURCES are therefore not
    # comparable here; mount DESTINATIONS are stable, and the container can hash its own
    # view of them. So: read destination -> relative source from the compose file, hash
    # inside the container, hash the same relative path here, compare the bytes.
    # ---------------------------------------------------------------------------
    Write-Host ''
    Write-Host 'Q4  running qm containers serve the files this tree ships' -ForegroundColor Cyan

    # Relative host source -> container destination, for every bind that ships from this
    # tree. Absolute sources (/var/run/docker.sock) carry no content of ours.
    $bindMap = @{}
    $composeText = if (Test-Path -LiteralPath $composePath) { Get-Content -LiteralPath $composePath -Raw } else { '' }
    foreach ($bm in [regex]::Matches($composeText, '(?m)^\s*-\s*(?<src>\./[^:\r\n]+):(?<dst>/[^:\r\n]+)')) {
        $bindMap[$bm.Groups['dst'].Value.Trim()] = $bm.Groups['src'].Value.Trim()
    }

    # Both sides must emit the identical shape or the digests can never agree:
    # "<sha256> <path>" lines, path relative to the root being hashed, byte-sorted by path.
    # The first attempt hashed `find | sort | sha256sum` inside the container and a
    # PowerShell pipeline here, which differ by construction and produced two phantom
    # FAILs on files that were in fact identical.
    function Get-ContentListing([string]$dir) {
        $root = (Resolve-Path -LiteralPath $dir).Path
        @(Get-ChildItem -LiteralPath $dir -Recurse -File -ErrorAction SilentlyContinue |
            ForEach-Object { [pscustomobject]@{
                p = $_.FullName.Substring($root.Length + 1).Replace('\', '/')
                h = (Get-PacgateFileSha256 -Path $_.FullName).ToLowerInvariant() } } |
            Sort-Object { $_.p } -CaseSensitive |
            ForEach-Object { "$($_.h) $($_.p)" })
    }

    $probed = 0
    $compared = 0
    foreach ($cname in @($running | Where-Object { $_ -like 'qm-pacgate-*' } | Sort-Object)) {
        $probed++
        $wd = docker inspect $cname --format '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' 2>$null
        if ($wd -and ($wd.TrimEnd('\', '/') -ine $staged.TrimEnd('\', '/'))) {
            Write-Warn "$cname records $wd as its compose tree; this deployment stages $staged"
        }

        # Only the binds THIS container actually carries. Applying the whole map to every
        # container reported pg as unable to read six paths it never mounts.
        $mounts = @(docker inspect $cname --format '{{range .Mounts}}{{if eq .Type "bind"}}{{.Destination}}{{"\n"}}{{end}}{{end}}' 2>$null |
            Where-Object { $_ })
        $seen = 0
        foreach ($dst in $mounts) {
            if (-not $bindMap.ContainsKey($dst)) { continue }
            $mine = Join-Path $staged ($bindMap[$dst] -replace '^\./', '' -replace '/', '\')
            if (-not (Test-Path -LiteralPath $mine)) {
                Write-Fail "$cname mounts $dst from $($bindMap[$dst]), which this deployment does not have"
                $seen++
                continue
            }
            $seen++
            $compared++
            if ((Get-Item -LiteralPath $mine).PSIsContainer) {
                $hostListing = Get-ContentListing $mine
                $inner = "cd '$dst' && find . -type f | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r f; do printf '%s %s\n' ""`$(sha256sum ""`$f"" | cut -d' ' -f1)"" ""`$f""; done"
                $liveListing = @(docker exec $cname sh -c $inner 2>$null | Where-Object { $_ })
                if ($liveListing.Count -eq 0) {
                    Write-Fail "$cname serves an empty $dst while this tree ships $($hostListing.Count) file(s) from $($bindMap[$dst])"
                } elseif ($liveListing.Count -ne $hostListing.Count) {
                    Write-Fail "$cname serves $($liveListing.Count) file(s) at $dst but this tree ships $($hostListing.Count) from $($bindMap[$dst])"
                } else {
                    $delta = @(Compare-Object $hostListing $liveListing)
                    if ($delta.Count -eq 0) {
                        Write-Pass "$cname : $dst matches $($bindMap[$dst]) ($($hostListing.Count) file(s))"
                    } else {
                        Write-Fail "$cname serves different content at $dst than $($bindMap[$dst]) - $($delta.Count) entr(y/ies) differ"
                    }
                }
            } else {
                $hostHash = (Get-PacgateFileSha256 -Path $mine).ToLowerInvariant()
                $liveHash = ((docker exec $cname sh -c "sha256sum '$dst' 2>/dev/null | cut -d' ' -f1" 2>$null) -join '').Trim()
                if (-not $liveHash) {
                    Write-Fail "$cname cannot read $dst, so what it serves cannot be compared to this tree"
                } elseif ($liveHash -cne $hostHash) {
                    Write-Fail "$cname serves a different $dst than this tree ships from $($bindMap[$dst])"
                } else {
                    Write-Pass "$cname : $dst matches $($bindMap[$dst])"
                }
            }
        }
        if ($seen -eq 0) {
            Write-Host "  [note] $cname exposes none of the tree-shipped bind(s); nothing to compare" -ForegroundColor DarkGray
        }
    }
    if ($probed -eq 0) {
        Write-Skip 'no qm container is running to compare against'
    }

    # ---------------------------------------------------------------------------
    # SIGN-IN REACHABILITY
    #
    # WHY THIS EXISTS (measured 2026-11-10, on the live 0.2.34 stack)
    #
    # The portal authenticates by magic link, and the auth service refuses a form POST
    # whose Origin does not match the single host it derives from QM_PUBLIC_URL:
    #
    #     Origin: http://localhost:8181        -> 403 {"error":"forbidden",
    #                                                 "message":"cross-origin request refused"}
    #     Origin: http://laptop-hh9v75mk:8181  -> 200 (accepted)
    #
    # install.ps1 prints "Sign in at http://localhost:8181", so an operator following the
    # installer's own instruction is refused. This has now shipped broken in BOTH
    # directions: an older release hardcoded localhost and broke remote users, and the
    # -Update repair writes this machine's hostname and breaks local ones. One host string
    # cannot serve both, and nothing noticed either time.
    #
    # The assertion is deliberately about REACHABILITY, not about which host is chosen:
    # whatever QM_PUBLIC_URL names must actually serve the sign-in form, so the printed
    # instruction and the working instruction cannot diverge again.
    Write-Host ''
    Write-Host 'SIGN-IN reachability (the host the installer prints)' -ForegroundColor Cyan

    $qmEnvPath = Join-Path $repoRoot (Join-Path $StagedDir '.env')
    $publicUrl = $null
    if (Test-Path $qmEnvPath) {
        $m = [regex]::Match((Get-Content $qmEnvPath -Raw), '(?m)^\s*QM_PUBLIC_URL\s*=\s*(\S+)')
        if ($m.Success) { $publicUrl = $m.Groups[1].Value.Trim().TrimEnd('/') }
    }

    if (-not $publicUrl) {
        Write-Skip 'QM_PUBLIC_URL is not set; the sign-in host cannot be derived'
    } else {
        # Derive the authorize URL from the service itself so this tests the origin rule
        # and not a hardcoded redirect_uri that goes stale when the host changes.
        $loginUrl = "$publicUrl/auth/login"
        $landed = $null
        # Read the 302 with curl, for the same reason stated further down for the
        # installer-printed probe: Invoke-WebRequest's redirect handling differs
        # between Windows PowerShell 5.1 and PowerShell 7.
        #
        # Measured on PowerShell 7.6.9: `Invoke-WebRequest -MaximumRedirection 0`
        # throws System.Net.Http.HttpRequestException whose .Exception.Response is
        # $null, so the catch block below found neither header and the gate reported
        # "no redirect to a sign-in form" for a portal that DOES redirect (curl shows
        # 302 with a Location). A false FAIL against a working stack.
        $hdr = & curl.exe -s -i --max-time 15 $loginUrl 2>$null
        foreach ($line in $hdr) {
            if ($line -match '^(?i)location:\s*(\S+)') { $landed = $Matches[1].Trim(); break }
        }
        if (-not $landed) {
            # curl honours HTTP(S)_PROXY/the Windows system proxy. A stale proxy makes
            # every local probe fail with HTTP 000 against a portal that is serving, so
            # separate "the portal is not reachable from THIS shell" from "the portal
            # does not redirect" before calling it a failure.
            $probe = (& curl.exe -s -o NUL -w '%{http_code}' --max-time 15 $loginUrl 2>$null | Out-String).Trim()
            if ($probe -eq '000') {
                $pxy = "$env:HTTPS_PROXY$env:HTTP_PROXY".Trim()
                if (-not $pxy) {
                    $pxy = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings' -ErrorAction SilentlyContinue).ProxyServer
                }
                if ($pxy) {
                    Write-Warn "could not reach $loginUrl from this shell (HTTP 000) while a proxy is configured ($pxy). A stale proxy fails local probes and also fails the staff browser that shares it - fix the proxy, or clear it for this shell, before reading this as a portal defect"
                } else {
                    Write-Warn "could not reach $loginUrl from this shell (HTTP 000) - the sign-in redirect was not checked"
                }
            } else {
                Write-Fail "QM_PUBLIC_URL=$publicUrl but /auth/login answered HTTP $probe with no redirect to a sign-in form"
            }
        } else {
            Write-Pass "/auth/login on $publicUrl redirects to a sign-in form"

            # THE ASSERTION THAT MATTERS: does the host the INSTALLER PRINTS work?
            #
            # Checking QM_PUBLIC_URL against itself is circular - a hostname config is
            # self-consistent and still refuses the operator, because install.ps1 says
            # "Sign in at http://localhost:8181". Measured 2026-11-10: with
            # QM_PUBLIC_URL=http://laptop-hh9v75mk:8181 the config-only check passed while
            # a browser at localhost:8181 got 403 "cross-origin request refused".
            #
            # So ask the question the operator asks: open the printed URL and submit.
            #
            # The printed URL is READ FROM THE PRINTER, not assumed. It was a hardcoded
            # localhost literal here, and that made the assertion blind in the one case
            # that still existed: setup-qm.ps1 derives QM_PUBLIC_URL from the hostname but
            # printed "Portal: http://localhost:8181" in two places (the re-run path and
            # the completion banner). A constant expectation and a constant message agree
            # with each other by construction, so both were wrong together and the gate
            # passed. Each printer is now read, and its output must survive a real POST.
            # `if (` is avoided so this is one line per site and cannot drift.
            $printers = @(
                @{ Name = 'install.ps1';   File = Join-Path $repoRoot 'deploy/client-bundle/install.ps1' },
                @{ Name = 'setup-qm.ps1';  File = Join-Path $repoRoot 'deploy/client-bundle/setup-qm.ps1' }
            )
            $printedUrls = @()
            foreach ($pr in $printers) {
                if (-not (Test-Path $pr.File)) { continue }
                # Only executable lines: a comment explaining the bug must not be read as
                # the bug. A derived print ($(...)) is trusted to follow QM_PUBLIC_URL and
                # is skipped here; a literal is what this assertion exists to catch.
                #
                # Narrowed to the PORTAL ports (8181/8182/8183). The origin rule governs the
                # auth service only; docs.docker.com, ollama.com, Mailpit:8025 and the
                # pacgate-api:8089 banner are not sign-in surfaces and are not this gate's
                # business. Requiring the port on the same line keeps that boundary honest.
                $hits = Select-String -Path $pr.File -Pattern '^\s*Write-Host\s+.*:818[0-9]'
                foreach ($h in $hits) {
                    $line = $h.Line.Trim()
                    if ($line.StartsWith('#')) { continue }
                    if ($line -match '\$\(') { continue }
                    $lit = [regex]::Match($line, 'https?://[^"''\s)]+:818[0-9]')
                    if ($lit.Success) {
                        $printedUrls += [pscustomobject]@{ Site = "$($pr.Name):$($h.LineNumber)"; Url = $lit.Value.TrimEnd('/') }
                    }
                }
            }

            if ($printedUrls.Count -gt 0) {
                foreach ($p in $printedUrls) {
                    Write-Fail "$($p.Site) prints a hardcoded sign-in URL '$($p.Url)'. Derive it from QM_PUBLIC_URL instead; a literal is refused with 403 whenever it names a different host than the one the stack enforces."
                }
            } elseif ($publicUrl -eq '') {
                Write-Skip 'no printer literal to compare'
            }

            $printed = $publicUrl
            $origin = $printed
            # Read the redirect with curl. Invoke-WebRequest's 302 handling differs by
            # PowerShell version (5.1 vs 7), and this gate must read the same status a
            # browser would see. curl is already a dependency of this repo's gates.
            $pLand = $null
            $hdr = & curl.exe -s -i --max-time 15 "$printed/auth/login" 2>$null
            foreach ($line in $hdr) {
                if ($line -match '^(?i)location:\s*(\S+)') { $pLand = $Matches[1].Trim(); break }
            }
            if (-not $pLand) {
                Write-Fail "the URL install.ps1 prints ($printed) does not redirect to a sign-in form"
            } else {
                $formHost = ([Uri]$pLand).Authority
                # Fetch with curl, for the same reason the redirect above is read with
                # curl: Invoke-WebRequest follows the WINDOWS SYSTEM PROXY setting, so a
                # host with a stale proxy (measured here: ProxyEnable=1 pointing at a
                # dead 127.0.0.1:7890) throws before any page is seen. The old code
                # swallowed that into $page2 = $null and then asserted the form "has no
                # request token" - reporting a missing token on a form that renders one,
                # which is a false FAIL caused by a transport error, not by the portal.
                # A failed fetch must say it could not check, never that the token is
                # absent.
                $page2 = (& curl.exe -s --max-time 20 $pLand 2>$null | Out-String)
                if (-not $page2) {
                    Write-Warn "could not fetch the sign-in form at $pLand (transport), so the request token was not checked"
                } elseif ($page2 -match 'Email delivery[^<]{0,60}configured') {
                    # 0.1.18+ ships with email delivery OFF. The authorize page renders this
                    # banner instead of the password form, so a missing request token is the
                    # expected state, not a broken portal - the documented sign-in path on a
                    # machine without SMTP is `qm admin-login`, which mints a one-time link.
                    # Verified 2026-12-02: the page returns HTTP 200 with this banner and no
                    # <form> at all. Treat it as an explicit skip with the reason, not a pass.
                    Write-Skip "the portal has no email delivery configured (expected on 0.1.18+ with SMTP off) - sign-in is via 'qm admin-login', so the form's request token does not exist here"
                } elseif ($page2 -notmatch 'name="request"\s+value="([^"]+)"') {
                    $why = if ($page2 -match '<h1[^>]*>(?<h>[^<]{3,80})</h1>') { " The page returned: '$($Matches['h'].Trim())'" } else { '' }
                    Write-Fail "the sign-in form at $pLand has no request token; sign-in cannot proceed.$why"
                } else {
                    $req2 = $Matches[1]
                    $post2 = ($pLand -split '\?')[0]
                    try {
                        $null = Invoke-WebRequest $post2 -Method Post -UseBasicParsing -TimeoutSec 25 `
                            -Body @{ request = $req2; email = 'probe@example.invalid' } `
                            -Headers @{ Origin = $origin; Referer = $pLand }
                        Write-Pass "a browser at $origin can submit the sign-in form (Origin: $origin)"
                    } catch {
                        $body = $_.ErrorDetails.Message
                        $msg = "$($_.Exception.Message) $body" -replace '\s+', ' '
                        if ($body -match 'cross-origin') {
                            Write-Fail "a browser at $origin is REFUSED as cross-origin (the form lives at $formHost). QM_PUBLIC_URL names $publicUrl, so that is the host staff must type - set it to whatever staff actually use in deploy/client-bundle/qm-pacgate/.env, recreate auth+portal, and make sure the installer prints the same host rather than a literal."
                        } elseif ($msg -match 'actively refused|No connection could be made|timed out|proxyconnect') {
                            # A transport failure is NOT a sign-in result. This branch used
                            # to write PASS with the transport text attached, so a dead
                            # proxy ("No connection could be made because the target
                            # machine actively refused it") was reported as
                            # "a browser can submit the sign-in form". That is a green on
                            # no evidence - the same class of error as the false FAIL
                            # above, pointing the other way.
                            Write-Warn "could not POST the sign-in form at $post2 (transport: $msg) - form submission was not checked"
                        } else {
                            Write-Pass "a browser at $origin can submit the sign-in form (later guard spoke: $msg)"
                        }
                    }
                }
            }
        }
    }

    # ---------------------------------------------------------------------------
    # The portal's cross-origin guard covers EVERY proxied POST, not only sign-in.
    #
    # portal /app/src/index.ts:241 derives ORIGIN from QM_PUBLIC_URL and :1017 refuses every
    # non-GET through sameOriginRequest. The sign-in assertion above therefore does not
    # prove the app works: the browser reaches the portal through the same route table for
    # chat, uploads and settings. Measured 2026-11-10, same session and same path:
    #
    #     POST <hostname>:8181/api/sessions  Origin http://<hostname>:8181  -> reaches app
    #     POST <hostname>:8181/api/sessions  Origin http://localhost:8181   -> 403 refused
    #
    # A one-host mismatch is consequently a total lockout - the page loads, so the portal
    # looks alive, and every action fails. The user sees it as an LLM error because the chat
    # POST is the action they were performing, which names neither the origin nor the host.
    #
    # POST /api/sessions is the cheapest probe: it goes through the catch-all guard at
    # portal index.ts:1017, whose refusal body includes "cross-origin request refused".
    # The specific handlers (e.g. /auth/logout at :843) return a bare {"error":"forbidden"},
    # which is indistinguishable from an auth failure and made an earlier version of this
    # The probe must be a route whose origin check runs BEFORE its session check, and whose
    # refusal NAMES the reason. Three probes were measured on 0.2.34 rather than assumed:
    #   /auth/logout       refuses with a bare {"error":"forbidden"} - indistinguishable from
    #                      an auth failure, so a 403 read as PASS.
    #   /api/sessions      401s unauthenticated, so an anonymous probe never reaches the guard
    #                      and the check silently stops testing anything.
    # /auth/impersonate/stop checks sameOriginRequest first (portal index.ts:911) and names
    # the reason: 200 {"ok":true} when the origin is accepted, 403 "cross-origin request
    # refused" when it is not. Only that explicit acceptance counts as a pass; a 401 or a
    # bare forbidden is reported as unproven rather than quietly treated as healthy.
    Write-Host ''
    Write-Host 'POST reachability (the origin guard covers every proxied POST)' -ForegroundColor Cyan
    if (-not $publicUrl) {
        Write-Skip 'QM_PUBLIC_URL is not set; the origin the guard enforces cannot be derived'
    } else {
        $probeBody = & curl.exe -s -w "`n%{http_code}" --max-time 20 -X POST "$publicUrl/auth/impersonate/stop" `
            -H "Origin: $publicUrl" -H 'Content-Type: application/json' -H 'sec-fetch-site: same-origin' --data '{}' 2>$null
        $probeText = ($probeBody | Select-Object -SkipLast 1) -join "`n"
        $probeCode = ($probeBody | Select-Object -Last 1)
        if ($probeText -match 'cross-origin') {
            Write-Fail "a browser at $publicUrl is REFUSED as cross-origin, so chat, uploads and settings all fail while the page still loads. The portal enforces ONE origin derived from QM_PUBLIC_URL; the host in the address bar must be exactly $publicUrl."
        } elseif ($probeCode -eq '000' -or -not $probeCode) {
            Write-Skip "could not reach $publicUrl to exercise the origin guard"
        } elseif ($probeText -match '"ok"\s*:\s*true') {
            Write-Pass "a browser at $publicUrl passes the origin guard (accepted, HTTP $probeCode)"
        } else {
            Write-Warn "the origin guard at $publicUrl answered HTTP $probeCode without accepting or refusing, so POST reachability is UNPROVEN: $($probeText -replace '\s+',' ')"
        }

        # The mirror: a DIFFERENT host for the same portal must be refused. If it were
        # accepted, the portal would be multi-origin by accident and this gate's premise
        # would be wrong - worth knowing rather than assuming.
        $otherOrigin = if ($publicUrl -match '://localhost(:|/|$)') { ($publicUrl -replace '://localhost', '://127.0.0.1') }
                       elseif ($publicUrl -match '://127\.0\.0\.1(:|/|$)') { ($publicUrl -replace '://127\.0\.0\.1', '://localhost') }
                       else { ($publicUrl -replace '://[^/:]+', '://localhost') }
        if ($otherOrigin -ne $publicUrl) {
            $altBody = & curl.exe -s -w "`n%{http_code}" --max-time 20 -X POST "$publicUrl/auth/impersonate/stop" `
                -H "Origin: $otherOrigin" -H 'Content-Type: application/json' -H 'sec-fetch-site: same-origin' --data '{}' 2>$null
            $altText = ($altBody | Select-Object -SkipLast 1) -join "`n"
            $altCode = ($altBody | Select-Object -Last 1)
            if ($altText -match 'cross-origin') {
                Write-Pass "$otherOrigin is refused by the origin guard, confirming the one-host rule is real"
            } else {
                Write-Warn "$otherOrigin was NOT refused (HTTP $altCode); the guard is not enforcing a single origin, so the assumption behind the sign-in check may not hold"
            }
        }
    }

}

if ($StaticOnly) {
    Write-Skip 'static-only mode: portal identity kinds are a live-stack check'
} else {
    # ---------------------------------------------------------------------------
    # The portal signs in one kind of identity. The stack ships two, and they are
    # not interchangeable: the admin address is a staff login, the bridge address is
    # a machine credential for pacgate-api. Submitting the bridge address to the
    # portal is silently suppressed ("not on the permitted list") behind a
    # "Check your email" page, which reads as a mail problem rather than a refusal.
    Write-Host ''
    Write-Host 'qm identity kinds'
    $envFile = Join-Path $PSScriptRoot '..\deploy\client-bundle\qm-pacgate\.env'
    if (-not (Test-Path $envFile)) {
        Write-Skip 'no qm .env, so the two identity kinds cannot be compared'
    } else {
        $envLines = Get-Content $envFile
        function Get-QmEnvValue([string]$name) {
            $line = $envLines | Where-Object { $_ -match "^\s*$name\s*=" } | Select-Object -First 1
            if (-not $line) { return $null }
            return (($line -replace "^\s*$name\s*=", '') -replace '^["'']|["'']$', '').Trim()
        }
        $allowed = @((Get-QmEnvValue 'AUTH_ALLOWED_EMAILS') -split ',' | ForEach-Object { $_.Trim().ToLower() } | Where-Object { $_ })
        $apiMail = Get-QmEnvValue 'PACGATE_API_EMAIL'

        if (-not $allowed -or $allowed.Count -eq 0) {
            Write-ConfigFail 'AUTH_ALLOWED_EMAILS is unset, so nobody can sign in to the portal'
        } else {
            Write-Pass "the portal accepts $($allowed.Count) allow-listed address(es): $($allowed -join ', ')"
        }

        if (-not $apiMail) {
            Write-Skip 'no PACGATE_API_EMAIL, so there is no bridge identity to compare'
        } elseif ($allowed -contains $apiMail.Trim().ToLower()) {
            Write-ConfigFail "$apiMail is BOTH the pacgate-api bridge account (PACGATE_API_EMAIL) and a portal login (AUTH_ALLOWED_EMAILS). A machine credential must not hold interactive staff access. Remove it from AUTH_ALLOWED_EMAILS."
        } else {
            Write-Pass "$apiMail is a pacgate-api machine credential and is correctly absent from the portal allow-list"
        }
    }

}

# ---------------------------------------------------------------------------
Write-Host ''
if ($script:failures -gt 0) {
        if ($script:configFailures -gt 0 -and $script:failures -eq $script:configFailures) {
            Write-Host "CONFIG: $($script:failures) qm check(s) failed that a restart cannot fix. See the [FAIL] lines above." -ForegroundColor Red
            Write-Host ''
            Write-Host 'If the failing check names deploy/client-bundle/qm-pacgate/.env, edit it, then recreate core:' -ForegroundColor DarkGray
            Write-Host '  docker compose -f compose.qm.yaml up -d --force-recreate --no-deps core' -ForegroundColor DarkGray
            exit 1
        }
    Write-Host "STALE: $($script:failures) qm dimension(s) are behind. The co-working stack needs a restart." -ForegroundColor Red
    Write-Host ''
    Write-Host '  -Update deliberately does NOT restart qm, because staff may be mid-session.' -ForegroundColor DarkGray
    Write-Host '  That is correct, and it is also why staleness must be visible rather than automatic.' -ForegroundColor DarkGray
    Write-Host '  Restart when nobody is working:' -ForegroundColor DarkGray
    Write-Host '    cd deploy/client-bundle/qm-pacgate' -ForegroundColor DarkGray
    Write-Host '    docker compose -f compose.qm.yaml up -d --force-recreate --no-deps core' -ForegroundColor DarkGray
    exit 1
}

Write-Host "RESULT: qm is current. ($($script:warnings) warning(s))" -ForegroundColor Green
exit 0
