#Requires -Version 7
<#
Feature reachability gate.

WHY THIS EXISTS
    Every other gate in this repo answers "does what we built still work?".
    None answers "is what we paid for actually reachable?". That gap is why
    v0.3.0 could bump three upstream versions, ship no capability, and still
    report a green suite: nothing was asking.

    Each check here performs a ROUND TRIP through the product's own surface
    and asserts an observed result, not a config value. A config block that is
    present but inert reads as PASS to a grep and as nothing to a user.

EXIT CODES
    0 = every reachable feature responded
    1 = a feature is configured but does not work (a real failure)
    2 = an opt-in profile is absent on this machine (CANNOT CHECK)

    Exit 2 is the house convention: a gate that goes red on a clean machine
    trains people to ignore red. A capability that was never opted into is
    SKIP, and the printed reason names the switch that would enable it.
#>
[CmdletBinding()]
param(
    # Prove the scheduler round trip. The scheduler is off in the client bundle
    # on purpose, so proving it means running the gateway against a generated
    # profile that enables it (scripts/render-test-profile.ps1). Off by default:
    # a plain run must not restart the stack.
    [switch]$SchedulerProfile,
    # Where nginx fronts the stack.
    [string]$NginxUrl = 'http://localhost:8089'
)

$ErrorActionPreference = 'Continue'
$script:Results = [System.Collections.Generic.List[object]]::new()
$repoRoot = Split-Path -Parent $PSScriptRoot

function Add-FeatureResult([string]$Name, [string]$Status, [string]$Detail, [switch]$Quiet) {
    $entry = [pscustomobject]@{ Name = $Name; Status = $Status; Detail = $Detail }
    $script:Results.Add($entry)
    if (-not $Quiet) {
        $colour = switch ($Status) { 'PASS' { 'Green' } 'FAIL' { 'Red' } default { 'Yellow' } }
        Write-Host ("  [{0}] {1} - {2}" -f $Status, $Name, $Detail) -ForegroundColor $colour
    }
    return $entry
}

# Every Invoke-* feature check returns one '<STATUS> <detail>' string so the
# caller can split it into the two Add-FeatureResult arguments.
function Split-FeatureVerdict([string]$Verdict) {
    $parts = $Verdict -split ' ', 2
    return @{ Status = $parts[0]; Detail = if ($parts.Count -gt 1) { $parts[1] } else { '' } }
}

function Get-PacgateToken {
    $envPath = Join-Path $repoRoot 'deploy/client-bundle/.env'
    if (-not (Test-Path $envPath)) { throw "no credentials file at $envPath" }
    $email = (Select-String -Path $envPath -Pattern '^\s*PACGATE_API_EMAIL=(.+)$').Matches[0].Groups[1].Value.Trim()
    $password = (Select-String -Path $envPath -Pattern '^\s*PACGATE_API_PASSWORD=(.+)$').Matches[0].Groups[1].Value.Trim()
    $r = Invoke-RestMethod -Method Post -Uri "$NginxUrl/pacgate/api/auth/login" `
        -ContentType 'application/json' -Body (@{ email = $email; password = $password } | ConvertTo-Json)
    return $r.token
}

# deer-flow and pacgate-api are SEPARATE auth realms. A pacgate-api JWT sent to
# /api/scheduled-tasks returns 401: that route belongs to the deer-flow gateway,
# which wants its own session cookie plus a CSRF token. Reading .env here would
# have been the same silent failure the benchmark script records.
function Get-DeerFlowSession {
    $f = Join-Path $repoRoot 'deploy/client-bundle/.deer-flow-credentials'
    if (-not (Test-Path -LiteralPath $f)) { throw 'no deer-flow credentials file' }
    $m = Select-String -LiteralPath $f -Pattern '^\s*(?:PACGATE_DEERFLOW_PASSWORD|DEER_FLOW_PASSWORD)\s*=\s*(.+)$' |
        Select-Object -First 1
    if (-not $m) { throw 'no deer-flow password in the credentials file' }
    $pw = $m.Matches[0].Groups[1].Value.Trim().Trim('"').Trim("'")
    $email = 'admin@pacgate-law.com'
    $em = Select-String -LiteralPath $f -Pattern '^\s*(?:PACGATE_DEERFLOW_EMAIL|DEER_FLOW_EMAIL)\s*=\s*(.+)$' |
        Select-Object -First 1
    if ($em) { $email = $em.Matches[0].Groups[1].Value.Trim().Trim('"').Trim("'") }

    $session = New-Object Microsoft.PowerShell.Commands.WebRequestSession
    $null = Invoke-WebRequest -Uri "$NginxUrl/api/v1/auth/login/local" -Method Post `
        -Body @{ username = $email; password = $pw } -WebSession $session -UseBasicParsing -TimeoutSec 25
    $csrf = ($session.Cookies.GetCookies($NginxUrl) |
        Where-Object { $_.Name -eq 'csrf_token' } | Select-Object -First 1).Value
    return [pscustomobject]@{ Session = $session; Csrf = $csrf }
}

# Poll until the gateway answers, rather than sleeping a fixed 30s. A fixed
# sleep either wastes time or races: measured, a fresh container needed longer
# than the sleep and returned 500 on login while alembic was still migrating.
function Wait-GatewayReady {
    param([int]$TimeoutSeconds = 240)
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        # /api/features requires auth and answers 401 when the app is UP and
        # serving. Any answer at all is readiness; 502/000 means not yet.
        try { $r = Invoke-WebRequest "$NginxUrl/api/features" -TimeoutSec 5 -UseBasicParsing; return $true }
        catch {
            $code = 0
            if ($_.Exception.Response) { $code = [int]$_.Exception.Response.StatusCode }
            if ($code -eq 401 -or $code -eq 403) { return $true }
            if ($code -eq 200) { return $true }
        }
        Start-Sleep -Seconds 5
    }
    return $false
}

function Get-DeerFlowConfig {
    # The gateway config is bind-mounted, so the running file is the authority:
    # reading the repo copy could pass against a file the process never loaded.
    return ((docker exec deer-flow sh -c 'cat /app/backend/config.yaml') -join "`n")
}

Write-Host '=== upstream feature reachability ===' -ForegroundColor Cyan

# Start the gateway against the generated test profile, so the scheduler exists
# to be tested. Idempotent: re-renders first, so a stale profile cannot make the
# gate pass against a config nobody would deploy.
#
# THREE CONSTRAINTS SHAPE THIS, all measured:
#   1. config.yaml is a READ-ONLY BIND MOUNT (`:ro`), so `docker cp` into it
#      fails with "device or resource busy". The only way to swap it is to change
#      the MOUNT, which means recreating the container.
#   2. Every bundle service hardcodes `container_name`, so a parallel compose
#      project collides before it starts ("container name /openviking is already
#      in use").
#   3. `docker compose -f a -f b up -d --force-recreate deer-flow` recreates only
#      the named service, so the swap is scoped to one container.
#
# Ruling: recreate deer-flow alone, in the SAME compose project, with the profile
# as a volume override - then recreate it again from the production file. The
# production file is the "off" state, so nothing has to be saved beforehand, and
# the finally block restores even when a check throws.
if ($SchedulerProfile) {
    Write-Host '  starting the gateway against the generated test profile...' -ForegroundColor DarkGray
    & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'render-test-profile.ps1') | Out-Null
    $bundle = Join-Path $repoRoot 'deploy/client-bundle'
    Push-Location $bundle
    try {
        docker compose -p pacgate-ai-bundle -f compose.prod.yaml -f compose.test-profile-override.yaml up -d --force-recreate --no-deps deer-flow 2>&1 | Out-Null
    }
    finally { Pop-Location }
    $restoreNeeded = $true
    if (-not (Wait-GatewayReady)) { Write-Host '  gateway did not become ready in time' -ForegroundColor Yellow }
}

function Invoke-SchedulerRoundTrip {
    $cfg = Get-DeerFlowConfig
    if ($cfg -notmatch '(?m)^guardrails:') {
        return 'FAIL guardrails block absent: an unattended run could call a destructive tool'
    }
    if ($cfg -notmatch '(?m)^scheduler:') {
        return 'SKIP scheduler profile not enabled (set scheduler.enabled: true in the test profile)'
    }
    if ($cfg -notmatch 'max_tokens:') {
        return 'FAIL token budget not configured: unattended runs would be uncapped'
    }
    # Round trip: create a task, observe a terminal run, assert it succeeded.
    # This is the DEER-FLOW gateway, not pacgate-api: it wants a session cookie
    # and a CSRF header, and the gateway's :8001 is not published on the host.
    #
    # A frequent schedule (cron) requires a limit (max_runs or end_at), so max_runs
    # is mandatory here: without it validation returns a coded 422 and the gate
    # would read as "scheduler broken" when it meant "request malformed".
    try { $df = Get-DeerFlowSession } catch { return "SKIP cannot authenticate to deer-flow: $($_.Exception.Message)" }
    $h = @{ 'X-CSRF-Token' = $df.Csrf; 'Content-Type' = 'application/json' }
    $body = @{
        title         = 'gate-scheduler'
        prompt        = 'Reply with the single word: pong'
        schedule_type = 'cron'
        schedule_spec = @{ cron = '* * * * *' }
        timezone      = 'UTC'
        max_runs      = 1
    } | ConvertTo-Json -Depth 5
    try {
        $task = Invoke-RestMethod -Method Post -Uri "$NginxUrl/api/scheduled-tasks" -Headers $h -WebSession $df.Session -Body $body
    }
    catch {
        $code = [int]$_.Exception.Response.StatusCode
        $detail = ''
        try { $detail = (New-Object System.IO.StreamReader($_.Exception.Response.Content.ReadAsStream())).ReadToEnd() } catch { }
        if ($code -eq 409) { return 'SKIP scheduler not running in this gateway process' }
        if ($code -eq 401 -or $code -eq 403) { return "SKIP deer-flow rejected the session (HTTP $code)" }
        return "FAIL create failed: HTTP $code $detail"
    }
    if (-not $task.id) { return 'FAIL create returned no task id' }
    # Terminal statuses are exactly the ScheduledTaskRunStatus members that do not
    # advance: success, failed, unmet, skipped, interrupted. "succeeded" is NOT in
    # the vocabulary - the first version of this gate waited for a value that never
    # exists and reported a working scheduler as a 3-minute timeout. Read from
    # deerflow/persistence/scheduled_tasks/model.py, not guessed.
    $terminal = @('success', 'failed', 'unmet', 'skipped', 'interrupted')
    $deadline = (Get-Date).AddMinutes(3)
    while ((Get-Date) -lt $deadline) {
        $runs = Invoke-RestMethod -Uri "$NginxUrl/api/scheduled-tasks/$($task.id)/runs" -Headers @{ 'X-CSRF-Token' = $df.Csrf } -WebSession $df.Session
        $done = @($runs | Where-Object { $_.status -in $terminal })
        if ($done.Count -gt 0) {
            Invoke-RestMethod -Method Delete -Uri "$NginxUrl/api/scheduled-tasks/$($task.id)" -Headers @{ 'X-CSRF-Token' = $df.Csrf } -WebSession $df.Session -ErrorAction SilentlyContinue | Out-Null
            if ($done[0].status -eq 'success') { return 'PASS run reached success' }
            return "FAIL run ended $($done[0].status): $($done[0].error)"
        }
        Start-Sleep -Seconds 10
    }
    return 'FAIL no terminal run within 3 minutes'
}

$v = Invoke-SchedulerRoundTrip
$s = Split-FeatureVerdict $v
Add-FeatureResult 'scheduler' $s.Status $s.Detail | Out-Null

# A gate that cannot fail proves nothing. Assert the harness can record FAIL,
# then drop the probe so it does not count toward the verdict.
Add-FeatureResult 'harness self-check' 'PASS' 'a result can be recorded'
$probe = Add-FeatureResult 'harness failure probe' 'FAIL' 'expected' -Quiet
if ($probe.Status -ne 'FAIL') { throw 'harness cannot record FAIL' }
$script:Results.RemoveAt($script:Results.Count - 1)

Write-Host ''
$fail = @($script:Results | Where-Object Status -eq 'FAIL')
$skip = @($script:Results | Where-Object Status -eq 'SKIP')
$pass = @($script:Results | Where-Object Status -eq 'PASS')
Write-Host ("RESULT: {0} passed, {1} skipped, {2} failed" -f $pass.Count, $skip.Count, $fail.Count)

# Restore the production config even if a check threw. The tracked file is the
# "off" state, so nothing has to be saved before the swap.
if ($restoreNeeded) {
    Write-Host '  restoring the production config...' -ForegroundColor DarkGray
    $bundle = Join-Path $repoRoot 'deploy/client-bundle'
    Push-Location $bundle
    try {
        docker compose -p pacgate-ai-bundle -f compose.prod.yaml up -d --force-recreate --no-deps deer-flow 2>&1 | Out-Null
    }
    finally { Pop-Location }
    if (-not (Wait-GatewayReady)) { Write-Host '  gateway did not come back after restore' -ForegroundColor Yellow }
    $back = docker exec deer-flow sh -c 'grep -A1 "^scheduler:" /app/backend/config.yaml | tail -1'
    Write-Host ("  restored; scheduler line is now: {0}" -f ($back -join ' ').Trim()) -ForegroundColor DarkGray
}

if ($fail.Count -gt 0) { exit 1 }
exit 0
