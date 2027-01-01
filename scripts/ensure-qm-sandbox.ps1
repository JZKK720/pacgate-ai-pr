# Keep the qm sandbox image from being pruned by giving it an owner.
#
# WHY THIS EXISTS (measured 2026-12-12). The 5.0 GB image
# `ghcr.io/jzkk720/qm-pacgate-sandbox-local:0.3.21` disappeared from the local store
# between sessions. The investigation is more interesting than the fix, because the
# obvious suspect was innocent:
#
#   * Nothing in this repo runs `docker prune`. Searched install.ps1, setup-qm.ps1,
#     every gate and every update path: no prune, no `image rm`, no `rmi`. The
#     deletion was NOT ours.
#   * The image had no owner. SANDBOX_BACKEND=local provisions a container per scope
#     (`qm-sbx-<slug>`) on demand and `destroyScope` removes the container, its
#     network and its volume. Between turns, qm holds nothing, so the image is
#     unreferenced - and an unreferenced image is precisely what Docker Desktop's
#     own disk reclamation, a host cleanup, or a human reclaiming space will collect.
#
# So this is not "someone pruned it". It is "nothing was holding it". The same
# distinction as the JWT: the defect is the absence of an owner, not the presence of
# an enemy.
#
# THE FIX IS A REFERENCE, NOT A SERVICE. A stopped container keeps the image alive:
#
#   docker rmi <image>  ->  conflict: unable to delete ... (must be forced) -
#                           container <id> is using its referenced image
#
# verified by experiment. The holder runs nothing, costs no CPU or RAM, and does not
# interfere with qm - qm still creates and destroys its own per-scope containers. If
# someone does `rmi --force`, the holder is removed with the image and this script
# restores both on the next run.
#
# `audit-qm-bootstrap` asserts the image is PRESENT. That is a detector. This is the
# keeper, and it is the difference between noticing the drift and preventing it.
#
# EXIT: 0 = the image is held, 1 = could not establish the holder, 2 = cannot check.

[CmdletBinding()]
param(
    [string]$StagedDir = '',
    # Report only. Safe to call from a gate.
    [switch]$Verify,
    [string]$KeeperName = 'qm-sandbox-image-keeper'
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $StagedDir) { $StagedDir = Join-Path $repo 'deploy/client-bundle/qm-pacgate' }

function CannotCheck($m) {
    Write-Host "CANNOT CHECK: $m" -ForegroundColor Yellow
    exit 2
}
function Ok($m) { Write-Host "  [PASS] $m" -ForegroundColor Green }
function Bad($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red }

# Windows PowerShell 5.1 turns native stderr (e.g. `docker image inspect` on an
# image that has not been pulled yet printing "No such image") into a TERMINATING
# NativeCommandError whenever $ErrorActionPreference = 'Stop' - even with `2>$null`.
# install.ps1 calls `& $keeper` IN-PROCESS under $ErrorActionPreference='Stop', so
# that error killed the entire `install.ps1 -Update` before QM reconcile, sandbox
# pull and health checks (reproduced live on Windows PowerShell 5.1.26100 during
# the 0.3.32 upgrade). All docker probes below run under ErrorActionPreference
# Continue and return structured results by $LASTEXITCODE.
function Invoke-DockerCapture {
    param([string[]]$DockerArgs)
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $out = & docker @DockerArgs 2>&1 | ForEach-Object { "$_" }
        return @{ Code = $LASTEXITCODE; Text = ($out -join "`n").Trim() }
    } finally {
        $ErrorActionPreference = $prev
    }
}

function Invoke-DockerSilent {
    param([string[]]$DockerArgs)
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $null = & docker @DockerArgs 2>&1
        return $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
}

Write-Host '=== qm sandbox image is held so a prune cannot collect it ==='

$compose = Join-Path $StagedDir 'compose.qm.yaml'
if (-not (Test-Path -LiteralPath $compose)) {
    CannotCheck "no compose.qm.yaml at $compose (qm is not staged on this machine)"
}

$text = Get-Content -LiteralPath $compose -Raw
$m = [regex]::Match($text, 'LOCAL_SANDBOX_IMAGE:\s*\$\{LOCAL_SANDBOX_IMAGE:-([^}]+)\}')
if (-not $m.Success) {
    CannotCheck 'compose.qm.yaml does not declare LOCAL_SANDBOX_IMAGE, so the tag cannot be resolved'
}
$image = $m.Groups[1].Value.Trim()
Write-Host "  image: $image" -ForegroundColor DarkGray

function Get-Holder {
    $r = Invoke-DockerCapture @('ps', '-a', '--filter', "name=^/$KeeperName$", '--format', '{{.ID}}')
    if ($r.Code -eq 0 -and $r.Text) { return ($r.Text -split "`n" | Select-Object -First 1).Trim() }
    return $null
}
function Test-Image {
    return ((Invoke-DockerSilent @('image', 'inspect', $image)) -eq 0)
}

$holder = Get-Holder
$hasImage = Test-Image

if ($Verify) {
    if (-not $hasImage) {
        Bad "the sandbox image is ABSENT from this machine; the holder cannot keep what is not here"
        Write-Host '        Run this script without -Verify to pull and hold it.' -ForegroundColor DarkGray
        exit 1
    }
    Ok 'the sandbox image is present'
    if ($holder) {
        $img = (Invoke-DockerCapture @('inspect', $holder, '--format', '{{.Image}}')).Text
        $want = (Invoke-DockerCapture @('image', 'inspect', $image, '--format', '{{.Id}}')).Text
        if ($img -eq $want) {
            Ok "holder '$KeeperName' references exactly this image, so a prune cannot remove it"
            exit 0
        }
        Bad "holder '$KeeperName' references a DIFFERENT image ($img) - it is protecting something else"
        exit 1
    }
    Bad "no holder container: the image is unprotected and the next prune takes it"
    Write-Host '        Run this script without -Verify to create the holder.' -ForegroundColor DarkGray
    exit 1
}

# Establish the holder: pull first if absent.
if (-not $hasImage) {
    Write-Host "  image absent - pulling (5.0 GB, this can take a while)" -ForegroundColor Yellow
    & docker pull $image
    if ($LASTEXITCODE -ne 0) {
        Bad "docker pull $image failed. Check GHCR reachability; the image is public by design."
        exit 1
    }
    Ok 'image pulled'
}

if ($holder) {
    Invoke-DockerSilent @('rm', '-f', $holder) | Out-Null
}

$rc = Invoke-DockerSilent @('create', '--name', $KeeperName, '--entrypoint', '/bin/true', $image)
if ($rc -ne 0) {
    $rc = Invoke-DockerSilent @('create', '--name', $KeeperName, $image)
    if ($rc -ne 0) {
        Bad "could not create the holder container for $image"
        exit 1
    }
}

$holder = Get-Holder
if (-not $holder) {
    Bad 'the holder container was not created'
    exit 1
}

$img = (Invoke-DockerCapture @('inspect', $holder, '--format', '{{.Image}}')).Text
$want = (Invoke-DockerCapture @('image', 'inspect', $image, '--format', '{{.Id}}')).Text
if ($img -ne $want) {
    Bad "the holder references $img but the image is $want"
    exit 1
}
Ok "holder '$KeeperName' now references the sandbox image"
Write-Host '        It is STOPPED by design: qm still provisions its own per-scope containers.' -ForegroundColor DarkGray
Write-Host '        This only makes the image unattractive to a prune.' -ForegroundColor DarkGray

Write-Host ''
Write-Host 'RESULT: the qm sandbox image is held.' -ForegroundColor Green
exit 0
