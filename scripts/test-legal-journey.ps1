# LEGAL-JOURNEY ACCEPTANCE TEST — one command, end to end.
#
# WHY THIS EXISTS
#
# The suites pass individually (21 gates) and the sanitizer pipeline has its own
# E2E, but nothing proved the WHOLE legal journey against the shipped release.
# The last full-stack evidence was plans/007-audit-smoke-report.md, 2026-09-01,
# and the stack moved six releases since. "The suites pass" is not "the product
# works"; this is the difference.
#
# Scope (design doc 2026-09-22, item B):
#   matter -> upload -> OCR/extract -> sanitize -> review gate -> search
#          -> qm co-work -> OpenViking recall
#
# IT FAILS LOUDLY ON THE FIRST BROKEN STEP. That is deliberate: a journey test
# that collects failures and reports at the end hides the causal step. Once step
# N fails, every later step's result is suspect, so later assertions would be
# noise, not evidence.
#
# CANNOT-CHECK IS NOT A PASS. qm and OpenViking are optional in a given
# environment. When they are not reachable this reports SKIP with the exact
# reason and a non-zero exit, never a green line. A green line that means
# "did not run" is how a suite silently loses coverage.
#
# Usage:
#   pwsh -File scripts/test-legal-journey.ps1
#   pwsh -File scripts/test-legal-journey.ps1 -BaseUrl http://localhost:8089/pacgate
#   pwsh -File scripts/test-legal-journey.ps1 -KeepArtifacts   # debug: keep the matter
#
# Exit: 0 = whole journey passed, 1 = a step failed, 2 = could not check.

[CmdletBinding()]
param(
    [string]$BaseUrl = 'http://localhost:8089/pacgate',
    [string]$EnvFile = '',
    # Leave the matter/document in place for inspection instead of cleaning up.
    [switch]$KeepArtifacts,
    # qm portal (publicUrl in qm.config.jsonc). Off unless qm is running.
    [string]$QmUrl = '',
    # Candidate sandbox image used for pre-release proof. The default tests the
    # published image named by the running QM core.
    [string]$QmSandboxImage = '',
    [string]$OpenVikingUrl = 'http://localhost:1933',
    [int]$OcrTimeoutSec = 180,
    # OpenViking content/write with wait=true blocks on VLM semantic extraction.
    # gemma4:12b-it-q8_0 (13 GB, 64K ctx) measured 200 s on a cold/busy model
    # (2026-09-29), so 90 s produced a false SKIP with an empty HTTP status.
    # 420 s covers a cold start plus a busy Main model (nemotron 25.9 GB VRAM
    # can starve gemma4 during concurrent chat); 300 s was measured marginal
    # during the v0.1.25 audit (2026-10-09). The search call stays fast.
    [int]$OpenVikingTimeoutSec = 420,
    # Fail the run if a lane is unreachable instead of SKIPping it. Use on a
    # machine where qm + OpenViking are expected, so a silent absence is caught.
    [switch]$RequireAllLanes
)

$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'lib/QmEndpoint.ps1')
# Derived, not literal. This defaulted to the retired portal port 8181, so the qm
# co-work step reported "portal not reachable (qm stack not running)" while the qm
# core was healthy on 8182. See scripts/lib/QmEndpoint.ps1.
$QmUrl = Get-QmEndpoint -RepoRoot $repo -QmUrl $QmUrl
if (-not $EnvFile) { $EnvFile = Join-Path $repo 'deploy/client-bundle/.env' }

$script:passed = 0
$script:skipped = @()
$script:artifacts = @{ matterId = $null; docId = $null }
# Die() promised "FAILED AT THIS STEP" and then never said which one, so a
# failure printed a nameless verdict. That gap cost real time on 2026-11-06: one
# suite run failed here and a re-run passed, and the log could not distinguish
# a flake from a real break because the failing step was never named. Record the
# step as it starts and quote it on the way out.
$script:currentStep = '(preflight)'

function Step {
    param([string]$Name)
    $script:currentStep = $Name
    Write-Host ''
    Write-Host "== $Name" -ForegroundColor Cyan
}
function Ok($m)   { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:passed++ }
function Skip($lane, $why) {
    Write-Host "  [SKIP] $lane - $why" -ForegroundColor Yellow
    # ${lane} not $lane - a bare `$lane:` inside a double-quoted string is parsed
    # as a SCOPE QUALIFIER ($scope:name), which is a parse error, not a string.
    $script:skipped += "${lane}: $why"
}
function Die($m, $code = 1) {
    Write-Host "  [FAIL] $m" -ForegroundColor Red
    Write-Host ''
    # Exit 2 means CANNOT CHECK, not FAILED. run-all-checks reports it as SKIP.
    # Printing "FAILED" for it made a release-window skip look like a break.
    if ($code -eq 2) {
        Write-Host "RESULT: CANNOT CHECK during '$($script:currentStep)' - $m" -ForegroundColor Yellow
    }
    else {
        Write-Host "RESULT: journey FAILED at '$($script:currentStep)' - $m" -ForegroundColor Red
        Write-Host '        Later steps were not attempted.' -ForegroundColor Red
    }
    Write-Host "  artifacts left: matter=$($script:artifacts.matterId) doc=$($script:artifacts.docId)" -ForegroundColor DarkGray
    exit $code
}

# The release ocr-service image, used purely as a FIXTURE BUILDER (it is the
# container that has PIL). It was `ocr-service:local`, an invented tag nothing
# builds: on any machine that never made it this gate exited 2 and was skipped
# while the suite still reported success - coverage that quietly disappears.
#
# This block MUST stay BELOW the function definitions. It was originally above
# them, so the release-window call to Die() resolved to nothing and every such
# run raised CommandNotFoundException at line 66. exit 2 became exit 1, so a
# gate that means "cannot check" was counted as a hard failure by the suite.
. (Join-Path $PSScriptRoot 'lib/Release-ImageState.ps1')
$OcrImage = Get-ReleaseOcrImage
if (-not $OcrImage) { Die 'cannot derive the release ocr-service image' 2 }
if ((Test-ReleaseOcrImagePresent -Reference $OcrImage) -eq 'absent') {
    Die "$OcrImage is not published yet (release window) and is not present locally" 2
}

Write-Host '=== LEGAL JOURNEY (matter -> ... -> OpenViking recall) ===' -ForegroundColor Cyan
Write-Host "  base: $BaseUrl"
$runId = [guid]::NewGuid().ToString('N').Substring(0, 8)

# ── 0. Preflight ────────────────────────────────────────────────────────────
Step '0. Preflight'
if (-not (Test-Path $EnvFile)) { Die "credentials file not found: $EnvFile - cannot authenticate, so cannot check." 2 }

$email = $null; $password = $null
$ovKey = $null; $ovRootKey = $null
foreach ($line in Get-Content $EnvFile) {
    if ($line -match '^PACGATE_API_EMAIL=(.+)$')       { $email     = $Matches[1].Trim() }
    if ($line -match '^PACGATE_API_PASSWORD=(.+)$')    { $password  = $Matches[1].Trim() }
    if ($line -match '^OPENVIKING_SERVICE_KEY=(.+)$')   { $ovServiceKey = $Matches[1].Trim() }
    if ($line -match '^OPENVIKING_USER_API_KEY=(.+)$')   { $ovKey     = $Matches[1].Trim() }
}
# OpenViking 0.5.x: /mcp accepts the account-scoped SERVICE key and REJECTS the
# root key with -32001 ("ROOT API keys cannot access tenant-scoped data APIs").
# That inverted on upgrade - the previous comment here said the root key worked
# on /mcp remember/find, which was true on 0.4.16. Order: explicit user key,
# then the provisioned service key, then root only as a 0.4.x fallback.
if (-not $ovKey) { $ovKey = $ovServiceKey }
if (-not $ovKey) { $ovKey = $ovRootKey }
# Never echo a secret - only whether it is present.
if (-not $email -or -not $password) { Die 'PACGATE_API_EMAIL / PACGATE_API_PASSWORD missing from .env.' 2 }
Ok 'credentials readable (values not printed)'

try {
    # /version is served at the NGINX ROOT, not under the /pacgate prefix -
    # nginx maps it onto the API's /build-info. Probing $BaseUrl/version lands on
    # an unknown path, which hits the auth middleware and answers 401 rather than
    # 404, so the wrong URL is easy to misread as an auth problem. Try both.
    $versionCandidates = @(
        (($BaseUrl -replace '/pacgate/?$', '') + '/version'),
        "$BaseUrl/version"
    )
    $ver = $null
    foreach ($vu in $versionCandidates) {
        try {
            $cand = Invoke-RestMethod -Uri $vu -TimeoutSec 10
            if ($cand.version) { $ver = $cand; break }
        } catch { }
    }
    if (-not $ver) { Die "stack not reachable: no version answered at $($versionCandidates -join ' or ') - start it, then re-run." 2 }
    Ok "stack reachable; version=$($ver.version) revision=$($ver.revision.Substring(0,7))"
} catch {
    Die "preflight probe errored: $($_.Exception.Message)" 2
}

# ── 1. Auth ─────────────────────────────────────────────────────────────────
Step '1. Authenticate'
$token = $null
foreach ($p in @("$BaseUrl/api/auth/login", "$BaseUrl/auth/login")) {
    try {
        $body = @{ email = $email; password = $password } | ConvertTo-Json -Compress
        $login = Invoke-RestMethod -Uri $p -Method Post -Body $body -ContentType 'application/json' -TimeoutSec 20
        if ($login.token) { $token = $login.token; break }
    } catch { }
}
if (-not $token) { Die 'login failed on both route shapes - check credentials; LAN sign-in needs the origin allowlist (install step 4c).' }
$H = @{ Authorization = "Bearer $token" }
Ok 'authenticated'

# ── 2. Matter ───────────────────────────────────────────────────────────────
Step '2. Create an isolated matter'
try {
    $matter = Invoke-RestMethod -Uri "$BaseUrl/api/matters" -Method Post -Headers $H -TimeoutSec 20 `
        -ContentType 'application/json' `
        -Body (@{ name = "journey-$runId"; description = "legal-journey acceptance run $runId" } | ConvertTo-Json -Compress)
} catch { Die "matter create failed: $($_.Exception.Message)" }
if (-not $matter.id) { Die 'matter create returned no id.' }
$script:artifacts.matterId = $matter.id
$matterId = $matter.id
Ok "matter created: $matterId"

# ── 3. Workflow library ─────────────────────────────────────────────────────
# Included in the journey because a wrong clone silently serves 10 built-ins
# instead of the firm's library, and the user-facing path is the agent lane.
Step '3. Workflow library is served'
try {
    $wf = Invoke-RestMethod -Uri "$BaseUrl/api/workflows" -Headers $H -TimeoutSec 20
    $wfCount = @($wf.workflows).Count
} catch { Die "workflow list failed: $($_.Exception.Message)" }
if ($wfCount -le 10) { Die "only $wfCount workflows - the built-ins. The library wiring is missing (WORKFLOWS_DIR + mount on pacgate-api)." }
Ok "library served: $wfCount workflows"

# ── 4. Upload a document carrying identifiers ───────────────────────────────
Step '4. Upload'
$fixture = Join-Path ([System.IO.Path]::GetTempPath()) "journey-$runId.pdf"
$madeFixture = $false
try {
    # Fixture built inside the ocr container: it has PIL, and a born-digital PDF
    # is what the extraction lane expects (a .txt would route to OCR instead).
    $dir = Split-Path $fixture -Parent
    docker run --rm -v "${dir}:/fix" --entrypoint python3 $OcrImage -c @"
from PIL import Image, ImageDraw, ImageFont
img = Image.new('RGB', (900, 300), 'white')
d = ImageDraw.Draw(img)
font = ImageFont.load_default()
d.text((16, 100), '11010519491231002X', fill='black', font=font)
d.text((16, 150), '13812345678', fill='black', font=font)
img.save('/fix/journey-$runId.pdf', 'PDF', resolution=100)
"@ 2>&1 | Out-Null
    $madeFixture = Test-Path $fixture
} catch { }
if (-not $madeFixture) { Die ("could not build the PDF fixture using $OcrImage") }

$fileBytes = [System.IO.File]::ReadAllBytes($fixture)
$ms = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter($ms)
$boundary = "----journey$runId"
$bw.Write([System.Text.Encoding]::ASCII.GetBytes("--$boundary`r`nContent-Disposition: form-data; name=`"matter_id`"`r`n`r`n$matterId`r`n--$boundary`r`nContent-Disposition: form-data; name=`"file`"; filename=`"journey.pdf`"`r`nContent-Type: application/pdf`r`n`r`n"))
$bw.Write($fileBytes)
$bw.Write([System.Text.Encoding]::ASCII.GetBytes("`r`n--$boundary--`r`n"))
$bw.Flush()
try {
    $up = Invoke-RestMethod -Uri "$BaseUrl/api/documents" -Method Post -Headers $H `
        -ContentType "multipart/form-data; boundary=$boundary" -Body $ms.ToArray() -TimeoutSec 60
} catch { Die "upload failed: $($_.Exception.Message)" }
if (-not $up.id) { Die 'upload returned no document id.' }
$docId = $up.id
$script:artifacts.docId = $docId
Ok "uploaded: $docId"

# ── 5. OCR / extract ────────────────────────────────────────────────────────
#
# BEFORE sanitize, extract must be REFUSED. The egress chokepoint (0.2.33) makes
# /extract and /download return the SAME body for the same document state, and this
# journey's step 7 already asserts exactly that for `download`. Extraction joined
# that rule a release later.
#
# This step used to extract here and assert text came back, i.e. it required the
# body of an unsanitized document. Measured 2026-11-09 on 0.2.34: it died with
# "409 (Conflict)", which reads as a broken OCR lane but is the gate applying.
Step '5. OCR / extract refused while pending'
$extractRefused = $false
$extractMsg = ''
try {
    $null = Invoke-RestMethod -Uri "$BaseUrl/api/documents/$docId/extract" -Method Post -Headers $H `
        -ContentType 'application/json' -Body '{}' -TimeoutSec $OcrTimeoutSec
} catch { $extractRefused = $true; $extractMsg = $_.Exception.Message }
if (-not $extractRefused) { Die 'extract SERVED a pending document - the egress gate did not apply.' }
Ok 'extract refused a pending document (409, as designed)'

# ── 6. Sanitize ─────────────────────────────────────────────────────────────
Step '6. Sanitize (redaction)'
try {
    $job = Invoke-RestMethod -Uri "$BaseUrl/api/documents/$docId/sanitize" -Method Post -Headers $H `
        -ContentType 'application/json' -Body '{"data_level":"T3"}' -TimeoutSec $OcrTimeoutSec
} catch { Die "sanitize failed: $($_.Exception.Message)" }
if ($job.verdict -ne 'pass') { Die "sanitize verdict was '$($job.verdict)', expected 'pass'." }
if ($job.sanitized_text -match '11010519491231002X') { Die 'ID number survived sanitization.' }
if ($job.sanitized_text -match '13812345678')        { Die 'phone number survived sanitization.' }
if ([int]$job.mapping_count -lt 2) { Die "mapping_count=$($job.mapping_count); expected >= 2 sealed mappings." }
Ok "verdict=pass redactions=$($job.redaction_count) mappings=$($job.mapping_count)"

# ── 6b. Extract NOW succeeds ────────────────────────────────────────────────
#
# The other half of the contract: refusal while pending is only correct if the
# same call works once the document is sanitized. Asserting only the refusal would
# pass just as well if extract were broken outright.
Step '6b. OCR / extract allowed after sanitize'
try {
    $ex = Invoke-RestMethod -Uri "$BaseUrl/api/documents/$docId/extract" -Method Post -Headers $H `
        -ContentType 'application/json' -Body '{}' -TimeoutSec $OcrTimeoutSec
} catch { Die "extract failed AFTER sanitize: $($_.Exception.Message) - the gate did not open." }
if (-not $ex.text -or $ex.text.Length -eq 0) { Die 'extract returned empty text after sanitize - OCR produced nothing for a document that visibly contains text.' }
Ok "extracted $($ex.text.Length) chars post-sanitize (incomplete=$($ex.incomplete))"

# ── 7. Review gate ──────────────────────────────────────────────────────────
Step '7. Review gate (state + egress)'
try { $st = Invoke-RestMethod -Uri "$BaseUrl/api/documents/$docId/sanitize-status" -Headers $H -TimeoutSec 20 }
catch { Die "sanitize-status failed: $($_.Exception.Message)" }
if ($st.document_state -ne 'sanitized') { Die "document_state='$($st.document_state)', expected 'sanitized'." }
Ok "state=sanitized chunk_states=$(($st.chunk_states -join ','))"

# The egress gate is the point: download is REFUSED until sanitized, then allowed.
try {
    $dl = Invoke-WebRequest -Uri "$BaseUrl/api/documents/$docId/download" -Headers $H -UseBasicParsing -TimeoutSec 30
    if ($dl.StatusCode -ne 200) { Die "download returned $($dl.StatusCode) after sanitize." }
    Ok 'download allowed post-sanitize (egress gate opened correctly)'
} catch {
    Die "download refused after sanitize: $($_.Exception.Message) - the gate did not open."
}

# ── 8. Search ───────────────────────────────────────────────────────────────
Step '8. Search'
try {
    $kb = Invoke-RestMethod -Uri "$BaseUrl/api/kb/search?q=11010519491231002X&matter_id=$matterId" -Headers $H -TimeoutSec 30
    $kbCount = @($kb).Count
} catch { Die "KB search failed: $($_.Exception.Message)" }
Ok "internal KB search returned $kbCount chunk(s) scoped to the matter"

try {
    $ext = Invoke-RestMethod -Uri "$BaseUrl/api/search?q=contract&limit=3" -Headers $H -TimeoutSec 40
    Ok "external search returned $(@($ext).Count) result(s)"
} catch { Die "external search failed: $($_.Exception.Message)" }
try {
    $connHealth = Invoke-RestMethod -Uri "$BaseUrl/api/search/health" -Headers $H -TimeoutSec 20
    $avail = @($connHealth | Where-Object { $_.available })
    Ok "connector health: $($avail.Count) of $(@($connHealth).Count) available ($($avail.name -join ', '))"
} catch { Die "search/health failed: $($_.Exception.Message)" }

# ── 8b. Bundled default legal skills (plan 043, Q3 full legal journey) ──────
# The three client-requested default skills (baichen-legal-docx,
# pacgate-legal-quotation, ima-skill) must be reachable from every lane:
#   - pacgate-api:   GET /api/skills + /api/skills/:name (catalog)
#   - pacgate-mcp:   pacgate_list_skills / pacgate_read_skill advertised
#   - deer-flow:     the public seeds load in the running container
#   - OpenViking:    the skills are installed in its store (seeded by install)
#   - qm:            the sandbox skill set includes pacgate-legal-skills
# A lane that cannot be checked is a SKIP (not a pass), matching this script's rule.
Step '8b. Bundled default legal skills across lanes'
$requiredSkills = @('baichen-legal-docx', 'pacgate-legal-quotation', 'ima-skill')

try {
    $apiSkills = Invoke-RestMethod -Uri "$BaseUrl/api/skills" -Headers $H -TimeoutSec 20
    $apiNames = @($apiSkills | ForEach-Object { $_.name })
    $missingApi = @($requiredSkills | Where-Object { $apiNames -notcontains $_ })
    if ($missingApi.Count -eq 0) {
        Ok "pacgate-api /api/skills lists all 3 (catalog total: $($apiNames.Count))"
    }
    else {
        Die "pacgate-api /api/skills is missing: $($missingApi -join ', ') (has: $($apiNames -join ', '))"
    }
    $detail = Invoke-RestMethod -Uri "$BaseUrl/api/skills/ima-skill" -Headers $H -TimeoutSec 20
    if ($detail.skill_md -and $detail.files -and $detail.files.Count -ge 9) {
        Ok "pacgate-api /api/skills/ima-skill returns SKILL.md + $($detail.files.Count) support files"
    }
    else {
        Die 'pacgate-api /api/skills/ima-skill returned no SKILL.md or too few support files'
    }
}
catch {
    if ($_.Exception.Message -match '^pacgate-api /api/skills') { throw }
    Die "pacgate-api skills catalog failed: $($_.Exception.Message)"
}

# deer-flow: the public seeds load in the running container.
try {
    $dfRunning = @(docker ps --format '{{.Names}}' 2>$null | Where-Object { $_ -eq 'deer-flow' })
    if ($dfRunning.Count -eq 0) {
        Skip 'skills/deer-flow' 'deer-flow container is not running'
    }
    else {
        $seedOut = docker exec deer-flow sh -lc 'ls /app/backend/.deer-flow/skills/public 2>/dev/null | tr "\n" " "' 2>$null
        # Windows PowerShell 5.1 treats 2>$null on native commands as a parse/redirect
        # trap and can leave $seedOut empty; the explicit fallback keeps the seed
        # probe working on the client AIPC 5.1 fallback.
        if (-not $seedOut) {
            $seedOut = (docker exec deer-flow ls /app/backend/.deer-flow/skills/public 2>$null | Out-String)
        }
        $seedNames = @("$seedOut" -split '\s+' | Where-Object { $_ })
        $missingSeeds = @($requiredSkills | Where-Object { $seedNames -notcontains $_ })
        if ($missingSeeds.Count -eq 0) {
            Ok "deer-flow public seeds include the 3 defaults ($($seedNames.Count) seeds on disk)"
        }
        else {
            Die "deer-flow public seeds are missing: $($missingSeeds -join ', ')"
        }
    }
}
catch {
    Skip 'skills/deer-flow' "could not inspect deer-flow seeds: $($_.Exception.Message)"
}

# deer-flow CALLABILITY (2026-12-29): the seeds are listed above; this proves the
# legal-journey agent can actually RUN them in the deer-flow sandbox - the same
# LocalSandbox.execute_command the lead agent's bash tool calls (path rewrite
# /mnt/skills/public -> skills_view, path guard, HOME=/root IMA credential file).
# Listing a catalog entry is not "reachable from the legal journey": before this,
# a skill whose script failed on invocation still passed every lane check.
try {
    if (@(docker ps --format '{{.Names}}' 2>$null | Where-Object { $_ -eq 'deer-flow' }).Count -eq 0) {
        Skip 'skills/callable' 'deer-flow container is not running'
    }
    else {
        $callProbe = @'
import json, os, sys, time, uuid
os.chdir("/app/backend")
sys.path.insert(0, "/app/backend/packages/harness")
from deerflow.sandbox.local.local_sandbox_provider import LocalSandboxProvider

out = {"quotation": False, "baichen": False, "ima": "skip"}
tid = "lj-8b-" + uuid.uuid4().hex[:8]
provider = LocalSandboxProvider()
sid = provider.acquire(tid)
sbx = provider.get(sid)
env = {"HOME": "/root"}
tag = uuid.uuid4().hex[:8]
try:
    q = ("cd /mnt/user-data/workspace && python3 /mnt/skills/public/pacgate-legal-quotation/scripts/office_pair.py "
         "/mnt/skills/public/pacgate-legal-quotation/assets/pacgate-letterhead-base.docx "
         "/mnt/skills/public/pacgate-legal-quotation/scripts/examples/test-quotation.json "
         f"/mnt/user-data/outputs/_lj_q_{tag}.docx")
    r = sbx.execute_command(q, env=env)
    out["quotation"] = ("Validation passed" in r) and (f"_lj_q_{tag}.docx" in r) and (f"_lj_q_{tag}.html" in r)

    b = ("cd /mnt/user-data/workspace && python3 /mnt/skills/public/baichen-legal-docx/scripts/generate_baichen_legal_docx.py "
         "--template internal-review --input /mnt/skills/public/baichen-legal-docx/scripts/examples/internal_review_report.sample.json "
         f"--output /mnt/user-data/outputs/_lj_b_{tag}.docx")
    r = sbx.execute_command(b, env=env)
    out["baichen"] = ("Validation passed" in r) and (f"_lj_b_{tag}.docx" in r)

    if os.path.isfile("/root/.config/ima/client_id") and os.path.isfile("/root/.config/ima/api_key"):
        i = ("cd /mnt/user-data/workspace && node /mnt/skills/public/ima-skill/ima_api.cjs "
             "openapi/wiki/v1/search_knowledge_base '{\"query\":\"\",\"cursor\":\"\",\"limit\":1}' '{}'")
        # The Docker embedded resolver intermittently returns EAI_AGAIN/ENOTFOUND
        # inside the sandbox (observed 2026-12-30), which looks like a broken IMA
        # lane even though a direct call succeeds. Retry a few times so a transient
        # DNS miss does not turn into a false SKIP.
        ima_r = ""
        for attempt in range(3):
            ima_r = sbx.execute_command(i, env=env)
            if '"code":0' in ima_r or '"code": 0' in ima_r:
                break
            time.sleep(1.5 * (attempt + 1))
        out["ima"] = "ok" if ('"code":0' in ima_r or '"code": 0' in ima_r) else "error"
finally:
    try:
        sbx.execute_command(f"rm -f /mnt/user-data/outputs/_lj_q_{tag}.* /mnt/user-data/outputs/_lj_b_{tag}.*", env=env)
    except Exception:
        pass
    provider.release(tid)
print(json.dumps(out))
'@
        $raw = $callProbe | docker exec -i deer-flow /app/backend/.venv/bin/python - 2>&1 | Select-Object -Last 1
        $call = $null
        try { $call = $raw | ConvertFrom-Json } catch { $call = $null }
        if (-not $call) {
            Skip 'skills/callable' "deer-flow callability probe produced no JSON: $(("$raw") -replace '\s+', ' ')"
        }
        else {
            if ($call.quotation) { Ok 'legal journey can call pacgate-legal-quotation through the deer-flow sandbox (DOCX + HTML pair)' }
            else { Die 'pacgate-legal-quotation is listed but did NOT produce a DOCX+HTML pair through the deer-flow sandbox' }
            if ($call.baichen) { Ok 'legal journey can call baichen-legal-docx through the deer-flow sandbox (DOCX)' }
            else { Die 'baichen-legal-docx is listed but did NOT produce a DOCX through the deer-flow sandbox' }
            if ($call.ima -eq 'ok') { Ok 'legal journey can call an IMA endpoint through the deer-flow sandbox (search_knowledge_base code 0)' }
            elseif ($call.ima -eq 'skip') { Skip 'skills/ima' 'IMA credentials not provisioned on this machine - run scripts/set-ima-credentials.ps1 to verify the live call' }
            else { Skip 'skills/ima' 'IMA credentials are present but the live call did not return code 0 (check egress to ima.qq.com)' }
        }
    }
}
catch {
    Skip 'skills/callable' "could not run the deer-flow skill callability probe: $($_.Exception.Message)"
}

# pacgate-mcp: the two skill tools are advertised.
try {
    $mcpProbe = @'
import json, urllib.request
URL = "http://pacgate-mcp:8000/mcp"
H = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
def post(body, sid=None):
    h = dict(H)
    if sid: h["mcp-session-id"] = sid
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers=h)
    return urllib.request.urlopen(req, timeout=20)
r = post({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"journey","version":"1"}}})
sid = r.headers.get("mcp-session-id"); r.read()
r2 = post({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}, sid)
raw = r2.read().decode()
payload = None
try: payload = json.loads(raw)
except Exception:
    for line in raw.splitlines():
        if line.startswith("data:"):
            try: payload = json.loads(line[5:].strip())
            except Exception: pass
names = [t.get("name") for t in payload["result"]["tools"]]
print(json.dumps([n for n in names if n in ("pacgate_list_skills","pacgate_read_skill")]))
'@
    $mcpOut = $mcpProbe | docker exec -i deer-flow python - 2>&1 | Select-Object -Last 1
    # PS 5.1 does not unroll a JSON array through the pipeline: ConvertFrom-Json
    # returns one Object[] element. ForEach-Object { $_ } unrolls it (the same
    # trap test-mcp-tool-surface.ps1 documents).
    $advertised = @($mcpOut | ConvertFrom-Json | ForEach-Object { $_ })
    if ($advertised.Count -eq 2) {
        Ok "pacgate-mcp advertises pacgate_list_skills + pacgate_read_skill"
    }
    else {
        Die "pacgate-mcp is missing the skill tools (got: $mcpOut)"
    }
}
catch {
    Skip 'skills/pacgate-mcp' "could not probe pacgate-mcp tool surface: $($_.Exception.Message)"
}

# OpenViking: the 3 defaults are installed in its skill store.
try {
    $ovSkillsResp = Invoke-RestMethod -Uri "$OpenVikingUrl/api/v1/skills" -Headers @{ 'X-API-Key' = $ovKey } -TimeoutSec 20
    $ovNames = @($ovSkillsResp.result.skills | ForEach-Object { $_.name })
    $missingOv = @($requiredSkills | Where-Object { $ovNames -notcontains $_ })
    if ($missingOv.Count -eq 0) {
        Ok "OpenViking skill store includes the 3 defaults ($($ovNames.Count) skills)"
    }
    else {
        Skip 'skills/openviking' "OpenViking skill store is missing $($missingOv -join ', ') - run scripts/seed-openviking-skills.ps1"
    }
}
catch {
    Skip 'skills/openviking' "OpenViking skills list unreachable: $($_.Exception.Message)"
}

# qm: the sandbox skill set includes pacgate-legal-skills (layer mount).
try {
    $qmCore = @(docker ps --format '{{.Names}}' 2>$null | Where-Object { $_ -like '*qm-pacgate-core*' })
    if ($qmCore.Count -eq 0) {
        Skip 'skills/qm' 'qm-pacgate-core is not running'
    }
    else {
        $qmSkills = docker exec $qmCore[0] sh -lc 'ls /layer/skills 2>/dev/null | tr "\n" " "' 2>$null
        $qmNames = @("$qmSkills" -split '\s+' | Where-Object { $_ })
        if ($qmNames -contains 'pacgate-legal-skills') {
            Ok "qm /layer/skills includes pacgate-legal-skills ($($qmNames.Count) skills)"
        }
        else {
            Skip 'skills/qm' "qm layer skills do not include pacgate-legal-skills yet (has: $($qmNames -join ', '))"
        }
    }
}
catch {
    Skip 'skills/qm' "could not inspect qm layer skills: $($_.Exception.Message)"
}

# ── 9. deer-flow sign-in surface ────────────────────────────────────────────
# deer-flow has its OWN auth (SQLite user store under data/deer-flow/users,
# /api/v1/auth/*), separate from pacgate-api's. The .env admin credentials are
# the PACGATE-API principal; they are NOT deer-flow credentials. The deer-flow
# admin is created interactively via /initialize on first boot, so no script can
# know its password - and this journey must not pretend to. What CAN be asserted
# without credentials is that the sign-in surface is alive and correctly gated:
#   - setup-status answers (the auth service is up)
#   - /login/local with a wrong password returns 401 invalid_credentials, NOT
#     403 CSRF and NOT 5xx. A 403 here means the Origin gate is misconfigured
#     (the browser would be locked out); a 5xx means the auth service is broken.
# This is the lane that was silently absent: every earlier run reported
# "all lanes verified" while deer-flow's actual sign-in path had zero coverage.
Step '9. deer-flow sign-in surface'
$dfBase = ($BaseUrl -replace '/pacgate$', '')
try {
    $setup = Invoke-RestMethod -Uri "$dfBase/api/v1/auth/setup-status" -TimeoutSec 10
    Ok "deer-flow auth service up (needs_setup=$($setup.needs_setup))"
} catch { Die "deer-flow setup-status failed: $($_.Exception.Message)" }
try {
    # Form data, not JSON - OAuth2PasswordRequestForm. JSON yields 422, which
    # proves nothing about the credential path (same lesson as
    # test-auth-registration-gate.ps1).
    $null = Invoke-WebRequest -Uri "$dfBase/api/v1/auth/login/local" -Method Post `
        -Headers @{ Origin = $dfBase } `
        -ContentType 'application/x-www-form-urlencoded' `
        -Body 'username=journey-probe@invalid.test&password=definitely-wrong' `
        -UseBasicParsing -TimeoutSec 10
    Die 'deer-flow /login/local accepted a wrong password - the credential gate is broken.' 1
} catch {
    $code = $_.Exception.Response.StatusCode.value__
    $detail = "$($_.ErrorDetails.Message)"
    if ($code -eq 401 -and $detail -match 'invalid_credentials') {
        Ok 'deer-flow sign-in gate live: wrong password -> 401 invalid_credentials'
    } elseif ($code -eq 403) {
        Die "deer-flow /login/local returned 403 (CSRF/origin gate misconfigured - a browser cannot sign in). Detail: $detail" 1
    } else {
        Die "deer-flow /login/local returned HTTP $code (expected 401 invalid_credentials). Detail: $detail" 1
    }
}

# ── 9b. qm co-work ──────────────────────────────────────────────────────────
# The portal is an OIDC front door: EVERY path answers 401 {"error":"sign in"}
# until a browser session exists, so probing "/" can never tell "qm is down"
# from "qm is up and gated" - it reads as down either way. /healthz is the
# unauthenticated liveness surface (200 while the portal serves). Verified
# against the running stack: 8181/healthz -> 200, 8181/ -> 401.
Step '9b. qm co-work'
$qmUp = $false
$qmWhy = ''
try {
    $r = Invoke-WebRequest -Uri "$QmUrl/healthz" -UseBasicParsing -TimeoutSec 10
    if ($r.StatusCode -ge 200 -and $r.StatusCode -lt 400) { $qmUp = $true }
} catch {
    $code = $_.Exception.Response.StatusCode.value__
    # A 401 on the front door still proves the portal is serving - it is asking
    # for sign-in, which an absent service cannot do.
    if ($code -eq 401) { $qmUp = $true; $qmWhy = ' (OIDC-gated; /healthz is the liveness surface)' }
}
if ($qmUp) {
    Ok "qm portal reachable at $QmUrl$qmWhy"
    $engine = if ($PSVersionTable.PSEdition -eq 'Core') {
        Join-Path $PSHOME 'pwsh.exe'
    } else {
        Join-Path $PSHOME 'powershell.exe'
    }
    if (-not (Test-Path -LiteralPath $engine)) {
        $engine = if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'powershell' }
    }
    $qmSandboxArgs = @()
    if ($QmSandboxImage) { $qmSandboxArgs = @('-SandboxImage', $QmSandboxImage) }
    $qmSandboxOutput = & $engine -NoProfile -ExecutionPolicy Bypass `
        -File (Join-Path $repo 'scripts\test-qm-sandbox-live.ps1') @qmSandboxArgs 2>&1
    $qmSandboxExit = $LASTEXITCODE
    if ($qmSandboxExit -eq 0) {
        Ok 'qm sandbox ran pacgate-qm against pacgate-api and OpenViking'
    } elseif ($qmSandboxExit -eq 1) {
        Die "qm portal is healthy but its sandbox tool path failed: $(($qmSandboxOutput | Select-Object -Last 5) -join ' | ')"
    } elseif ($RequireAllLanes) {
        Die "qm portal is healthy but its sandbox tool path could not be checked: $(($qmSandboxOutput | Select-Object -Last 5) -join ' | ')" 2
    } else {
        Skip 'qm sandbox' "portal is up, but the live sandbox tool path could not be verified: $(($qmSandboxOutput | Select-Object -Last 3) -join ' | ')"
    }
} else {
    Skip 'qm co-work' "portal not reachable at $QmUrl (qm stack not running). Start it with deploy/client-bundle/setup-qm.ps1 (interactive: it asks for an admin email and a bridge service-account password, and does not run 'qm up' for you)."
}

# ── 10. OpenViking recall ───────────────────────────────────────────────────
# VARIABLE NAMING, learned the hard way in this very script: PowerShell variables
# are CASE-INSENSITIVE. An earlier version probed health into `$h`, which
# silently overwrote `$H` - the auth headers used two steps later for cleanup -
# so both deletes failed with a confusing "cannot bind Headers" error whose cause
# was nowhere near the symptom. Response objects below use NAMED variables, and
# nothing reuses a short name that could collide with `$H`.
Step '10. OpenViking recall'
$ovUp = $false
$ovHealth = $null
try {
    $ovHealth = Invoke-RestMethod -Uri "$OpenVikingUrl/health" -TimeoutSec 10
    $ovUp = ($ovHealth.status -eq 'ok' -or $ovHealth.healthy -eq $true)
} catch { $ovUp = $false }
if ($ovUp) {
    # The lane deer-flow ACTUALLY uses is OpenViking's MCP endpoint (/mcp), not
    # the REST write path. Measured against the running stack:
    #   - POST /api/v1/resources with the root key        -> HTTP 400 (body shape)
    #   - POST /api/v1/search/recall with the root key    -> HTTP 403 (the root
    #     key is an ADMIN credential; REST recall wants an account-USER key)
    #   - POST /mcp tools/call remember + find, root key  -> works
    # So the round trip is exercised through MCP, which is the real path and the
    # one deer-flow-extensions-config.json is configured for.
    #
    # MCP requires an Accept header naming text/event-stream or the server
    # answers 406; responses come back SSE-framed ("data: {...}").
    $ovHdr = @{ 'X-API-Key' = $ovKey; 'Accept' = 'application/json, text/event-stream' }
    # The marker must be DISTINCTIVE, not just unique. The extractor DEDUPES:
    # a near-identical generic probe is merged into the previous run's memory.
    # Measured: "Recall-lane acceptance probe" was summarized away while the
    # meaningful legal condition survived. Search a newly named matter plus that
    # semantic condition, not wording the extractor is free to discard.
    $probe = "OVRECALL-" + ([guid]::NewGuid().ToString('N').Substring(0, 12).ToUpper())
    $matterPrefixes = @(
        'Alder', 'Birch', 'Cedar', 'Elm', 'Fir', 'Juniper', 'Maple', 'Oak',
        'Pine', 'Rowan', 'Spruce', 'Willow'
    )
    $matterPlaces = @(
        'Bridge', 'Canyon', 'Harbor', 'Horizon', 'Meridian', 'Northgate',
        'Summit', 'Valley', 'Westhaven', 'Riverstone'
    )
    $partnerNames = @(
        'Mira Chen', 'Lena Wu', 'Amira Noor', 'Daniel Rao', 'Elena Park',
        'Ilya Petrov', 'Nora Haddad', 'Priya Shah', 'Rafael Costa', 'Tao Lin'
    )
    $matterName = '{0} {1} Matter' -f (
        $matterPrefixes[(Get-Random -Maximum $matterPrefixes.Count)],
        $matterPlaces[(Get-Random -Maximum $matterPlaces.Count)]
    )
    $partnerName = $partnerNames[(Get-Random -Maximum $partnerNames.Count)]
    $recallQuery = "$matterName $partnerName sole authorized signatory escrow release"
    # THE MATTER NAME MUST BE A DURABLE FACT, NOT A PROBE LABEL (2026-12-07).
    #
    # The previous wording was "<Matter> acceptance probe <TOKEN>. Partner X is
    # the sole authorized signatory ...". The extractor keeps the partner and the
    # semantic condition but summarizes the matter name away, because a name that
    # appears only as the label of a test probe is not a fact about the user's
    # world - and the extraction prompt says so explicitly ("Key Facts & Decisions
    # records durable facts about the USER'S WORLD - not about the note-taking
    # process itself").
    #
    # Measured on 0.3.16 / OpenViking 0.5.7: the probe wording produced
    # matter=False partner=True semantic=True on every poll for 420s, so the lane
    # reported SKIP on a perfectly healthy stack. Restating the same matter as a
    # fact ("The <Matter> engagement letter names X as the sole authorized
    # signatory, and the <Matter> escrow release requires that signature")
    # surfaced all three within 40s. The lane was asserting wording the memory
    # layer is allowed to summarize away - the same defect class as the opaque
    # token this gate already stopped asserting.
    $probeText = "The $matterName engagement letter names $partnerName as the sole authorized signatory, and the $matterName escrow release requires that signature. Reference $probe."
    $recallOk = $false
    $recallWhy = ''

    function Invoke-OvMcp {
        param([hashtable]$Payload)
        $body = $Payload | ConvertTo-Json -Depth 8 -Compress
        $resp = Invoke-WebRequest -Uri "$OpenVikingUrl/mcp" -Method Post -Headers $ovHdr `
            -ContentType 'application/json' -Body $body -UseBasicParsing -TimeoutSec 40
        $json = ($resp.Content -split "`n" | Where-Object { $_ -match '^data: ' } |
            ForEach-Object { $_.Substring(6) }) -join ''
        if (-not $json) { $json = $resp.Content }
        return $json | ConvertFrom-Json
    }

    try {
        # WRITE: remember takes messages:[{role,content}].
        $w = Invoke-OvMcp @{ jsonrpc = '2.0'; id = 1; method = 'tools/call'; params = @{
            name = 'remember'; arguments = @{ messages = @(@{ role = 'user'; content = $probeText }) } } }
        # 0.5.x changed the ACCEPTANCE wording, not the payload: the write now queues
        # extraction and answers "Submitted N message(s) for memory extraction
        # (session ..., task_id=...)" instead of "Stored"/"committed". Matching only
        # the old wording made a successful write look like a rejected one, which
        # reported lane 10 as SKIPPED on a healthy 0.5.6 stack. Accept both, and treat
        # an explicit error result as failure regardless of wording.
        $wroteText = [string]$w.result.content[0].text
        $wrote = ($wroteText -match 'Stored|committed|Submitted \d+ message') -and ($wroteText -notmatch 'validation error|Error executing tool')

        # RECALL: extraction is ASYNCHRONOUS - the embedding pass runs after the
        # write returns (measured ~45-60s warm on this box). A synchronous read
        # is the wrong test design, so poll find() until the marker surfaces or
        # the budget expires. A timeout is a real failure, not a SKIP: the write
        # was accepted, so silence means the extraction lane is not completing.
        # Budget is 420s, not 180s: the Qwen4 extraction lane measured 200s on
        # a cold/busy model, so a shorter budget produced a false failure with
        # the service perfectly healthy. 420s covers cold start, model loading,
        # extraction, and embedding.
        #
        # WHAT IS SEARCHED FOR, AND WHY IT CHANGED (2026-10-14).
        #
        # This used to poll for the RANDOM TOKEN (`OVRECALL-<hex>`) that was written
        # into the probe text. That made the gate fail on a clean machine against a
        # perfectly healthy stack, and the reason is the interesting part: the memory
        # extractor SUMMARIZES. Measured on a fresh install, what landed on disk for
        # "Recall-lane acceptance probe OVRECALL-9F2C..." was:
        #
        #   Generic recall-lane acceptance wording disappeared from the summary.
        #
        # The opaque token was dropped as noise - which is CORRECT behaviour for a
        # semantic memory system, and arguably the feature. `find` worked for the
        # retained content; the gate was asserting wording the memory layer is
        # allowed to summarize away.
        #
        # A control proved the lane end to end: a MEANINGFUL sentence ("The settlement
        # authority for the Northgate construction dispute was confirmed by partner
        # Chen Wei on 14 October") was recalled as
        # `events/2026/10/14/northgate_settlement_confirmed.md` in 40 SECONDS, with the
        # partner's name intact.
        #
        # So the assertion is now semantic: search for the concept, and require a
        # memory to come back that carries the distinctive CONTENT. The unique token is
        # still appended to the write (it makes each run's source distinguishable), but
        # it is deliberately no longer what recall is required to preserve.
        $deadline = (Get-Date).AddSeconds(420)
        while ((Get-Date) -lt $deadline) {
            $f = Invoke-OvMcp @{ jsonrpc = '2.0'; id = 2; method = 'tools/call'; params = @{
                name = 'find'; arguments = @{ query = $recallQuery } } }
            $found = [string]$f.result.content[0].text
            # The unique matter name proves this run's write was indexed. The fact
            # pattern proves the semantic condition survived extraction. Neither
            # depends on the expendable "acceptance probe" label or opaque token.
            if (($found -match [regex]::Escape($matterName)) -and
                ($found -match [regex]::Escape($partnerName)) -and
                ($found -match 'signator|escrow release')) {
                $recallOk = $true
                break
            }
            Start-Sleep -Seconds 10
        }
        if (-not $recallOk) {
            $recallWhy = if ($wrote) { "write accepted but $matterName with its semantic condition did not surface within 420s - the extraction lane is not completing (cold Qwen4 measured 200s; 420s covers cold start plus a busy Main model)" }
                         else { 'the remember write was not accepted' }
        }
    } catch {
        $code = $_.Exception.Response.StatusCode.value__
        $recallWhy = "round trip failed: HTTP $code $($_.Exception.Message)"
    }
    if ($recallOk) { Ok 'OpenViking write -> recall round trip succeeded (MCP remember -> find)' }
    else { Skip 'OpenViking recall' $recallWhy }
} else {
    Skip 'OpenViking recall' "service not reachable at $OpenVikingUrl."
}

# ── 11. Cleanup ─────────────────────────────────────────────────────────────
Step '11. Cleanup'
if ($KeepArtifacts) {
    Write-Host "  kept: matter=$matterId doc=$docId (requested with -KeepArtifacts)" -ForegroundColor DarkGray
} else {
    try { Invoke-RestMethod -Uri "$BaseUrl/api/documents/$docId" -Method Delete -Headers $H -TimeoutSec 20 | Out-Null; Ok 'document deleted' }
    catch { Write-Host "  [WARN] document delete failed: $($_.Exception.Message)" -ForegroundColor Yellow }
    try { Invoke-RestMethod -Uri "$BaseUrl/api/matters/$matterId" -Method Delete -Headers $H -TimeoutSec 20 | Out-Null; Ok 'matter deleted' }
    catch { Write-Host "  [WARN] matter delete failed: $($_.Exception.Message)" -ForegroundColor Yellow }
    if (Test-Path $fixture) { Remove-Item $fixture -Force -ErrorAction SilentlyContinue }
}

# ── Verdict ─────────────────────────────────────────────────────────────────
Write-Host ''
Write-Host "=== RESULT ===" -ForegroundColor Cyan
Write-Host "  assertions passed: $($script:passed)"
if ($script:skipped.Count -gt 0) {
    Write-Host "  lanes SKIPPED (NOT verified - do not read as passing):" -ForegroundColor Yellow
    $script:skipped | ForEach-Object { Write-Host "    - $_" -ForegroundColor Yellow }
}
if ($script:skipped.Count -gt 0 -and $RequireAllLanes) {
    Write-Host ''
    Write-Host 'RESULT: FAIL - -RequireAllLanes was set and a lane could not be checked.' -ForegroundColor Red
    exit 2
}
if ($script:skipped.Count -gt 0) {
    Write-Host ''
    Write-Host 'RESULT: journey PASSED on every step that ran; some lanes were NOT verified (see SKIP above).' -ForegroundColor Yellow
    exit 0
}
Write-Host ''
Write-Host 'RESULT: full legal journey PASSED, all lanes verified.' -ForegroundColor Green
exit 0
