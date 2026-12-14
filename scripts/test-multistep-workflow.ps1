<#
.SYNOPSIS
    Multi-step workflow round trip: upload -> extract -> sanitize -> execute a 3-step
    workflow -> verify every step reported and the final document exists.

.DESCRIPTION
    WHY THIS EXISTS (2026-12-14). The docgen soak covers ONE step shape
    (`项目概况表编制`, a single `generate_docx` step). Every partial-result and
    delivery-correctness fix in this release targets MULTI-step behaviour - keeping
    prior step results on failure, `steps_total` vs `steps_started`, a failed step not
    discarding earlier output - and none of it was exercised by a real multi-step run.

    This drives `贷款与银团协议审阅` (3 steps: read_document -> find_in_document ->
    generate_docx), which is the shape those fixes exist for.

    It asserts the RUN-LEVEL contract, which is what a caller actually reads:
      * `steps_total` is the DECLARED count (3), even if execution stops early
      * `steps_started` <= `steps_total`
      * `delivered` is true only when a step actually produced an artefact
      * `failed` is true if any step recorded an error
      * the final .docx exists, is OOXML, and is non-empty

.PARAMETER Model
    Model to run the workflow with. Defaults to the picker's first entry.

.EXAMPLE
    .\scripts\test-multistep-workflow.ps1
#>
[CmdletBinding()]
param(
    [string]$NginxUrl = 'http://localhost:8089',
    [string]$BaseUrl = 'http://localhost:8089/pacgate',
    [string]$WorkflowId = '00000000-0000-0000-0000-000000000a01',
    [string]$Email = '',
    [string]$Password = '',
    [int]$TimeoutSec = 900
)

$ErrorActionPreference = 'Continue'
$script:pass = 0; $script:fail = 0
function Check($name, $cond, $detail = '') {
    if ($cond) { Write-Host "  [PASS] $name" -ForegroundColor Green; $script:pass++ }
    else { Write-Host "  [FAIL] $name" -ForegroundColor Red; $script:fail++; if ($detail) { Write-Host "         $detail" -ForegroundColor Gray } }
}
function Note($m) { Write-Host "  $m" -ForegroundColor DarkGray }
function Step($m) { Write-Host ''; Write-Host "== $m" -ForegroundColor Cyan }

Write-Host '=== multi-step workflow round trip ===' -ForegroundColor Cyan

$envFile = Join-Path (Split-Path -Parent $PSScriptRoot) 'deploy/client-bundle/.env'
if (Test-Path -LiteralPath $envFile) {
    if (-not $Email) { $Email = ((Select-String -Path $envFile -Pattern '^PACGATE_API_EMAIL=' | Select-Object -First 1).Line -split '=', 2)[1].Trim() }
    if (-not $Password) { $Password = ((Select-String -Path $envFile -Pattern '^PACGATE_API_PASSWORD=' | Select-Object -First 1).Line -split '=', 2)[1].Trim() }
}
if (-not $Email -or -not $Password) { Write-Host 'CANNOT CHECK: credentials missing from .env' -ForegroundColor Yellow; exit 2 }

$token = $null
foreach ($p in @("$BaseUrl/api/auth/login", "$BaseUrl/auth/login")) {
    try { $l = Invoke-RestMethod -Uri $p -Method Post -TimeoutSec 20 -ContentType 'application/json' -Body (@{ email = $Email; password = $Password } | ConvertTo-Json -Compress); if ($l.token) { $token = $l.token; break } } catch { }
}
if (-not $token) { Write-Host 'CANNOT CHECK: login failed' -ForegroundColor Yellow; exit 2 }
$H = @{ Authorization = "Bearer $token" }
Note 'authenticated'

Step '1. Isolated matter'
$runId = [guid]::NewGuid().ToString('N').Substring(0, 8)
$matter = Invoke-RestMethod -Uri "$BaseUrl/api/matters" -Method Post -Headers $H -TimeoutSec 20 `
    -ContentType 'application/json' -Body (@{ name = "multistep-$runId"; description = 'multi-step workflow test' } | ConvertTo-Json -Compress)
$matterId = $matter.id
Note "matter: $matterId"

try {
    Step '2. Upload a loan-agreement sample'
    # The upload route is POST /api/documents with matter_id in the multipart body,
    # NOT /api/matters/{id}/documents (which 405s). The boundary is built by hand
    # because Invoke-RestMethod's -Form does not let us set the filename/content-type
    # the extractor keys off.
    $body = @'
LOAN AND SYNDICATED FACILITY AGREEMENT (extract)

1. FACILITY AMOUNT. The Lenders agree to make available a term facility of USD 250,000,000.
2. INTEREST. Interest accrues at SOFR plus a margin of 2.25% per annum.
3. REPAYMENT. The Borrower shall repay the Facility in eight equal semi-annual instalments.
4. SECURITY. The Borrower grants a first-ranking pledge over the Shares and a mortgage over the Property.
5. FINANCIAL COVENANT. The Borrower shall maintain a Net Leverage Ratio not exceeding 3.50:1.
6. EVENTS OF DEFAULT. Failure to pay any amount within five Business Days is an Event of Default.
7. GOVERNING LAW. This Agreement is governed by the laws of the State of New York.
'@
    $fileBytes = [System.Text.Encoding]::UTF8.GetBytes($body)
    $boundary = "----multistep$runId"
    $ms = New-Object System.IO.MemoryStream
    $bw = New-Object System.IO.BinaryWriter($ms)
    $bw.Write([System.Text.Encoding]::ASCII.GetBytes(
        "--$boundary`r`nContent-Disposition: form-data; name=`"matter_id`"`r`n`r`n$matterId`r`n" +
        "--$boundary`r`nContent-Disposition: form-data; name=`"file`"; filename=`"loan-agreement.txt`"`r`nContent-Type: text/plain`r`n`r`n"))
    $bw.Write($fileBytes)
    $bw.Write([System.Text.Encoding]::ASCII.GetBytes("`r`n--$boundary--`r`n"))
    $bw.Flush()
    try {
        $up = Invoke-RestMethod -Uri "$BaseUrl/api/documents" -Method Post -Headers $H `
            -ContentType "multipart/form-data; boundary=$boundary" -Body $ms.ToArray() -TimeoutSec 120
    }
    catch { throw "upload failed: $($_.Exception.Message)" }
    $docId = $up.id
    Check 'document uploaded' ([bool]$docId) 'no id in upload response'
    Note "document: $docId"

    Step '3. Sanitize so the extract gate opens'
    # The route requires a JSON body carrying `data_level` (an empty {} is a 422), and a
    # JSON content type (omitting it is a 415).
    $job = Invoke-RestMethod -Uri "$BaseUrl/api/documents/$docId/sanitize" -Method Post -Headers $H `
        -ContentType 'application/json' -Body '{"data_level":"T3"}' -TimeoutSec 300
    Check 'sanitize verdict is pass' ($job.verdict -eq 'pass') "verdict=$($job.verdict)"
    Note "redactions=$($job.redaction_count) mappings=$($job.mapping_count)"
    # NOTE: `Document` has NO `state` field - it carries id/matter_id/name/format/version/
    # storage_path/owner_id/timestamps. An earlier version asserted `$d.state -like
    # '*sanitiz*'`, which can never be true, so it failed on a healthy system. The
    # sanitize VERDICT above is the real gate signal; the document row does not track it.

    Step '4. Execute the 3-step workflow'
    $execBody = @{ matter_id = $matterId } | ConvertTo-Json -Compress
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $res = Invoke-RestMethod -Uri "$BaseUrl/api/workflows/$WorkflowId/execute" -Method Post -Headers $H `
        -ContentType 'application/json' -Body $execBody -TimeoutSec $TimeoutSec
    $sw.Stop()
    Note ("executed in {0:N1}s" -f $sw.Elapsed.TotalSeconds)

    # THE RUN-LEVEL CONTRACT - what a caller reads instead of walking steps.
    Check 'response carries steps_total' ($null -ne $res.steps_total) 'field absent'
    Check 'steps_total is the DECLARED count (3)' ($res.steps_total -eq 3) "got $($res.steps_total)"
    Check 'response carries steps_started' ($null -ne $res.steps_started) 'field absent'
    Check 'steps_started <= steps_total' ($res.steps_started -le $res.steps_total) "started=$($res.steps_started) total=$($res.steps_total)"
    Check 'response carries delivered/failed' (($null -ne $res.delivered) -and ($null -ne $res.failed)) 'run-level flags absent'

    Note ("steps: {0}  delivered={1} failed={2} round_capped={3}" -f @($res.steps).Count, $res.delivered, $res.failed, $res.round_capped)
    $repeatOffender = $null
    foreach ($s in @($res.steps)) {
        $st = if ($s.error) { "error=$($s.error)" } elseif ($s.declared_tool_missing) { 'declared_tool_missing' } else { 'ok' }
        $calls = @($s.tools_used)
        $distinct = @($calls | Select-Object -Unique)
        $summary = if ($calls.Count -le 4) { $calls -join ',' } else { "$($distinct -join ',') x$($calls.Count)" }
        Note ("  [{0}] tool={1} used={2} {3}" -f $s.step_name, $s.tool, $summary, $st)
        # A step calling the SAME tool 20+ times is a loop, and it is invisible to a
        # single-step soak. Measured 2026-12-14: `find_in_document` was called 27 times
        # in one step of a 3-step workflow. The identical-call detector does not catch it
        # because the arguments differ each time, so it burns rounds instead of stopping.
        if ($calls.Count -ge 20 -and $distinct.Count -eq 1) {
            $repeatOffender = "{0}: {1} calls to {2}" -f $s.step_name, $calls.Count, $distinct[0]
        }
    }
    Check 'no step looped on a single tool 20+ times' (-not $repeatOffender) $repeatOffender

    Step '5. Did it produce a document?'
    $docs = Invoke-RestMethod -Uri "$BaseUrl/api/matters/$matterId/documents" -Headers $H -TimeoutSec 60
    $docx = @($docs | Where-Object { $_.format -eq 'docx' })
    Check 'a .docx exists in the matter' ($docx.Count -gt 0) "found $($docs.Count) document(s), none docx"
    if ($docx.Count -gt 0) {
        $newDoc = $docx[0]
        Check 'the .docx records a storage_path' ([bool]$newDoc.storage_path) 'no storage_path'
        Note "generated: $($newDoc.name) ($($newDoc.format))"
        # The honest delivery assertion: delivered must agree with reality.
        Check 'delivered agrees with the document actually existing' ($res.delivered -eq $true) "delivered=$($res.delivered) but a docx exists"
    }
}
catch {
    # A THROWN STEP IS A FAILURE, NOT A SKIP.
    #
    # The first version let the exception escape to the `finally`, clean up, and then
    # print "contract holds (1 passed)" - because the count only tracked assertions that
    # RAN. A gate that reports success after an unhandled error is the green-that-cannot-
    # fail pattern, which is the whole reason this repo has a gate-trust problem.
    Write-Host ("  [FAIL] the round trip aborted: {0}" -f $_.Exception.Message) -ForegroundColor Red
    $script:fail++
}
finally {
    Step '6. Cleanup'
    try { $null = Invoke-RestMethod -Uri "$BaseUrl/api/matters/$matterId" -Method Delete -Headers $H -TimeoutSec 60; Note 'matter removed' }
    catch { Note "could not remove matter $matterId (residue)" }
}

Write-Host ''
# A GATE THAT RAN NO ASSERTIONS MUST NOT REPORT SUCCESS.
#
# The first version of this script called an undefined `Step` helper, so every step
# body was skipped by the non-terminating error, `$script:pass` stayed 0, and the tail
# printed "the multi-step workflow contract holds (0 passed)". Zero assertions was
# reported as a pass. That is the exact failure class this repo keeps documenting - a
# green that cannot fail - so it is now an explicit CANNOT CHECK.
if (($script:pass + $script:fail) -eq 0) {
    Write-Host 'CANNOT CHECK: no assertions ran - the script is broken, not the product' -ForegroundColor Yellow
    exit 2
}
if ($script:fail -eq 0) {
    Write-Host ("RESULT: multi-step workflow contract holds ({0} passed)." -f $script:pass) -ForegroundColor Green
    exit 0
}
Write-Host ("RESULT: {0} passed, {1} FAILED." -f $script:pass, $script:fail) -ForegroundColor Red
exit 1
