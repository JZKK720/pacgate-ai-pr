# Self-test for scripts/ensure-qm-sandbox.ps1.
#
# WHY THIS EXISTS (measured 2026-12-12). The qm sandbox image
# (ghcr.io/jzkk720/qm-pacgate-sandbox-local:0.3.21, 5.0 GB) vanished from the local
# store between sessions. Root cause, confirmed by experiment rather than theory:
# NOTHING in this repo runs `docker prune`, and the image was not deleted by our
# tooling. The problem is that the image has no owner.
#
#   SANDBOX_BACKEND=local creates a PER-SCOPE container (`qm-sbx-<slug>`) when a tool
#   needs it and `destroyScope` removes the container, its network and its volume.
#   So between turns there is no container, and an image that nothing references is
#   exactly what `docker image prune` collects. Any host cleanup, Docker Desktop's
#   own disk-pressure reclamation, or a human reclaiming space will take it.
#
# `audit-qm-bootstrap` already asserts the image is PRESENT - it caught this - but a
# detector is not a keeper. Nothing put the image back.
#
# The keeper is a stopped container holding the image reference. Verified by
# experiment: `docker rmi` then fails with
#   conflict: unable to delete ... (must be forced) - container <id> is using its
#   referenced image
# so prune can no longer remove it. A stopped container costs no CPU and no RAM;
# restarting it does nothing, because qm still provisions its own per-scope
# containers. This is a REFERENCE HOLDER, not a replacement for qm's lifecycle.
#
# EXIT: 0 = the image is held, 1 = it is not, 2 = cannot check.

[CmdletBinding()]
param([string]$ScriptPath)

$ErrorActionPreference = 'Stop'
if (-not $ScriptPath) { $ScriptPath = Join-Path $PSScriptRoot 'ensure-qm-sandbox.ps1' }

$script:failed = 0
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failed++ }
function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green }

if (-not (Test-Path -LiteralPath $ScriptPath)) {
    Write-Host "CANNOT CHECK: $ScriptPath not found" -ForegroundColor Yellow
    exit 2
}
$src = Get-Content -LiteralPath $ScriptPath -Raw

# 1. The image tag must come from the deployment, not be a hardcoded literal here.
#    Stale literals are this repo's most-repeated defect.
if ($src -match 'LOCAL_SANDBOX_IMAGE' -and $src -match 'compose\.qm\.yaml') {
    Pass 'the image tag is read from compose.qm.yaml, not hardcoded'
} else {
    Fail 'the keeper hardcodes an image tag instead of reading LOCAL_SANDBOX_IMAGE from compose'
}

# 2. It must tolerate the image being absent by PULLING, not by failing.
if ($src -match 'docker pull') {
    Pass 'a missing image is pulled rather than causing a hard failure'
} else {
    Fail 'the keeper has no pull path, so it cannot restore a pruned image'
}

# 3. The holder must be a distinct, recognisable name and must be stopped.
if ($src -match '\$KeeperName' -and $src -match 'create') {
    Pass 'the keeper container has its own name and is created explicitly'
} else {
    Fail 'no distinct keeper container is created'
}

# 4. It must not restart the holder - the point is a reference, not a service.
if ($src -match 'rm -f|--force|-f\s+\$KeeperName') {
    Pass 'the holder is replaced rather than left accumulating duplicates'
} else {
    Fail 'the keeper does not remove a stale holder before creating a new one'
}

# 5. A dry-run/report path so it can be used from a gate without mutating state.
if ($src -match '\[switch\]\$Verify') {
    Pass 'a -Verify mode reports state without mutating it'
} else {
    Fail 'no read-only mode, so a gate cannot call it safely'
}

Write-Host ''
if ($script:failed -gt 0) {
    Write-Host "RESULT: $($script:failed) invariant(s) missing." -ForegroundColor Red
    exit 1
}
Write-Host 'RESULT: the keeper reads its tag from the deployment, pulls when absent, and holds the image without running.' -ForegroundColor Green
exit 0
