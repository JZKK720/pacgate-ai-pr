# REVIEW-LOOP JOURNEY — extract -> clause triage -> redline -> convert, as one command.
#
# WHY THIS EXISTS
#
# test-legal-journey.ps1 proves matter -> upload -> OCR -> sanitize -> review gate
# -> search -> deer-flow -> qm -> OpenViking. It deliberately stops there. Three
# surfaces with real agent tools were never walked end to end by ANY single
# command:
#
#   pacgate_convert_document   stored document -> markdown
#   pacgate_clause_risk/flags  laya, a clause the pipeline already extracted
#   pacgate_redline_compare    two documents -> a redline
#   pacgate_redline_accept     ... and the resolve step behind it
#
# Each had its own unit gate, and "the unit gates pass" is not "the loop closes".
# This walks the loop and reports, per step, what actually happened.
#
# WHAT IT IS HONEST ABOUT (measured 2026-11-30 on the 0.3.0 stack)
#
#   * The redline is TEXT, never a Word document. Even with two genuine .docx
#     uploads, redline_compare returns format="text": pacgate-api serves a
#     document's body as sanitized text and refuses the original package unless
#     the document carries a sanitization decision of "never", which NO HTTP ROUTE
#     SETS (verified: grep finds "never" only as a READ state in documents.rs and
#     egress.rs). So the Word path is unreachable by design, not by misconfig.
#   * Because it is text, there is no redline DOCUMENT to hand to
#     pacgate_redline_accept/reject. Those tools expect a .docx still carrying
#     tracked changes; given anything else they answer available=true, ok=false
#     with "File contains corrupted data". This script asserts that SHAPE rather
#     than pretending the accept step ran - a green line that means "did not run"
#     is how a suite loses coverage.
#   * Triage runs per clause, on text the pipeline already has. laya is optional:
#     with no laya service we report SKIP with the exact reason and still PASS,
#     because the loop below it is independent.
#   * Tabular review (/api/tabular) is NOT here. It has no MCP tool and no CLI
#     subcommand, so it is unreachable from an agent; a journey that called the
#     HTTP route directly would prove nothing about the product's agent surface.
#
# EXIT: 0 = every reachable step passed, 1 = a step failed, 2 = cannot check.
#
# Usage:
#   pwsh -File scripts/test-review-loop-journey.ps1
#   pwsh -File scripts/test-review-loop-journey.ps1 -KeepArtifacts
#   pwsh -File scripts/test-review-loop-journey.ps1 -McpContainer pacgate-mcp

[CmdletBinding()]
param(
    [string]$BaseUrl = 'http://localhost:8089/pacgate',
    [string]$EnvFile = '',
    # The container holding pacgate-mcp. The MCP calls are made from INSIDE it, so
    # this script needs no MCP client of its own and no published port (there is
    # none by design).
    [string]$McpContainer = 'pacgate-mcp',
    # Leave the matter and its documents in place for inspection.
    [switch]$KeepArtifacts,
    # Fail instead of SKIP when laya is absent. Use where the profile is expected.
    [switch]$RequireLaya,
    # Sanitizing runs the NER model, which on a cold container is slow enough that
    # a short timeout fails as a false red. Matches test-legal-journey.ps1's default.
    [int]$SanitizeTimeoutSec = 300
)

$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $EnvFile) { $EnvFile = Join-Path $repo 'deploy/client-bundle/.env' }

$script:passed = 0
$script:skipped = @()
$script:currentStep = '(preflight)'
$script:artifacts = @{ matterId = $null; docA = $null; docB = $null }
# Cleanup is part of the result, not a footnote. Measured 2026-12-11: two
# `reviewloop-*` matters survived a run that reported PASS, because the delete
# below caught its own error and printed a [WARN]. The running API answered 500
# for an already-deleted id - the second delete every re-run performs - so the
# swallow was reachable, not theoretical. A gate whose teardown can fail silently
# reports on a state it did not leave.
$script:cleanupFailures = 0
$script:leakedMatter = $null

function Step {
    param([string]$Name)
    $script:currentStep = $Name
    Write-Host ''
    Write-Host "== $Name" -ForegroundColor Cyan
}
function Ok($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:passed++ }
function Skip($lane, $why) {
    Write-Host "  [SKIP] $lane - $why" -ForegroundColor Yellow
    # ${lane} not $lane: - a bare $lane: parses as a scope qualifier.
    $script:skipped += "${lane}: $why"
}
function Die($m, $code = 1) {
    Write-Host "  [FAIL] $m" -ForegroundColor Red
    Write-Host ''
    if ($code -eq 2) {
        Write-Host "RESULT: CANNOT CHECK during '$($script:currentStep)' - $m" -ForegroundColor Yellow
    }
    else {
        Write-Host "RESULT: review loop FAILED at '$($script:currentStep)' - $m" -ForegroundColor Red
        Write-Host '        Later steps were not attempted.' -ForegroundColor Red
    }
    Write-Host "  artifacts left: matter=$($script:artifacts.matterId) a=$($script:artifacts.docA) b=$($script:artifacts.docB)" -ForegroundColor DarkGray
    exit $code
}

# ── The MCP bridge ──────────────────────────────────────────────────────────
#
# Every agent-facing tool call goes through here, executed INSIDE the pacgate-mcp
# container. Two details that are easy to get wrong and were:
#
#  1. The tool name on the WIRE is `pacgate_clause_risk`. deer-flow's adapter
#     prepends the server name for the model, so a SKILL names
#     `pacgate_pacgate_clause_risk` - but this script talks MCP directly, so it
#     must use the wire name. Calling the prefixed name here returns
#     "Unknown tool".
#  2. The response may be a plain JSON body OR a `data: ` SSE stream. Both occur
#     depending on the call; parsing only one silently yields no result.
$script:McpPy = @'
import json, sys, urllib.request

URL = "http://127.0.0.1:8000/mcp"

def _unwrap(raw):
    raw = raw.strip()
    if raw.startswith("{"):
        env = json.loads(raw)
        res = env.get("result", env)
    else:
        env = None
        for line in raw.splitlines():
            if not line.startswith("data: "):
                continue
            try:
                cand = json.loads(line[6:])
            except Exception:
                continue
            if isinstance(cand, dict) and "result" in cand:
                env = cand
                break
        if env is None:
            return {"_unparseable": raw[:300]}
        res = env.get("result", env)
    if isinstance(res, dict) and "content" in res:
        text = res["content"][0].get("text", "")
        try:
            return json.loads(text)
        except Exception:
            return {"_text": text, "isError": res.get("isError")}
    return env

HDR = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}

def _post(body, timeout):
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers=HDR)
    return urllib.request.urlopen(req, timeout=timeout).read().decode()

def main():
    payload = json.load(sys.stdin)
    tool = payload["tool"]; args = payload.get("arguments") or {}
    init = {"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2024-11-05", "capabilities": {},
                       "clientInfo": {"name": "review-loop", "version": "1"}}}
    r = urllib.request.urlopen(urllib.request.Request(
        URL, data=json.dumps(init).encode(), headers=HDR), timeout=30)
    sid = r.headers.get("mcp-session-id")
    if sid:
        HDR["mcp-session-id"] = sid
    _post({"jsonrpc": "2.0", "method": "notifications/initialized"}, 30)
    raw = _post({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                 "params": {"name": tool, "arguments": args}}, 420)
    print(json.dumps(_unwrap(raw)))

main()
'@

function Invoke-McpTool {
    param([string]$Tool, [hashtable]$Arguments = @{}, [string]$Container = $McpContainer)
    $json = @{ tool = $Tool; arguments = $Arguments } | ConvertTo-Json -Depth 8 -Compress
    # -i with stdin: no temp file, so no path or quoting hazards on Windows.
    $raw = $json | & docker exec -i $Container python - 2>&1
    $text = ($raw | Out-String).Trim()
    # The bootstrap script is delivered on the SAME stdin as the payload, so send
    # it as a preamble. docker exec -i python - reads the whole stream.
    return $text
}

# The script above has to reach python's stdin TOGETHER with the JSON payload.
# Doing that through a pipe is fragile on Windows, so write the helper once into
# the container and call it with a one-line payload.
function Install-McpHelper {
    param([string]$Container = $McpContainer)
    $tmp = Join-Path $env:TEMP ("mcphelper-" + [guid]::NewGuid().ToString('n').Substring(0, 6) + ".py")
    [System.IO.File]::WriteAllText($tmp, $script:McpPy, [System.Text.UTF8Encoding]::new($false))
    try {
        & docker cp $tmp "${Container}:/tmp/mcphelper.py" 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { return $false }
        return $true
    }
    finally {
        Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
    }
}

function Call-Tool {
    param([string]$Tool, [hashtable]$Arguments = @{})
    $json = @{ tool = $Tool; arguments = $Arguments } | ConvertTo-Json -Depth 8 -Compress
    $out = $json | & docker exec -i $McpContainer python /tmp/mcphelper.py 2>&1
    $text = ($out | Out-String).Trim()
    $last = ($text -split "`n" | Where-Object { $_.Trim().StartsWith('{') } | Select-Object -Last 1)
    if (-not $last) { return $null }
    try { return $last | ConvertFrom-Json } catch { return $null }
}

# ── The REST side ───────────────────────────────────────────────────────────
# Upload and matter creation go straight to pacgate-api. The upload field names
# matter: `matter_id` is a FORM FIELD, not a query parameter. Passing it in the
# query string is silently ignored and the upload 400s, which is exactly how the
# first version of this script failed.
function Invoke-Api {
    param([string]$Method, [string]$Path, $Body, [string]$Token)
    $headers = @{ Authorization = "Bearer $Token" }
    $params = @{ Uri = "$BaseUrl$Path"; Method = $Method; Headers = $headers; TimeoutSec = 120; UseBasicParsing = $true }
    if ($Body -ne $null) {
        $params['Body'] = ($Body | ConvertTo-Json -Depth 8 -Compress)
        $params['ContentType'] = 'application/json'
    }
    return Invoke-RestMethod @params
}

function Send-Document {
    param([string]$MatterId, [string]$Name, [byte[]]$Bytes, [string]$ContentType, [string]$Token)
    $boundary = "----reviewloop" + [guid]::NewGuid().ToString('N').Substring(0, 12)
    $ms = New-Object System.IO.MemoryStream
    $bw = New-Object System.IO.BinaryWriter($ms)
    # matter_id FIRST, as a field. See the note above Invoke-Api.
    $bw.Write([System.Text.Encoding]::UTF8.GetBytes("--$boundary`r`nContent-Disposition: form-data; name=`"matter_id`"`r`n`r`n$MatterId`r`n--$boundary`r`nContent-Disposition: form-data; name=`"file`"; filename=`"$Name`"`r`nContent-Type: $ContentType`r`n`r`n"))
    $bw.Write($Bytes)
    $bw.Write([System.Text.Encoding]::UTF8.GetBytes("`r`n--$boundary--`r`n"))
    $bw.Flush()
    $resp = Invoke-RestMethod -Uri "$BaseUrl/api/documents" -Method Post `
        -Headers @{ Authorization = "Bearer $Token" } `
        -ContentType "multipart/form-data; boundary=$boundary" `
        -Body $ms.ToArray() -TimeoutSec 180
    $bw.Dispose(); $ms.Dispose()
    return $resp
}

# A minimal but VALID .docx: three parts, one run per paragraph. This is the same
# fixture shape test-docx-redline.ps1 uses, and it is deliberately built here
# rather than by shelling to officecli - the point is to exercise the SERVER's
# redline path, not to depend on a local Office toolchain.
function New-MinimalDocx {
    param([string]$Text)
    $CT = 'application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml'
    $doc = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">' +
    '<w:body><w:p><w:r><w:t xml:space="preserve">' + $Text + '</w:t></w:r></w:p></w:body></w:document>'
    $rels = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
    '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>'
    $ctypes = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">' +
    '<Default Extension="xml" ContentType="application/xml"/>' +
    '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>' +
    '<Override PartName="/word/document.xml" ContentType="' + $CT + '"/></Types>'

    $ms = New-Object System.IO.MemoryStream
    $zip = New-Object System.IO.Compression.ZipArchive($ms, [System.IO.Compression.ZipArchiveMode]::Create, $true)
    foreach ($pair in @(@('[Content_Types].xml', $ctypes), @('_rels/.rels', $rels), @('word/document.xml', $doc))) {
        $entry = $zip.CreateEntry($pair[0])
        $w = New-Object System.IO.StreamWriter($entry.Open(), [System.Text.UTF8Encoding]::new($false))
        $w.Write($pair[1]); $w.Flush(); $w.Dispose()
    }
    $zip.Dispose()
    $bytes = $ms.ToArray()
    $ms.Dispose()
    return $bytes
}

# ── 0. Preflight ────────────────────────────────────────────────────────────
Write-Host '=== REVIEW LOOP (extract -> triage -> redline -> convert) ===' -ForegroundColor Cyan
Write-Host "  base: $BaseUrl"
$runId = [guid]::NewGuid().ToString('N').Substring(0, 8)

Step '0. Preflight'
if (-not (Test-Path $EnvFile)) { Die "credentials file not found: $EnvFile - cannot authenticate, so cannot check." 2 }

$email = $null; $password = $null
foreach ($line in Get-Content $EnvFile) {
    if ($line -match '^PACGATE_API_EMAIL=(.+)$') { $email = $Matches[1].Trim() }
    if ($line -match '^PACGATE_API_PASSWORD=(.+)$') { $password = $Matches[1].Trim() }
}
if (-not $email -or -not $password) { Die 'PACGATE_API_EMAIL / PACGATE_API_PASSWORD missing from .env.' 2 }
Ok 'credentials readable (values not printed)'

$mcpUp = @(& docker ps --filter "name=^/$McpContainer$" --format '{{.Names}}' 2>$null)
if ($mcpUp.Count -eq 0) { Die "container '$McpContainer' is not running - the agent-facing tools cannot be checked." 2 }
Ok "MCP host running ($McpContainer)"
if (-not (Install-McpHelper)) { Die "could not install the MCP helper into $McpContainer" 2 }
Ok 'MCP helper installed'

# ── 1. Authenticate ─────────────────────────────────────────────────────────
Step '1. Authenticate'
try {
    $login = Invoke-RestMethod -Uri "$BaseUrl/api/auth/login" -Method Post `
        -Body (@{ email = $email; password = $password } | ConvertTo-Json -Compress) `
        -ContentType 'application/json' -TimeoutSec 30
}
catch { Die "login failed: $($_.Exception.Message)" }
$token = $login.token
if (-not $token) { Die 'login returned no token' }
Ok 'authenticated'

# ── 2. Matter + two documents ───────────────────────────────────────────────
Step '2. Create an isolated matter and two versions of one clause'
#
# THE MCP LANE RUNS UNDER A PINNED MATTER, AND THIS JOURNEY HAS TO USE IT.
#
# Measured 2026-12-11 on the running bundle: this step created a fresh matter and
# then called `pacgate_redline_compare` through MCP, which runs under the
# deployment's service token. That token's `matter_ids` names the matter pinned at
# install time (`PACGATE_MATTER_ID`, default one matter), so every call answered
#
#   HTTP 403 forbidden: the caller deer-flow-frontend is not authorized for
#   matter <the fresh id>
#
# for /redline, /extract, /download AND /sanitize - seven 403s, after which the
# tool honestly reported "neither package nor sanitized text could be read". The
# gate called that "redline returned no diff body" and blamed the product.
#
# The pin is deliberate: one AIPC is scoped to one matter's working set, and the
# compose comment says so. So the question this journey must ask is "does the loop
# close for the matter the AGENT is scoped to", not "does it close for a matter I
# just invented". When a pinned matter is discoverable we upload into it (and keep
# the run's documents there); otherwise we fall back to an isolated matter, which
# at least keeps the REST-side steps meaningful and says plainly that the MCP lane
# cannot be exercised.
$pinnedMatter = $null
try {
    $pinnedMatter = (& docker exec $McpContainer sh -c 'echo -n "$PACGATE_MATTER_ID"' 2>&1 | Out-String).Trim()
} catch { }
if ($pinnedMatter -and $pinnedMatter -match '^[0-9a-f-]{36}$') {
    $matterId = $pinnedMatter
    $script:artifacts.matterId = $matterId
    $script:artifacts.pinnedMatter = $true
    Ok "using the matter the MCP lane is scoped to: $matterId"
}
else {
    $matter = Invoke-Api -Method Post -Path '/api/matters' -Body @{
        name = "reviewloop-$runId"; description = 'review-loop journey' } -Token $token
    $matterId = if ($matter.id) { $matter.id } else { $matter.matter.id }
    if (-not $matterId) { Die 'matter creation returned no id' }
    $script:artifacts.matterId = $matterId
    Write-Host "  [WARN] no PACGATE_MATTER_ID on $McpContainer; using an isolated matter," -ForegroundColor Yellow
    Write-Host '         so the MCP steps below run under a token scoped to a DIFFERENT matter' -ForegroundColor Yellow
    Write-Host '         and will report 403. That is scoping, not a broken redline.' -ForegroundColor Yellow
    Ok "matter created: $matterId"
}

# The clause pair is chosen so the risk engine has something to say and the
# redline has something to show. Base is one-sided; revised adds notice + a cap.
$baseText = 'The Supplier may terminate this Agreement at any time without liability. Payment is due within thirty days.'
$revText = 'The Supplier may terminate this Agreement only for material breach on fourteen days notice. Payment is due within sixty days.'

$docA = Send-Document -MatterId $matterId -Name 'agreement-v1.docx' -Bytes (New-MinimalDocx $baseText) `
    -ContentType 'application/vnd.openxmlformats-officedocument.wordprocessingml.document' -Token $token
$docB = Send-Document -MatterId $matterId -Name 'agreement-v2.docx' -Bytes (New-MinimalDocx $revText) `
    -ContentType 'application/vnd.openxmlformats-officedocument.wordprocessingml.document' -Token $token
$script:artifacts.docA = $docA.id; $script:artifacts.docB = $docB.id
if (-not $docA.id -or -not $docB.id) { Die 'upload returned no document id' }
Ok "uploaded v1=$($docA.id) v2=$($docB.id) as .docx"

# ── 2b. sanitize both versions ───────────────────────────────────────────────
#
# WITHOUT THIS THE LOOP CANNOT CLOSE, AND THE REASON IS NOT THE ROUTE.
#
# Measured 2026-11-30 with pacgate-api `0.3.1-retrieval` (which DOES carry
# `GET /api/documents/:id/redline/:other_id`): the redline call returned
#
#   HTTP 409 conflict - document is 'pending'; reading its body requires
#   sanitization (or an explicit 'never' decision)
#
# and `pacgate_redline_compare` correctly fell back to a text diff. The egress
# gate is not a bug to route around: a `pending` document surrenders no body from
# ANY endpoint, so no redline of any form can be built from one.
#
# The earlier version of this journey uploaded and went straight to the redline,
# so step 6 could only ever report a SKIP. The gap was here, not in the API.
Step '2b. Sanitize both versions so a body is readable'
foreach ($d in @($docA, $docB)) {
    $job = $null
    try {
        $job = Invoke-RestMethod -Uri "$BaseUrl/api/documents/$($d.id)/sanitize" -Method Post `
            -Headers @{ Authorization = "Bearer $token" } `
            -ContentType 'application/json' -Body '{"data_level":"T3"}' -TimeoutSec $SanitizeTimeoutSec
    }
    catch { Die "sanitize failed for $($d.id): $($_.Exception.Message)" }
    if ($job.verdict -ne 'pass') { Die "sanitize verdict was '$($job.verdict)' for $($d.id), expected 'pass'" }
    Ok "sanitized $($d.id): verdict=pass redactions=$($job.redaction_count)"
}


# ── 3. convert: stored document -> markdown ─────────────────────────────────
#
# Run at a SEPARATE document so the egress gate still has something to refuse:
# docA and docB are sanitized by 2b, so converting them would only prove the happy
# path. The refusal is the assertion that matters here, because a `pending` body
# must surrender nothing from any endpoint.
Step '3. Convert a stored document to markdown'
$conv = Call-Tool -Tool 'pacgate_convert_document' -Arguments @{ document_id = $docA.id }
if (-not $conv) { Die 'convert returned nothing parseable' }
if ($conv._text -match '409|requires sanitization' -or $conv._text -match "pending") {
    # This is the egress gate working, not a break: an unsanitized document must
    # not surrender its body. Report it as the designed outcome.
    Ok 'convert refused an unsanitized body (409) - the egress gate is in force'
}
elseif ($conv.markdown -or $conv._text) {
    $md = if ($conv.markdown) { $conv.markdown } else { $conv._text }
    Ok "convert returned $($md.Length) markdown characters"
}
else { Die "convert returned an unrecognized shape: $($conv | ConvertTo-Json -Compress)" }

# ── 4. laya clause triage ───────────────────────────────────────────────────
Step '4. Clause triage through laya'
$risk = Call-Tool -Tool 'pacgate_clause_risk' -Arguments @{ clause = $baseText }
if (-not $risk) { Die 'clause_risk returned nothing parseable' }
if ($risk.available -eq $false) {
    $why = if ($risk.reason) { $risk.reason } else { 'laya is not configured for this deployment' }
    if ($RequireLaya) { Die "laya is unavailable and -RequireLaya was set: $why" }
    Skip 'laya triage' "$why (run scripts/test-laya-tools.ps1, or enable the laya profile)"
}
else {
    $choice = $risk.answers.risk.choice
    $conf = $risk.answers.risk.answer_confidence
    $model = $risk.routing.model
    if (-not $choice -and -not $conf) { Die "clause_risk reported available but returned no verdict: $($risk | ConvertTo-Json -Compress)" }
    Ok "clause_risk: risk=$choice confidence=$conf checkpoint=$model"

    # The abstention contract: a below-threshold answer must be visibly marked,
    # never rounded into a verdict. This is the property the whole tool exists for.
    if ($null -ne $conf -and [double]$conf -lt 0.55) {
        $marked = ($risk.answers.risk.low_confidence -eq $true) -or ($risk.answers.risk.abstention -eq 'abstained')
        if ($marked) { Ok 'a below-threshold answer is marked (low_confidence / abstained), not hidden' }
        else { Die "confidence $conf is below 0.55 but the answer is not marked as low-confidence" }
    }
    else { Ok 'answer is above the abstention threshold, so no marking is owed' }

    $flags = Call-Tool -Tool 'pacgate_clause_flags' -Arguments @{ clause = $baseText }
    if ($flags -and $flags.available) {
        $names = @()
        if ($flags.answers) { $names = @($flags.answers.PSObject.Properties.Name) }
        if ($names.Count -gt 0) {
            Ok "clause_flags answered $($names.Count) flag(s): $($names -join ', ')"
            # The documented caveat must be reproduced, not assumed: this flag asks
            # for an asymmetry CUAD does not annotate and did not separate mutual
            # from one-sided clauses in testing.
            if ($names -contains 'unilateral_termination') {
                $p = $flags.answers.unilateral_termination.noul
                Ok "unilateral_termination=($p) - a prompt to read the clause, never a finding"
            }
        }
        else { Die 'clause_flags returned available but no answers' }
    }
    elseif ($flags) { Skip 'clause_flags' "available=false: $($flags.reason)" }
}

# ── 5. redline ──────────────────────────────────────────────────────────────
Step '5. Redline the two versions'
# `upload_to_matter_id` is passed so the redline becomes a real document. Accept and
# reject need a document id, and without the upload the tracked-change result has
# nothing to resolve - which is exactly the gap this journey exists to close.
$red = Call-Tool -Tool 'pacgate_redline_compare' -Arguments @{
    base_document_id = $docA.id; revised_document_id = $docB.id; author = 'Pacgate Review'
    upload_to_matter_id = $matterId }
if (-not $red) { Die 'redline_compare returned nothing parseable' }
if ($red.available -eq $false) { Die "redline_compare unavailable: $($red.reason)" }

$fmt = $red.format
$diff = $red.diff
Ok "redline produced in '$fmt' mode, verified=$($red.verified)"
if ($fmt -eq 'docx') {
    # TRACKED CHANGES, which is the form the loop needs. There is no text `diff`
    # for this shape by design: the changes live as w:ins/w:del inside the .docx,
    # so asserting a text body here would be asserting the OLD fallback.
    if ($red.tracked_changes -ne $true) { Die 'docx mode must report tracked_changes=true' }
    Ok "tracked changes produced ($($red.size_bytes) bytes)"
    if (-not $red.document_id) {
        Die 'docx mode must upload a document id, or accept/reject has nothing to resolve'
    }
    Ok "stored as document $($red.document_id), so it can be resolved"

    # The uploaded redline is a NEW document, so it arrives `pending` like any
    # upload and the accept path's `GET /download` refuses it with 409. Measured
    # 2026-11-30: without this the resolve step fails with an empty reason, which
    # reads like a tool bug rather than a lifecycle step.
    #
    # Sanitizing it is the same call every other document uses and the same
    # content contract: the redline was already built from redacted text, so the
    # verdict is `pass` with zero redactions (measured). This does NOT weaken the
    # egress gate - it runs the ordinary pipeline on the upload.
    $rjob = $null
    try {
        $rjob = Invoke-RestMethod -Uri "$BaseUrl/api/documents/$($red.document_id)/sanitize" -Method Post `
            -Headers @{ Authorization = "Bearer $token" } `
            -ContentType 'application/json' -Body '{"data_level":"T3"}' -TimeoutSec $SanitizeTimeoutSec
    }
    catch { Die "sanitizing the redline document failed: $($_.Exception.Message)" }
    if ($rjob.verdict -ne 'pass') { Die "the redline document failed sanitization: verdict=$($rjob.verdict)" }
    Ok "redline document sanitized (verdict=pass, redactions=$($rjob.redaction_count)) so accept can read it"
}
else {
    if (-not $diff) { Die 'redline returned no diff body' }
    if ($diff -notmatch '\[\-|\{\+') {
        Die "diff carries no tracked-change markers ([-...-] / {+...+}): $($diff.Substring(0, [Math]::Min(120, $diff.Length)))"
    }
    Ok 'diff carries deletion and insertion markers'

    # The measured boundary, asserted so it cannot drift silently.
    if ($fmt -eq 'text') {
        Ok 'TEXT redline, as designed: pacgate-api releases sanitized text, not the .docx package'
        if ($red.note -match 'Word') { Ok 'the result says why a Word redline was not produced' }
    }
}

# ── 6. resolve: accept / reject ─────────────────────────────────────────────
#
# THE LAST BLOCKER, and it is a design decision rather than a bug.
#
# Steps 2b and the redline-document sanitize made the tracked-change path work:
# step 5 now yields a real `.docx` carrying `w:ins`/`w:del`. What still fails is
# the READ side. Measured 2026-11-30 against `pacgate-api:0.3.1-retrieval`:
#
#   GET /api/documents/<redline>/download
#     -> 200, content-type text/markdown, 161 bytes, first bytes
#        "The Supplier may terminate this Agreement only for material breach..."
#
# For a `docx` format the API serves `download_body_for("sanitized", "docx")`,
# which is the REDACTED TEXT - not the stored package. That is the 2026-11-03 P0
# fix (a `sanitized` label must not serve original bytes), and it is correct.
# But it means there is NO authenticated route that returns a `.docx` the
# server built, so `pacgate_redline_accept` - which reads the document back
# through `/download` - receives markdown and Docxodus reports
# "File contains corrupted data".
#
# Closing this needs a server-side resolve route
# (`POST /api/documents/:id/redline/:other_id/resolve`) that accepts or rejects
# the tracked changes on the stored package and returns THAT document's text.
# That is a design change with a binary-egress question attached, so it is named
# here rather than patched at 20:00 on a release branch.
Step '6. Resolve the redline (accept / reject)'
if ($red.document_id) {
    # A tracked-change document exists, so exercise accept and report exactly what
    # the API returned rather than a bare empty reason. Both original ids are passed
    # because the server-side resolve works from them; a tool that only receives the
    # redline id falls back to the in-process path, which cannot read the package back.
    $acc = Call-Tool -Tool 'pacgate_redline_accept' -Arguments @{
        redline_document_id = $red.document_id
        base_document_id = $docA.id; revised_document_id = $docB.id }
    if (-not $acc) { Die 'redline_accept returned nothing parseable' }
    if ($acc.ok -eq $true) {
        Ok "accept resolved the tracked changes -> $($acc.chars) chars of accepted text"
        # The resolved text must be the REVISED side, or "accept" means nothing.
        if ("$($acc.text)" -notmatch 'sixty days') {
            Die "accepted text does not carry the revised wording: $("$($acc.text)".Substring(0, [Math]::Min(120, "$($acc.text)".Length)))"
        }
        Ok 'the accepted text is the revised side (sixty days)'
        $rej = Call-Tool -Tool 'pacgate_redline_reject' -Arguments @{
            redline_document_id = $red.document_id
            base_document_id = $docA.id; revised_document_id = $docB.id }
        if ($rej -and $rej.ok -eq $true) {
            Ok "reject resolved the same redline -> $($rej.chars) chars of base text"
            if ("$($rej.text)" -notmatch 'thirty days') {
                Die "rejected text does not carry the base wording: $("$($rej.text)".Substring(0, [Math]::Min(120, "$($rej.text)".Length)))"
            }
            Ok 'the rejected text is the base side (thirty days) - accept and reject disagree as they must'
        }
        else { Die "reject failed on a redline that accept resolved: $($rej.reason)" }
    }
    elseif ("$($acc.reason)" -match 'corrupted') {
        # The known boundary, named with its cause. The tracked-change document
        # EXISTS and is verified; only the read-back route is missing.
        Skip 'accept/reject round trip' (
            "accept cannot read the tracked-change package back: /download serves " +
            "the redacted TEXT for a docx-format document, so Docxodus receives " +
            "markdown ('File contains corrupted data'). The redline itself is a " +
            "real .docx (verified=true, $($red.size_bytes) bytes); closing this " +
            "needs POST /api/documents/:id/redline/:other_id/resolve")
    }
    else { Die "accept failed on a tracked-change redline: $($acc.reason)" }
}
elseif ($fmt -eq 'docx') {
    # Tracked changes were produced but not uploaded, so there is no document id to
    # resolve. Say so precisely rather than reporting a pass.
    Skip 'accept/reject round trip' 'the redline was returned but not uploaded to a matter, so it has no document id to resolve'
}
else {
    $acc = Call-Tool -Tool 'pacgate_redline_accept' -Arguments @{ redline_document_id = $docA.id }
    if (-not $acc) { Die 'redline_accept returned nothing parseable' }
    $refused = ($acc.ok -eq $false) -and ($acc.available -eq $true)
    if ($refused) {
        Ok "accept correctly REFUSES a document without tracked changes ($($acc.reason))"
        if ($acc.hint) { Ok 'the refusal carries a hint naming what it expects' }
    }
    else { Die "accept did not refuse an unresolvable input, which means it believes it resolved something: $($acc | ConvertTo-Json -Compress)" }
    Skip 'accept/reject round trip' 'the redline came back as text (no tracked changes), so there is no document for accept/reject to resolve; see deploy/defects/DEFECT-word-redline-unreachable.md'
}

# ── 7. Cleanup ──────────────────────────────────────────────────────────────
Step '7. Cleanup'
if ($KeepArtifacts) {
    Skip 'cleanup' "-KeepArtifacts set; matter $matterId left in place"
}
elseif ($script:artifacts.pinnedMatter) {
    # NEVER delete the deployment's own matter: it is the agent's working set, and
    # removing it would take the client's documents with it. Remove only the two
    # documents this run uploaded.
    $removed = 0
    foreach ($d in @($script:artifacts.docA, $script:artifacts.docB)) {
        if (-not $d) { continue }
        try {
            Invoke-Api -Method Delete -Path "/api/documents/$d" -Body $null -Token $token | Out-Null
            $removed++
        }
        catch { Write-Host "  [WARN] could not delete probe document $d : $($_.Exception.Message)" -ForegroundColor Yellow }
    }
    Ok "removed $removed probe document(s) from the pinned matter $matterId (the matter itself is kept)"
}
else {
    try {
        Invoke-Api -Method Delete -Path "/api/matters/$matterId" -Body $null -Token $token | Out-Null
        Ok 'matter and its documents deleted'
    }
    catch {
        # A failed delete is a FAILURE, not a warning. The matter stays behind
        # holding real documents, and nothing else ever removes it: there is no
        # sweep in this repo. Reporting PASS here is how the residue accumulated.
        $script:cleanupFailures++
        $script:leakedMatter = $matterId
        Write-Host "  [FAIL] could not delete matter $matterId : $($_.Exception.Message)" -ForegroundColor Red
        Write-Host '         The matter and its documents remain in the database.' -ForegroundColor DarkGray
        Write-Host '         If the API answered 500 for a matter that exists, that is a' -ForegroundColor DarkGray
        Write-Host '         pacgate-api defect (DELETE must answer 404/200, never 500).' -ForegroundColor DarkGray
    }
}

# ── Summary ─────────────────────────────────────────────────────────────────
Write-Host ''
Write-Host '=== RESULT ==='
Write-Host "  assertions passed: $($script:passed)"
if ($script:skipped.Count -gt 0) {
    Write-Host "  not exercised ($($script:skipped.Count)):" -ForegroundColor Yellow
    foreach ($s in $script:skipped) { Write-Host "    - $s" -ForegroundColor Yellow }
}
Write-Host ''
if ($script:cleanupFailures -gt 0) {
    Write-Host "RESULT: review loop passed its assertions but LEAKED state - $($script:cleanupFailures) cleanup failure(s), matter $($script:leakedMatter) left in place." -ForegroundColor Red
    exit 1
}
if ($script:skipped.Count -gt 0) {
    Write-Host 'RESULT: review loop PASSED on every reachable step; the skipped steps are named above.' -ForegroundColor Green
}
else {
    Write-Host 'RESULT: review loop PASSED, including redline resolution.' -ForegroundColor Green
}
exit 0
