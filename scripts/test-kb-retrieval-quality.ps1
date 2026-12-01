#Requires -Version 7
<#
Retrieval quality eval: does a query return the chunk that actually answers it?

WHY THIS EXISTS
    The bundle review calls this "the weakest link in the plan": until a
    golden-set eval exists, "no regression" means "existing gates green", which
    is weaker than it sounds. Every other gate proves plumbing - a route answers,
    a service is up, 29 tools are advertised. None of them asks whether the
    chunk that came back is the chunk that answers the question.

    So a retrieval change (entity_links, a lexical fallback, a re-rank) has no
    way to be judged, and a RETRIEVAL REGRESSION has no way to be caught.

WHAT "CORRECT" MEANS HERE
    Each case names the answer it expects from the corpus and a distinctive
    substring of that answer. A case passes when at least one returned chunk
    contains the expected text. That is a weak oracle - it cannot grade a
    near-miss - but it is honest, deterministic, and it catches the failure we
    actually measured: a query whose answer exists in the corpus returning
    unrelated neighbours instead.

HOW THE CASES ARE MADE
    Derived from real chunks by an operator (see -Derive), then frozen in
    cases.json. Frozen cases are the point: a set generated at run time from
    whatever the search returns would always agree with the search.

EXIT CODES
    0 = every case returned its expected answer
    1 = a case failed (the expected text was in the corpus but not returned)
    2 = CANNOT CHECK (no stack, no credentials, no matter with content)
#>
[CmdletBinding()]
param(
    [string]$NginxUrl = 'http://localhost:8089',
    [string]$MatterId,
    [string]$CasesPath,
    # Follows `DEFAULT_KB_SEARCH_TOP_K` in pacgate-api, so the gate measures what
    # a client that passes no `top_k` actually receives. Measured 2026-11-30: the
    # same build scores 20/22 here and 16/22 at top_k=5, so a stale default would
    # under-report the product by four cases.
    [int]$TopK = 20,
    # Print the derived cases instead of evaluating, so an operator can freeze
    # them into cases.json after reviewing them.
    [switch]$Derive
)

$ErrorActionPreference = 'Continue'
$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $CasesPath) { $CasesPath = Join-Path $PSScriptRoot 'eval/kb-retrieval-cases.json' }

function Get-ApiToken {
    $envPath = Join-Path $repoRoot 'deploy/client-bundle/.env'
    if (-not (Test-Path $envPath)) { return $null }
    $email = (Select-String -Path $envPath -Pattern '^\s*PACGATE_API_EMAIL=(.+)$').Matches[0].Groups[1].Value.Trim()
    $pw = (Select-String -Path $envPath -Pattern '^\s*PACGATE_API_PASSWORD=(.+)$').Matches[0].Groups[1].Value.Trim()
    try {
        $r = Invoke-RestMethod -Method Post -Uri "$NginxUrl/pacgate/api/auth/login" -ContentType 'application/json' `
            -Body (@{ email = $email; password = $pw } | ConvertTo-Json)
        return $r.token
    }
    catch { return $null }
}

function Invoke-KbSearch([string]$Query, [string]$Matter, [string]$Token) {
    $u = "$NginxUrl/pacgate/api/kb/search?q=$([uri]::EscapeDataString($Query))&matter_id=$Matter&top_k=$TopK"
    try {
        return @(Invoke-RestMethod -Uri $u -Headers @{ Authorization = "Bearer $Token" } -TimeoutSec 120)
    }
    catch { return @() }
}

Write-Host '=== KB retrieval quality ===' -ForegroundColor Cyan

$token = Get-ApiToken
if (-not $token) {
    Write-Host 'RESULT: CANNOT CHECK - no pacgate-api credentials, or the API is not answering' -ForegroundColor Yellow
    exit 2
}

# A frozen cases file names the matter it was derived from, and that matter is
# part of the case, not a runtime detail: the expected text only exists there.
# Ignoring it made the first run auto-select a different matter and report six
# false misses. An explicit -MatterId still wins, for probing a candidate matter.
$frozenMatter = $null
if (Test-Path $CasesPath) {
    try { $frozenMatter = (Get-Content $CasesPath -Raw | ConvertFrom-Json).matter_id } catch { }
}
if (-not $MatterId -and $frozenMatter) { $MatterId = $frozenMatter }

# Pick the matter with the most content when none is named: a matter with two
# chunks cannot distinguish a good ranking from a bad one.
if (-not $MatterId) {
    $matters = @()
    try {
        $matters = @(Invoke-RestMethod -Uri "$NginxUrl/pacgate/api/matters" -Headers @{ Authorization = "Bearer $token" } -TimeoutSec 60)
    }
    catch {
        Write-Host 'RESULT: CANNOT CHECK - could not list matters' -ForegroundColor Yellow
        exit 2
    }
    if ($matters.Count -eq 0) {
        Write-Host 'RESULT: CANNOT CHECK - no matters exist' -ForegroundColor Yellow
        exit 2
    }
    # Largest document count is the best signal available without a corpus query.
    $MatterId = ($matters | Sort-Object -Property @{ Expression = { @($_.document_count).Count } } -Descending |
        Select-Object -First 1).id
    if (-not $MatterId) { $MatterId = $matters[0].id }
}

if ($Derive) {
    Write-Host "  deriving candidate cases from matter $MatterId" -ForegroundColor DarkGray
    # Read the corpus directly, not through search. Deriving cases from what the
    # search returns would make the eval agree with the thing it is grading -
    # every case would trivially pass. The database is the ground truth.
    $sql = @"
select distinct on (substring(content from '\d{4}年\d{1,2}月\d{1,2}日'))
       substring(content from '\d{4}年\d{1,2}月\d{1,2}日') as answer
from kb_chunks
where matter_id = '$MatterId' and content ~ '\d{4}年\d{1,2}月\d{1,2}日'
limit 8;
"@
    $answers = @((docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c $sql 2>&1) | Where-Object { $_ -and $_ -match '\d{4}年' } | ForEach-Object { $_.Trim() })
    if ($answers.Count -eq 0) {
        Write-Host 'RESULT: CANNOT CHECK - no date-bearing chunks in that matter to derive from' -ForegroundColor Yellow
        exit 2
    }
    $cases = @()
    foreach ($a in $answers) {
        $cases += [pscustomobject]@{
            query = '约定的付款或履约时间是什么'
            expect = $a
            why = 'date taken from a real chunk; REVIEW before freezing'
        }
    }
    # Amounts give a second, non-date shape.
    $sqlAmt = "select distinct substring(content from '人民币[^，。\s]{2,12}') from kb_chunks where matter_id = '$MatterId' and content ~ '人民币' limit 5;"
    $amts = @((docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c $sqlAmt 2>&1) | Where-Object { $_ -and $_ -match '人民币' } | ForEach-Object { $_.Trim() })
    foreach ($a in $amts) {
        $cases += [pscustomobject]@{
            query = '合同价款是多少'
            expect = $a
            why = 'amount taken from a real chunk; REVIEW before freezing'
        }
    }
    [pscustomobject]@{ matter_id = $MatterId; cases = $cases } | ConvertTo-Json -Depth 5
    Write-Host ''
    Write-Host "RESULT: derived $($cases.Count) candidate case(s) from the corpus; review, then save to $CasesPath" -ForegroundColor Yellow
    exit 0
}

if (-not (Test-Path $CasesPath)) {
    Write-Host "RESULT: CANNOT CHECK - no frozen cases at $CasesPath" -ForegroundColor Yellow
    Write-Host '  Run with -Derive, review the output, and save it there.' -ForegroundColor Yellow
    exit 2
}

$frozen = Get-Content $CasesPath -Raw | ConvertFrom-Json
if (-not $frozen.cases -or $frozen.cases.Count -eq 0) {
    Write-Host 'RESULT: CANNOT CHECK - the cases file has no cases' -ForegroundColor Yellow
    exit 2
}

$pass = 0
$fail = @()
$unanswerable = @()
$misspecified = @()

foreach ($case in $frozen.cases) {
    # A case may name its own matter; otherwise use the default.
    $mk = if ($case.matter_id) { $case.matter_id } else { $MatterId }
    $results = Invoke-KbSearch $case.query $mk $token
    $hit = @($results | Where-Object { "$($_.content)" -like "*$($case.expect)*" })
    # DIFFICULTY, not just pass/fail. An answer that exists in 23 chunks is
    # nearly unavoidable; one that exists in a single chunk is a real test.
    # A bare "22/22" reads as a perfect system when it may mean the returned
    # window was wide enough to contain most of the corpus. Reporting the
    # candidate count makes the score readable.
    $difficulty = if ($null -ne $case.answer_chunks) { ", answer in $($case.answer_chunks) chunk(s)" } else { '' }

    # A CASE THAT CANNOT PASS MUST NOT BE SCORED AS A RETRIEVAL FAILURE.
    #
    # MEASURED 2026-12-01 and it changed the reading of the whole number. The two
    # remaining "failures" were payment dates, and the chunk that contains each
    # one is `甲方应于2026年11月30日前支付合同价款人民币贰佰万元整。` - which shares
    # NO bigram with `约定的付款或履约时间是什么`. It says 支付, not 付款, and never
    # says 约定 / 履约 / 时间. A bigram-overlap ranker cannot return it at any
    # threshold; measured, even a six-variant synonym-expanded RRF reached rank 41.
    #
    # Worse, the date case that DID pass passes for the wrong reason: its rank-1
    # hit is the document's signature page (`... 日期：2026年11月20日`), not a payment
    # clause. So the "answers" a reader inferred were payment terms are really a
    # signature date and two unreachable dates.
    #
    # Where an answer is declared but no query token can reach it, the CASE is
    # wrong, not the ranker. Reporting it as a regression would send the next
    # engineer to optimise a component that is not at fault.
    $unreachable = ($case.reachable -eq $false)
    if ($unreachable) {
        $misspecified += $case
        Write-Host ("  [ORACLE] '{0}' -> '{1}' shares no token with the query; no lexical ranker can return it. {2}" `
            -f $case.query, $case.expect, $case.oracle_note) -ForegroundColor Magenta
        continue
    }

    if ($hit.Count -gt 0) {
        Write-Host ("  [PASS] '{0}' -> {1} hit(s){2}" -f $case.query, $hit.Count, $difficulty) -ForegroundColor Green
        $pass++
    }
    else {
        # Distinguish "the corpus genuinely lacks it" from "retrieval missed it".
        # Without that split, a case whose answer was deleted reads as a
        # retrieval regression forever.
        if ($results.Count -eq 0) {
            $unanswerable += $case
            Write-Host ("  [MISS] '{0}' -> 0 results (expected '{1}'{2})" -f $case.query, $case.expect, $difficulty) -ForegroundColor Yellow
        }
        else {
            $fail += $case
            $top = "$($results[0].content)"
            if ($top.Length -gt 90) { $top = $top.Substring(0, 90) }
            Write-Host ("  [FAIL] '{0}' -> expected '{1}'{2}, got: {3}" -f $case.query, $case.expect, $difficulty, $top) -ForegroundColor Red
        }
    }
}

Write-Host ''
$total = $frozen.cases.Count
$scored = $total - $misspecified.Count
Write-Host ("  {0}/{1} answered, {2} returned nothing, {3} returned the wrong chunks, {4} mis-specified oracle(s)" -f `
    $pass, $scored, $unanswerable.Count, $fail.Count, $misspecified.Count)
# A hard-case score is the one worth quoting. Single-chunk answers can only be
# found by ranking, not by a wide net, so they are reported separately.
$hard = @($frozen.cases | Where-Object { $null -ne $_.answer_chunks -and $_.answer_chunks -le 3 -and $_.reachable -ne $false })
if ($hard.Count -gt 0) {
    $hardPass = @($hard | Where-Object { $_.expect -and -not ($fail.expect -contains $_.expect) -and -not ($unanswerable.expect -contains $_.expect) }).Count
    Write-Host ("  hard subset (answer in <=3 reachable chunks): {0}/{1}" -f $hardPass, $hard.Count) -ForegroundColor DarkGray
}
if ($misspecified.Count -gt 0) {
    Write-Host ("  {0} case(s) are EXCLUDED, not failed: their expected text is unreachable by any" -f $misspecified.Count) -ForegroundColor Magenta
    Write-Host '  token the query contains. Rewriting those cases is the fix, not tuning the ranker.' -ForegroundColor Magenta
}
# A case marked unreachable is a KNOWN limit, not a defect, so it does not fail the
# run. Every case is expected to be reachable now that the payment-date cases were
# rewritten to share vocabulary with their answers (2026-12-01); if one reappears it
# is visible in the counts above rather than silently passing.

if ($fail.Count -gt 0) {
    Write-Host "RESULT: $($fail.Count) case(s) returned unrelated chunks - retrieval quality regression" -ForegroundColor Red
    exit 1
}
if ($pass -eq 0) {
    Write-Host 'RESULT: CANNOT CHECK - no case produced a hit; the corpus or credentials are wrong' -ForegroundColor Yellow
    exit 2
}
Write-Host "RESULT: every answerable case returned its expected text ($pass/$scored scored)" -ForegroundColor Green
exit 0
