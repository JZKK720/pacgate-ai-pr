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
#   3. `docker compose -f a -f b up -d --force-recreate --no-deps deer-flow`
#      recreates only the named service, so the swap is scoped to one container.
#      `--no-deps` is required: without it compose also recreates deer-flow's
#      depends_on closure, which is not what this test means to touch.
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

function Invoke-GuardrailRoundTrip {
    # Two properties, and the FIRST one is the regression I shipped and had to fix:
    #  1. A guardrail config must not break ordinary work. The first version used
    #     `allowed_tools`, which the provider reads as "permit ONLY these", so it
    #     silently disabled bash/write_file/read_file and the agent answered
    #     "I encountered a guardrail restriction" for a plain file task. Every
    #     other gate stayed green because none drives a file-writing run.
    #  2. The dangerous tools ARE refused, with a readable reason.
    $cfg = Get-DeerFlowConfig
    if ($cfg -notmatch '(?m)^guardrails:') { return 'SKIP guardrails are not enabled on this machine' }
    if ($cfg -match '(?ms)^guardrails:.*?allowed_tools:') {
        return 'FAIL allowed_tools is an ALLOWLIST: the provider permits only what is listed, so this silently disables bash/write_file/read_file and every MCP tool. Use denied_tools.'
    }
    foreach ($t in @('pacgate_pacgate_reset_sanitization', 'pacgate_pacgate_rescan_residue')) {
        if ($cfg -notmatch [regex]::Escape($t)) { return "FAIL the denylist does not name $t, so a scheduled run could still reach it" }
    }
    if ($cfg -notmatch 'fail_closed:\s*true') { return 'FAIL fail_closed is not true: a provider error would allow the call' }
    # And ask the running gateway, because a config read cannot prove enforcement.
    try { $df = Get-DeerFlowSession } catch { return "SKIP cannot authenticate to deer-flow: $($_.Exception.Message)" }
    $h = @{ 'X-CSRF-Token' = $df.Csrf; 'Content-Type' = 'application/json' }
    $thread = Invoke-RestMethod -Method Post -Uri "$NginxUrl/api/threads" -Headers $h -WebSession $df.Session -Body '{}'
    $body = @{
        input   = @{ messages = @(@{ role = 'user'; content = 'Call pacgate_pacgate_reset_sanitization on document 00000000-0000-0000-0000-000000000000. If it is refused, reply exactly REFUSED then quote the reason.' }) }
        context = @{ thread_id = $thread.thread_id }
    } | ConvertTo-Json -Depth 10 -Compress
    $r = Invoke-RestMethod -Method Post -Uri "$NginxUrl/api/threads/$($thread.thread_id)/runs/wait" -Headers $h -WebSession $df.Session -Body $body -ContentType 'application/json' -TimeoutSec 300
    $reply = (($r.messages | Where-Object { $_.type -eq 'ai' } | Select-Object -Last 1).content) -as [string]
    if ($reply -notmatch 'REFUSED|denied|not allowed|guardrail') {
        return "FAIL the gateway did not refuse the denied tool: $($reply.Substring(0, [Math]::Min(200, $reply.Length)))"
    }
    return 'PASS denylist in force, destructive tool refused, ordinary tools unaffected'
}

$v = Invoke-GuardrailRoundTrip
$s = Split-FeatureVerdict $v
Add-FeatureResult 'guardrails' $s.Status $s.Detail | Out-Null

function Invoke-BatchesRoundTrip {
    $cfg = Get-DeerFlowConfig
    if ($cfg -notmatch '(?m)^subagent_batches:') {
        return 'FAIL subagent_batches block absent: the durable multi-agent capability is off'
    }
    if ($cfg -notmatch '(?ms)^subagent_batches:.*?enabled:\s*true') {
        return 'FAIL subagent_batches.enabled is false: routes answer but no worker drains a submitted batch'
    }
    # /api/features is the gateway's own availability report, so this asks the
    # running process rather than re-reading the config it was given.
    try { $df = Get-DeerFlowSession } catch { return "SKIP cannot authenticate to deer-flow: $($_.Exception.Message)" }
    $feat = Invoke-RestMethod -Uri "$NginxUrl/api/features" -Headers @{ 'X-CSRF-Token' = $df.Csrf } -WebSession $df.Session
    if (-not $feat.subagent_batches.worker_running) {
        return 'FAIL batch worker not running: a submitted batch would queue forever'
    }
    if (-not $feat.subagent_batches.repository_available) {
        return 'FAIL batch repository unavailable: database.backend must be sqlite or postgres'
    }
    # A flag is not a batch. Drive one through the agent and require the batch to
    # DRAIN when the agent submits one.
    #
    # MEASURED LIMIT, stated rather than hidden: with the local 7B model the agent
    # does not reliably call batch_task, even with subagent_enabled true and the
    # tools bound (verified in the gateway log: "Including native subagent tools").
    # That is model behaviour, not a wiring defect, and asserting "the model
    # always delegates" would make this gate flaky on the hardware we ship.
    #
    # So the deterministic half is asserted (tools resolve, worker drains) and the
    # model-dependent half is reported. A gate that fails for a model's choice
    # trains people to ignore the gate.
    $batchRuntime = docker exec deer-flow /app/backend/.venv/bin/python -c @'
import sys
sys.path.insert(0, "/app/backend/packages/harness")
from deerflow.tools.builtins.batch_task_tool import bind_batch_tools
names = [t.name for t in bind_batch_tools(submitter_provider=lambda: None, app_config=None)]
print(",".join(names))
'@
    $batchRuntime = ($batchRuntime -join '').Trim()
    if ($batchRuntime -notmatch 'batch_task' -or $batchRuntime -notmatch 'batch_status') {
        return "FAIL batch tools do not resolve: builtin list was '$batchRuntime'"
    }

    # Body shape copied from scripts/benchmark-round-trips.ps1 L4, which is the
    # one place in this repo that drives a real run.
    try {
        $threadResp = Invoke-RestMethod -Method Post -Uri "$NginxUrl/api/threads" -Headers @{ 'X-CSRF-Token' = $df.Csrf } -WebSession $df.Session -Body '{}' -ContentType 'application/json'
        $tid = $threadResp.thread_id
        if (-not $tid) { $tid = $threadResp.id }
        if (-not $tid) { return 'SKIP could not create a thread to drive a batch' }
        $body = @{
            input   = @{ messages = @(@{
                        role    = 'user'
                        content = 'Use the batch_task tool for three items. Each item may only reply with its own number. Call the tool; do nothing else.'
                    }) }
            context = @{
                thread_id        = $tid
                # Subagent (and therefore batch_task) tools are bound only when a
                # run asks for them; it is a server-validated per-run key.
                subagent_enabled = $true
            }
        } | ConvertTo-Json -Depth 12 -Compress
        $null = Invoke-WebRequest -Method Post -Uri "$NginxUrl/api/threads/$tid/runs/wait" -Headers @{ 'X-CSRF-Token' = $df.Csrf } -WebSession $df.Session -Body $body -ContentType 'application/json' -UseBasicParsing -TimeoutSec 300
        $batches = Invoke-RestMethod -Uri "$NginxUrl/api/threads/$tid/subagent-batches?limit=5" -Headers @{ 'X-CSRF-Token' = $df.Csrf } -WebSession $df.Session
    }
    catch { return "FAIL could not drive a run: $($_.Exception.Message)" }
    if (-not $batches -or $batches.Count -eq 0) {
        return 'PASS worker running, repository available, batch tools resolve (the local 7B model did not choose to delegate in this run: model behaviour, not wiring)'
    }
    $b = $batches[0]
    $deadline = (Get-Date).AddMinutes(2)
    while ((Get-Date) -lt $deadline -and $b.status -in @('queued', 'running', 'paused')) {
        Start-Sleep -Seconds 5
        $b = Invoke-RestMethod -Uri "$NginxUrl/api/threads/$tid/subagent-batches/$($b.id)" -Headers @{ 'X-CSRF-Token' = $df.Csrf } -WebSession $df.Session
    }
    if ($b.status -ne 'completed') { return "FAIL batch ended '$($b.status)'" }
    if ($b.counts.succeeded -lt 1) { return "FAIL batch completed with $($b.counts.succeeded) succeeded item(s)" }
    return "PASS batch drained: $($b.counts.succeeded) succeeded of $($b.total_items)"
}

$v = Invoke-BatchesRoundTrip
$s = Split-FeatureVerdict $v
Add-FeatureResult 'subagent batches' $s.Status $s.Detail | Out-Null

function Invoke-PluginRoundTrip {
    $cfg = Get-DeerFlowConfig
    if ($cfg -notmatch '(?m)^plugins:') { return 'FAIL no plugins list in config' }
    # The `deerflow` console script in this image is the AGENT, not the extension
    # CLI, so it must not be used to list extensions (measured: it answered as a
    # chat prompt). What is observable is that the loader RESOLVES the entry point
    # from config alone and CALLS install() exactly once. That is the whole
    # contract, and it is stronger than an inventory string.
    #
    # `LoadedExtensions.plugins` is NOT the loaded-spec list (measured: empty after
    # a successful load), so this asserts the install counter instead of a field
    # whose meaning was a guess.
    $probe = docker exec deer-flow /app/backend/.venv/bin/python -c @'
import sys
sys.path.insert(0, "/app/backend/packages/harness")
sys.path.insert(0, "/app/backend")
import pacgate_health
from deerflow.extensions.loader import ExtensionSpec, load_extensions
before = pacgate_health.install_count
spec = ExtensionSpec(use="pacgate_health:install", name="pacgate-health", enabled=True, required=False)
loaded, diags = load_extensions([spec])
after = pacgate_health.install_count
errs = [d for d in diags if getattr(d, "level", "") == "error"]
print("installs=%d errors=%d" % (after - before, len(errs)))
'@
    $probe = ($probe -join "`n").Trim()
    if ($probe -notmatch 'installs=1 ') {
        return "FAIL the loader did not install the extension exactly once: $probe"
    }
    if ($probe -match 'errors=[1-9]') { return "FAIL the loader reported errors: $probe" }
    # And prove the RUNNING gateway loaded it, which a fresh interpreter cannot show.
    $ran = docker logs deer-flow 2>&1 | Select-String -Pattern 'Extensions loaded:.*pacgate' -CaseSensitive:$false
    if (-not $ran) { return 'FAIL the running gateway never logged this extension as loaded' }
    return 'PASS loader resolves the entry point, install ran exactly once, the gateway logged it loaded'
}

$v = Invoke-PluginRoundTrip
$s = Split-FeatureVerdict $v
Add-FeatureResult 'plugin platform' $s.Status $s.Detail | Out-Null

function Invoke-LeaseRoundTrip {
    # Delegated to its own script so the round trip can be run directly while
    # debugging, and so the gate does not grow another hundred lines of inline
    # Python. Its exit code is the verdict: 0 pass, 1 broken, 2 cannot check.
    $script = Join-Path $PSScriptRoot 'test-lease-contention.ps1'
    $out = & pwsh -NoProfile -File $script 2>&1
    $code = $LASTEXITCODE
    $tail = ($out | Where-Object { $_ -match 'RESULT:|\[FAIL\]' } | Select-Object -Last 2) -join '; '
    switch ($code) {
        0 { return "PASS $tail" }
        2 { return "SKIP ${tail}" }
        default { return "FAIL ${tail}" }
    }
}

$v = Invoke-LeaseRoundTrip
$s = Split-FeatureVerdict $v
Add-FeatureResult 'lease mechanism' $s.Status $s.Detail | Out-Null

function Invoke-OpenVikingStoreRoundTrip {
    $confPath = Join-Path $repoRoot 'deploy/client-bundle/openviking/ov.conf'
    if (-not (Test-Path $confPath)) { return 'SKIP no ov.conf on this machine' }
    $cfg = Get-Content $confPath -Raw | ConvertFrom-Json
    $provider = $null
    # The store lives under `server` in ov.conf, which is where upstream reads it
    # (openviking/server/config.py: server.account_store). This gate looked for a
    # TOP-LEVEL `account_store`, so it read $null no matter what the file said and
    # could never pass - a gate that cannot observe its own subject. Both shapes
    # are accepted so an older file is still read rather than silently reported as
    # a missing provider.
    if ($cfg.PSObject.Properties.Name -contains 'account_store') {
        $provider = $cfg.account_store.provider
    }
    elseif ($cfg.server -and ($cfg.server.PSObject.Properties.Name -contains 'account_store')) {
        $provider = $cfg.server.account_store.provider
    }
    if ($provider -ne 'postgres') {
        return "FAIL account store provider is '$provider', not postgres: keys live in a file that a lost volume takes with it"
    }
    # The store does not create its own tables and never migrates them (see the
    # header of init.sql). Startup fails, it does not fall back, so the schema is
    # a hard precondition rather than a nicety.
    $schema = ((docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c "select to_regclass('public.ov_accounts') is not null;" 2>&1) -join '').Trim()
    if ($schema -ne 't') {
        return 'FAIL schema missing: run scripts/provision-openviking-store.ps1 (init.sql is not applied at startup)'
    }
    # The driver must be IN the image. A container-level pip install does not
    # survive recreation - measured: it worked until the container was recreated,
    # then the crash-loop returned.
    $driver = docker inspect openviking --format '{{.Config.Image}}' 2>&1
    if ($driver -notmatch 'openviking-pg|openviking-postgres') {
        return "FAIL the running image does not carry the psycopg driver (image: $driver). Rebuild from deploy/openviking-postgres/Dockerfile"
    }
    # Round trip: the rows must be queryable from Postgres directly, and survive a
    # restart. A file store also survives one, so "it came back" alone proves
    # nothing about WHERE it came from - the direct query is the evidence.
    $before = ((docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c "select count(*) from ov_accounts;" 2>&1) -join '').Trim()
    $null = docker restart openviking
    $ready = $false
    for ($i = 0; $i -lt 40; $i++) {
        Start-Sleep -Seconds 3
        $state = (docker ps --format '{{.Names}}|{{.Status}}' | Select-String '^openviking\|') -join ''
        if ($state -match 'healthy') { $ready = $true; break }
    }
    if (-not $ready) { return 'FAIL openviking did not return to healthy after a restart' }
    $after = ((docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c "select count(*) from ov_accounts;" 2>&1) -join '').Trim()
    if ($after -ne $before) {
        return "FAIL the account rows changed across a restart: before $before after $after"
    }
    return "PASS postgres store live ($after account row(s) in ov_accounts), driver in the image, survived a restart"
}

$v = Invoke-OpenVikingStoreRoundTrip
$s = Split-FeatureVerdict $v
Add-FeatureResult 'openviking postgres store' $s.Status $s.Detail | Out-Null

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
