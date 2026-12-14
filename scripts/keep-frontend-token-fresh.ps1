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

$action = New-ScheduledTaskAction -Execute 'pwsh.exe' `
    -Argument "-NoProfile -NoLogo -ExecutionPolicy Bypass -File `"$PSScriptRoot\keep-frontend-token-fresh.ps1`" -RunOnce -RenewBelowMinutes $RenewBelowMinutes" `
    -WorkingDirectory $repoRoot
$trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(5) `
    -RepetitionInterval (New-TimeSpan -Hours 1)
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -DontStopOnIdleEnd `
    -ExecutionTimeLimit (New-TimeSpan -Minutes 20) -MultipleInstances IgnoreNew
$principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) `
    -LogonType S4U -RunLevel Highest

if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
    Write-Host "[..] Task '$TaskName' exists - replacing it." -ForegroundColor Cyan
    Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
}
Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger `
    -Settings $settings -Principal $principal `
    -Description 'Refresh the Pacgate frontend service token hourly (8h TTL, so a daily job cannot keep up).' | Out-Null
Write-Host "[OK] Registered '$TaskName' - hourly, renews when <= $RenewBelowMinutes minutes remain." -ForegroundColor Green
Write-Host '     Verify with: .\scripts\keep-frontend-token-fresh.ps1 -Status' -ForegroundColor DarkGray
exit 0
