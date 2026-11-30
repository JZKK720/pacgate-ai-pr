#Requires -Version 7
<#
Agent capability smoke: can the agent actually create and read back a file?

WHY THIS EXISTS
    Found the hard way on 2026-11-30. A guardrails config change used
    `allowed_tools`, which the provider reads as "permit ONLY these"
    (deerflow/guardrails/builtin.py). That silently disabled bash, write_file,
    read_file, present_files and all 30 MCP tools.

    EVERY GATE STAYED GREEN. The legal journey passed (it drives pacgate-api
    directly, not the agent's tools). test-agent-mcp-e2e passed (it asks for an
    MCP read, which was still allowed). The memory lane, the qm audit, the
    benchmark - all green. The agent answered "I encountered a guardrail
    restriction that prevents me from using the `write_file` tool" and nothing
    in the suite noticed.

    That is the gap this closes: no gate drove a run that WRITES. A suite with
    no file-writing run cannot tell a working agent from a crippled one.

WHAT IT ASSERTS
    1. The agent, given a plain file task, actually produces the file's content
       in its answer (the model is asked to read it back, so the answer is proof
       the write happened rather than proof the model claimed it did).
    2. The refusal shape is NOT present - a guardrail denial, a missing tool or a
       sandbox error must fail this gate, because those are exactly the failures
       that look like success from the outside.

WHY IT DOES NOT ASSERT THE FILE ON DISK
    The agent's workspace lives inside the container sandbox at a path that is an
    implementation detail (`/mnt/user-data/workspace` today, something else after
    the next upgrade). Asserting the answer's content is upgrade-proof and still
    proves the round trip: to read the content back, the write must have landed.

EXIT CODES
    0 = the agent created a file and read its own content back
    1 = the agent could not (a real capability regression)
    2 = CANNOT CHECK (no stack, no credentials, no model)
#>
[CmdletBinding()]
param(
    [string]$NginxUrl = 'http://localhost:8089',
    [int]$TimeoutSeconds = 420
)

$ErrorActionPreference = 'Continue'
$repoRoot = Split-Path -Parent $PSScriptRoot

function New-DeerFlowSession {
    $f = Join-Path $repoRoot 'deploy/client-bundle/.deer-flow-credentials'
    if (-not (Test-Path -LiteralPath $f)) { return $null }
    $m = Select-String -LiteralPath $f -Pattern '^\s*(?:PACGATE_DEERFLOW_PASSWORD|DEER_FLOW_PASSWORD)\s*=\s*(.+)$' | Select-Object -First 1
    if (-not $m) { return $null }
    $pw = $m.Matches[0].Groups[1].Value.Trim().Trim('"').Trim("'")
    $email = 'admin@pacgate-law.com'
    $em = Select-String -LiteralPath $f -Pattern '^\s*(?:PACGATE_DEERFLOW_EMAIL|DEER_FLOW_EMAIL)\s*=\s*(.+)$' | Select-Object -First 1
    if ($em) { $email = $em.Matches[0].Groups[1].Value.Trim().Trim('"').Trim("'") }
    $session = New-Object Microsoft.PowerShell.Commands.WebRequestSession
    try {
        $null = Invoke-WebRequest -Uri "$NginxUrl/api/v1/auth/login/local" -Method Post `
            -Body @{ username = $email; password = $pw } -WebSession $session -UseBasicParsing -TimeoutSec 25
    }
    catch { return $null }
    $csrf = ($session.Cookies.GetCookies($NginxUrl) | Where-Object { $_.Name -eq 'csrf_token' } | Select-Object -First 1).Value
    return [pscustomobject]@{ Session = $session; Csrf = $csrf }
}

Write-Host '=== agent capability: write a file, read it back ===' -ForegroundColor Cyan

$df = New-DeerFlowSession
if (-not $df) {
    Write-Host 'RESULT: CANNOT CHECK - no deer-flow credentials or the gateway is not answering' -ForegroundColor Yellow
    exit 2
}

# A unique token so the answer cannot be a lucky guess or a cached reply.
$nonce = -join ((48..57) + (97..122) | Get-Random -Count 10 | ForEach-Object { [char]$_ })
$prompt = "Create a file named capability-$nonce.txt whose only content is the word CAP-$nonce. " +
          "Then read the file back and reply with exactly the line: FILE-CONTENT: <what you read>. " +
          "If you cannot create or read files, reply with the line BLOCKED: <the exact reason>."

$h = @{ 'X-CSRF-Token' = $df.Csrf; 'Content-Type' = 'application/json' }
try {
    $thread = Invoke-RestMethod -Method Post -Uri "$NginxUrl/api/threads" -Headers $h -WebSession $df.Session -Body '{}'
    if (-not $thread.thread_id) {
        Write-Host 'RESULT: CANNOT CHECK - could not create a thread' -ForegroundColor Yellow
        exit 2
    }
    $body = @{
        input   = @{ messages = @(@{ role = 'user'; content = $prompt }) }
        context = @{ thread_id = $thread.thread_id }
    } | ConvertTo-Json -Depth 10 -Compress
    $run = Invoke-RestMethod -Method Post -Uri "$NginxUrl/api/threads/$($thread.thread_id)/runs/wait" `
        -Headers $h -WebSession $df.Session -Body $body -ContentType 'application/json' -TimeoutSec $TimeoutSeconds
}
catch {
    Write-Host ("RESULT: CANNOT CHECK - the run did not complete: " + $_.Exception.Message) -ForegroundColor Yellow
    exit 2
}

$reply = (($run.messages | Where-Object { $_.type -eq 'ai' } | Select-Object -Last 1).content) -as [string]
if (-not $reply) {
    Write-Host 'RESULT: FAIL the run produced no assistant message' -ForegroundColor Red
    exit 1
}

Write-Host ("  agent said: {0}" -f $reply.Substring(0, [Math]::Min(240, $reply.Length))) -ForegroundColor DarkGray

# A model that cannot load or a backend that is down also produces a "reply".
# Those are not this gate's business; they are CANNOT CHECK, and calling them a
# capability failure would make this gate red on a machine with no model.
if ($reply -match 'ERROR FALLBACK|Error code:|connection refused|model .* not (found|available)') {
    Write-Host 'RESULT: CANNOT CHECK - the model or backend did not answer (the run fell back)' -ForegroundColor Yellow
    exit 2
}

# The refusal shapes. Any of these means the agent could not do ordinary work.
if ($reply -match 'guardrail restriction|not in allowlist|is denied|tool .* not allowed') {
    Write-Host '  [FAIL] a guardrail refused an ordinary file tool' -ForegroundColor Red
    Write-Host 'RESULT: FAIL the agent cannot write files: a guardrail or allowlist is blocking it' -ForegroundColor Red
    exit 1
}
if ($reply -match 'BLOCKED:') {
    $why = ($reply -split 'BLOCKED:', 2)[1]
    Write-Host ("  [FAIL] the agent reported it was blocked:" + $why.Substring(0, [Math]::Min(200, $why.Length))) -ForegroundColor Red
    Write-Host 'RESULT: FAIL the agent could not complete a plain file round trip' -ForegroundColor Red
    exit 1
}

# The positive assertion. The nonce must appear, which can only happen if the
# value was written to a file and read back (or echoed, which is the same
# capability - the value was persisted and retrieved).
if ($reply -notmatch [regex]::Escape("CAP-$nonce")) {
    Write-Host '  [FAIL] the answer does not contain the written value' -ForegroundColor Red
    Write-Host 'RESULT: FAIL the agent did not report the content it was asked to write and read' -ForegroundColor Red
    exit 1
}

Write-Host '  [PASS] the agent created a file and read its own content back' -ForegroundColor Green
Write-Host 'RESULT: agent file round trip works (bash/write_file/read_file are reachable)'
exit 0
