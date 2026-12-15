<#
.SYNOPSIS
    Keep the frontend's 8-hour service token fresh, on a cadence that can actually
    keep up with it.

.DESCRIPTION
    WHY THIS EXISTS (measured 2026-12-14). `renew-frontend-token.ps1` was correct and
    was already wired into `scheduled-update.ps1` - but the only caller ran it as part
    of a DAILY 03:30 update. The token is an 8-HOUR service token, and
    `pacgate_auth` pins `SERVICE_TOKEN_TTL_HOURS <= 12` on purpose, so an 8h credential
    renewed once a day is expired for roughly two thirds of every day.

    Measured consequence: the frontend token expired at 2026-12-13T23:53:42Z and was
    still expired at 2026-12-14T07:56Z - 481 minutes - so `/api/pacgate` and the
    sanitizer review panel answered 401/503 for eight hours. Nothing was broken; the
    schedule simply could not sustain the TTL.

    Two shapes were possible and this is the less invasive one:
      * mint per request inside the Next.js proxy - it reads
        `process.env.PACGATE_JWT_TOKEN` ONCE at module load and runs standalone, so
        this means editing the proxy and likely holding admin credentials in the
        frontend to call the mint route. A broader secret in a more exposed process.
      * keep the existing scoped token and refresh it far more often - this file.

    The renewer is idempotent: it exits 0 with "still valid" when more than
    -RenewBelowMinutes remain, so an hourly run is cheap and does not churn the
    container. It only recreates `deer-flow-frontend` when it actually re-mints.

    This is NOT the unattended stack updater. It never pulls images, never changes
    compose, and never touches qm. It only re-signs one scoped token and restarts one
    consumer when that token is within the renewal window.

.PARAMETER RenewBelowMinutes
    Renew when this many minutes or fewer remain. Default 120 (2h): an 8h token is
    refreshed every ~6h, leaving 2h of slack for a missed run.

.EXAMPLE
    .\scripts\keep-frontend-token-fresh.ps1 -Register        # install the hourly task
    .\scripts\keep-frontend-token-fresh.ps1 -RunOnce         # run it now
    .\scripts\keep-frontend-token-fresh.ps1 -Status          # is it healthy?
    .\scripts\keep-frontend-token-fresh.ps1 -Remove          # uninstall
#>
[CmdletBinding()]
param(
    [int]$RenewBelowMinutes = 120,
    [switch]$Register,
    [switch]$RunOnce,
    [switch]$Status,
    [switch]$Remove,
    [switch]$WhatIf,
    [string]$TaskName = 'PacgateFrontendTokenKeepFresh',
    [string]$Renewer = ''
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $Renewer) { $Renewer = Join-Path $PSScriptRoot 'renew-frontend-token.ps1' }
if (-not (Test-Path -LiteralPath $Renewer)) {
    throw "renew-frontend-token.ps1 not found at $Renewer"
}

function Show-Status {
    Write-Host '=== frontend service token ===' -ForegroundColor Cyan
    # -Check exits 1 when it is inside the renewal window, 0 when healthy, 2 when
    # it cannot tell. Report that verdict rather than re-deriving it here.
    & pwsh -NoProfile -File $Renewer -Check -RenewBelowMinutes $RenewBelowMinutes 2>&1 |
        ForEach-Object { Write-Host $_ }
    $exit = $LASTEXITCODE
    $task = Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    if ($task) {
        $info = Get-ScheduledTaskInfo -TaskName $TaskName -ErrorAction SilentlyContinue
        Write-Host ("  keeper task '{0}': {1}; last run {2}; result 0x{3:X}" -f `
                $TaskName, $task.State, $info.LastRunTime, $info.LastTaskResult) -ForegroundColor DarkGray
    }
    else {
        Write-Host "  keeper task '$TaskName' is NOT registered - the token will expire again" -ForegroundColor Yellow
        Write-Host "  register it: .\scripts\keep-frontend-token-fresh.ps1 -Register" -ForegroundColor Yellow
    }
    return $exit
}

if ($Status -or (-not $Register -and -not $RunOnce -and -not $Remove)) {
    exit (Show-Status)
}

if ($Remove) {
    $existing = Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    if (-not $existing) {
        Write-Host "[OK] Task '$TaskName' is not registered - nothing to remove." -ForegroundColor Green
        exit 0
    }
    if ($WhatIf) {
        Write-Host "[WhatIf] would unregister task '$TaskName'"
        exit 0
    }
    Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
    Write-Host "[OK] Removed scheduled task '$TaskName'." -ForegroundColor Green
    exit 0
}

if ($RunOnce) {
    Write-Host '=== renewing if within the window ===' -ForegroundColor Cyan
    & pwsh -NoProfile -File $Renewer -RenewBelowMinutes $RenewBelowMinutes 2>&1 |
        ForEach-Object { Write-Host $_ }
    exit $LASTEXITCODE
}

# ── register ────────────────────────────────────────────────────────────────
#
# HOURLY, not daily. The 8h TTL is the hard constraint; hourly is a cheap poll of an
# idempotent script that does nothing until the window opens.
if ($WhatIf) {
    Write-Host "[WhatIf] would register task '$TaskName' to run every hour:"
    Write-Host "          pwsh -NoProfile -File `"$PSScriptRoot\keep-frontend-token-fresh.ps1`" -RunOnce -RenewBelowMinutes $RenewBelowMinutes"
    exit 0
}

# RESOLVE THE INTERPRETER TO AN ABSOLUTE PATH, AND PREFER schtasks.
#
# Two failures measured 2026-12-15, both of which produced a task that LOOKED registered
# and silently never ran:
#
#   1. `Register-ScheduledTask` (any RunLevel) requires an ELEVATED shell on this account
#      and fails with "Access is denied". So the fix could not be installed at all.
#   2. `schtasks` installed it fine, but the task stored the bare name `pwsh.exe`. On a
#      Windows Store PowerShell that name is an App Execution Alias, and a non-interactive
#      task cannot reparse it: the run returned 0x80070002 (file not found) with the task
#      still marked Ready. The keeper was "installed" and did nothing - the same
#      green-that-cannot-fail shape as everything else this release fixed.
#
# So: resolve a real pwsh.exe, write the absolute path into the command, and PROVE it by
# running the task and checking the exit code before claiming success.
function Resolve-PwshPath {
    $cmd = Get-Command pwsh -ErrorAction SilentlyContinue
    if ($cmd) {
        $src = $cmd.Source
        # A WindowsApps alias is a reparse point with no Target; reject it.
        if ($src -and $src -notmatch 'WindowsApps') { return $src }
    }
    $candidates = @(
        (Join-Path $env:LOCALAPPDATA 'Microsoft\powershell\7\pwsh.exe'),
        (Join-Path $env:ProgramFiles 'PowerShell\7\pwsh.exe'),
        (Join-Path ${env:ProgramFiles(x86)} 'PowerShell\7\pwsh.exe')
    )
    foreach ($c in $candidates) { if ($c -and (Test-Path -LiteralPath $c)) { return $c } }
    return $null
}

$pwshPath = Resolve-PwshPath
if (-not $pwshPath) {
    Write-Host '[FAIL] could not resolve a real pwsh.exe (only a WindowsApps alias was found).' -ForegroundColor Red
    Write-Host '       A scheduled task cannot run the alias; install PowerShell 7 or pass an absolute path.' -ForegroundColor Yellow
    exit 1
}
Write-Host "[..] interpreter: $pwshPath" -ForegroundColor DarkGray

$taskCmd = "`"$pwshPath`" -NoProfile -NoLogo -ExecutionPolicy Bypass -File `"$PSScriptRoot\keep-frontend-token-fresh.ps1`" -RunOnce -RenewBelowMinutes $RenewBelowMinutes"

# schtasks first: it works unelevated here, and it is the path that was verified.
if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
    Write-Host "[..] Task '$TaskName' exists - replacing it." -ForegroundColor Cyan
    & schtasks /delete /tn $TaskName /f 2>&1 | Out-Null
}
$created = $false
try {
    $out = & schtasks /create /tn $TaskName /tr $taskCmd /sc hourly /st 00:05 /f 2>&1
    if ($LASTEXITCODE -eq 0) {
        Write-Host "[OK] Registered '$TaskName' (hourly, renews at <= $RenewBelowMinutes min)." -ForegroundColor Green
        $created = $true
    }
    else {
        Write-Host "[warn] schtasks failed: $out" -ForegroundColor Yellow
    }
}
catch { Write-Host "[warn] schtasks threw: $($_.Exception.Message)" -ForegroundColor Yellow }

if (-not $created) {
    # Fall back to the cmdlet, which needs elevation but supports repetition properly.
    try {
        $action = New-ScheduledTaskAction -Execute $pwshPath -Argument "-NoProfile -NoLogo -ExecutionPolicy Bypass -File `"$PSScriptRoot\keep-frontend-token-fresh.ps1`" -RunOnce -RenewBelowMinutes $RenewBelowMinutes" -WorkingDirectory $repoRoot
        $trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(5) -RepetitionInterval (New-TimeSpan -Hours 1)
        $settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -DontStopOnIdleEnd -ExecutionTimeLimit (New-TimeSpan -Minutes 20) -MultipleInstances IgnoreNew
        Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Settings $settings `
            -Description 'Refresh the Pacgate frontend service token hourly (8h TTL, so a daily job cannot keep up).' | Out-Null
        Write-Host "[OK] Registered '$TaskName' via the task cmdlet." -ForegroundColor Green
        $created = $true
    }
    catch {
        Write-Host '[FAIL] could not register the task (the cmdlet path needs an elevated shell).' -ForegroundColor Red
        Write-Host '       Run this from an Administrator prompt, or create the task by hand with:' -ForegroundColor Yellow
        Write-Host "         $taskCmd" -ForegroundColor Gray
        exit 1
    }
}

# PROVE IT RUNS. A registered task that returns 0x80070002 is the failure this exists for.
Write-Host '[..] running the task once to verify it actually executes...' -ForegroundColor DarkGray
& schtasks /run /tn $TaskName 2>&1 | Out-Null
Start-Sleep -Seconds 45
$verify = & schtasks /query /tn $TaskName /fo LIST /v 2>&1
$lastResult = ($verify | Select-String -Pattern 'Last Result:\s+(-?\d+)' | Select-Object -First 1)
if ($lastResult -and $lastResult.Matches[0].Groups[1].Value -eq '0') {
    Write-Host "[OK] the task ran and exited 0 - the keeper is genuinely installed." -ForegroundColor Green
    exit 0
}
$code = if ($lastResult) { $lastResult.Matches[0].Groups[1].Value } else { 'unknown' }
Write-Host "[FAIL] the task is registered but did NOT run successfully (Last Result: $code)." -ForegroundColor Red
Write-Host '       0x80070002 means the command path could not be resolved by the task host.' -ForegroundColor Yellow
Write-Host "       Stored command: $taskCmd" -ForegroundColor Gray
exit 1
