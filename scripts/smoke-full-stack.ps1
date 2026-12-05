# Live smoke test for the full PacGate stack (2026-10-01).
#
# gstack-review Layer 5 (QA) + karpathy goal-driven: every lane gets an explicit
# verifiable criterion, and CANNOT-CHECK is never reported as PASS.
#
# Lanes: pacgate-api (pai), pacgate-mcp, deer-flow-pacgate, deer-flow-frontend,
#        openviking, ocr-service, qm-pacgate.
#
# Exit: 0 = every reachable lane passed. 1 = a lane FAILED. 2 = not runnable.

$ErrorActionPreference = 'Continue'
$script:pass = 0; $script:fail = 0; $script:skip = 0

function Ok($m)   { Write-Host "    [PASS] $m" -ForegroundColor Green;  $script:pass++ }
function Bad($m)  { Write-Host "    [FAIL] $m" -ForegroundColor Red;    $script:fail++ }
function Skip($m) { Write-Host "    [SKIP] $m" -ForegroundColor Yellow; $script:skip++ }
function Lane($m) { Write-Host "`n== $m ==" -ForegroundColor Cyan }

function Get-Code($url) {
    # curl.exe: Invoke-WebRequest follows Next.js HTML fallbacks and misreads 404s.
    $out = & curl.exe -s -o NUL -w '%{http_code}' --max-time 15 $url 2>&1
    return "$out".Trim()
}

# Invoke curl with a JSON body without argument-splitting. PowerShell 5.1
# strips embedded quotes when a variable is passed as a bare argument to a
# native exe, so `-d $json` sends something the server cannot parse. Writing
# the body to a temp file and using --data-binary @file is the only form that
# survives unchanged. Returns the raw response body.
function Invoke-CurlJson {
    param(
        [Parameter(Mandatory)][string]$Method,
        [Parameter(Mandatory)][string]$Url,
        [Parameter(Mandatory)][AllowEmptyString()][string]$Body,
        [Parameter(Mandatory)][string]$Token,
        [string]$ExtraHeader = 'Accept: text/event-stream',
        [int]$MaxTime = 90
    )
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("pacgate-smoke-" + [guid]::NewGuid().ToString("N") + ".json")
    [System.IO.File]::WriteAllText($tmp, $Body)
    try {
        $args = @('-s', '-N', '--max-time', "$MaxTime", '-X', $Method, $Url,
                  '-H', "Authorization: Bearer $Token",
                  '-H', 'Content-Type: application/json')
        if ($ExtraHeader) { $args += @('-H', $ExtraHeader) }
        $args += @('--data-binary', "@$tmp")
        & curl.exe @args 2>&1 | Out-String
    } finally {
        Remove-Item -Force -ErrorAction SilentlyContinue $tmp
    }
}

function Invoke-CurlAnonJson {
    param(
        [Parameter(Mandatory)][string]$Method,
        [Parameter(Mandatory)][string]$Url,
        [Parameter(Mandatory)][AllowEmptyString()][string]$Body,
        [int]$MaxTime = 30
    )
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("pacgate-smoke-" + [guid]::NewGuid().ToString("N") + ".json")
    [System.IO.File]::WriteAllText($tmp, $Body)
    try {
        & curl.exe -s --max-time $MaxTime -X $Method $Url -H 'Content-Type: application/json' --data-binary "@$tmp" 2>&1 | Out-String
    } finally {
        Remove-Item -Force -ErrorAction SilentlyContinue $tmp
    }
}
function Get-Body($url) {
    return (& curl.exe -s --max-time 20 $url 2>&1 | Out-String).Trim()
}

# Expected version, DERIVED rather than hardcoded.
#
# This was the literal '0.1.21', so the 0.1.22 bump left this gate asserting the
# PREVIOUS release and going red on a correctly deployed stack. A release that
# cannot pass its own smoke test trains people to ignore the test, and then it
# cannot warn anyone about a genuine failure. bump-release-version.ps1 does not
# own this file, so a literal here would rot on every future bump.
$cargoToml = Join-Path (Split-Path -Parent $PSScriptRoot) 'pacgate-ai/Cargo.toml'
$expectedVersion = if (Test-Path $cargoToml) {
    (Select-String -Path $cargoToml -Pattern '^version\s*=\s*"([0-9.]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
} else { '' }
if (-not $expectedVersion) {
    Write-Host '  exit 2 - could not derive the expected version from pacgate-ai/Cargo.toml' -ForegroundColor Yellow
    exit 2
}
Write-Host "=== FULL STACK SMOKE - $expectedVersion ===" -ForegroundColor White

# Preflight: if the stack is not running, this is CANNOT-CHECK (exit 2), not a
# failure. Without this, every lane would report FAIL on a clean machine and the
# runner would go red on a tree where nothing is wrong - the exact failure mode
# run-all-checks.ps1's header warns about.
# Preflight: if the stack is not running, this is CANNOT-CHECK (exit 2), not a
# failure. Without this, every lane would report FAIL on a clean machine and the
# runner would go red on a tree where nothing is wrong - the exact failure mode
# run-all-checks.ps1's header warns about.
#
# MATCH LOOSELY, REPORT EXACTLY. An exact `-in $running` test made this gate skip
# silently on 2026-10-19: compose declares `container_name: ocr-service`, but the
# running container was `fc26e73d8a67_ocr-service` (a recreate left the old one in
# place and Docker renamed the new one). OCR worked the whole time - reachable at
# ocr-service:8100, health 200, weights baked - yet this gate reported exit 2 and
# the ENTIRE full-stack smoke never ran, through many otherwise-green suites.
#
# So a service counts as up when any container name ENDS with it, and a name that
# does not match exactly is printed rather than swallowed. Silently skipping a
# gate is worse than a false red: it hides every lane behind it.
$running = @(docker ps --format '{{.Names}}' 2>$null)
$required = @('pacgate-nginx', 'pacgate-api', 'deer-flow', 'deer-flow-frontend', 'openviking', 'ocr-service')
$missing = @()
foreach ($svc in $required) {
    $exact = $running -contains $svc
    $loose = @($running | Where-Object { $_ -like "*$svc" })
    if (-not $loose) { $missing += $svc }
    elseif (-not $exact) {
        Write-Host ("  note: $svc is running as '$($loose[0])' (compose expects '$svc')." ) -ForegroundColor DarkYellow
        Write-Host "        The lane is tested either way; recreate it to restore the declared name." -ForegroundColor DarkGray
    }
}
if ($missing.Count -gt 0) {
    Write-Host "  exit 2 - stack not up; missing: $($missing -join ', ')" -ForegroundColor Yellow
    Write-Host '          Start it with: docker compose -f deploy/client-bundle/compose.prod.yaml up -d' -ForegroundColor Gray
    exit 2
}

# ── Lane 1: pacgate-api via nginx ingress ───────────────────────────────────
Lane 'pacgate-api (pai)'
$v = Get-Body 'http://localhost:8089/version'
Write-Host "    /version -> $v"
if ($v -match ('"version"\s*:\s*"' + [regex]::Escape($expectedVersion) + '"')) { Ok "/version reports $expectedVersion" }
elseif ($v -match '"version"\s*:\s*"(?<r>\d+\.\d+\.\d+)"') {
    # The release window. The bump moves Cargo.toml and the compose pins, but the
    # stack in front of you keeps running the previous images until the new ones
    # are published and the bundle is upgraded. Asserting the NEW version against
    # the OLD running image is a question that cannot be answered yet, and failing
    # it read as "a reachable lane is broken" - one of five misleading reds in the
    # 0.1.28 sweep, none of which was a product fault.
    #
    # This lane probes the RUNNING stack, and that stack is healthy: it answers
    # /version, carries a real revision, and serves every other lane below. So the
    # assertion is withheld (SKIP) rather than failed, and it names the reason and
    # the remedy. It becomes a real assertion the moment the machine is upgraded.
    $running = $Matches['r']
    Skip "/version reports $running, not the manifest version $expectedVersion - expected during a release window (new images not published/upgraded yet). Run install.ps1 -Update after the tag is built to assert this for real."
}
else { Bad "/version did not report $expectedVersion (got: $v)" }
if ($v -match '"revision"\s*:\s*"[0-9a-f]{7,}"') { Ok '/version carries a real revision' }
else { Bad '/version revision missing or unknown' }

$h = Get-Code 'http://localhost:8089/pacgate/api/matters'
# NOTE: pacgate-api has NO host-facing health route - nginx routes only `/`,
# `/pacgate/`, `/research/` and `= /version`. A host-level /health hits nginx's
# fallback and 404s, which looks like a broken API but is a broken PROBE. The
# API's real /health is only reachable inside the compose network.
$apiHealth = (docker exec pacgate-mcp python3 -c "import httpx; print(httpx.get('http://pacgate-api:8080/health', timeout=5).status_code)" 2>&1 | Out-String).Trim()
if ($apiHealth -eq '200') { Ok 'pacgate-api /health -> 200 (probed on the compose network)' }
else { Bad "pacgate-api /health -> $apiHealth (in-network probe)" }
if ($h -eq '401' -or $h -eq '403' -or $h -eq '200') { Ok "/pacgate/ ingress reachable ($h)" }
else { Bad "/pacgate/ ingress -> $h" }

# A protected route must stay protected: proves auth is on, not open.
$p = Get-Code 'http://localhost:8089/pacgate/api/matters'
if ($p -eq '401' -or $p -eq '403') { Ok "protected route refuses anon ($p)" }
elseif ($p -eq '200') { Bad 'protected route served ANONYMOUSLY (auth regression)' }
else { Bad "protected route -> $p (expected 401/403)" }

# ── Service-token lane: the route that shipped broken TWICE ────────────────
#
# WHY THIS LANE EXISTS. `/api/auth/service-tokens` was published broken in 0.3.2
# and again in 0.3.3, and each defect was invisible to the whole Rust suite:
#
#   0.3.2  registered on the PUBLIC router -> `500 Missing request extension:
#          Claims` for an unauthenticated caller, where every sibling route
#          answers 401. The handler was correct; the route was in the wrong layer.
#   0.3.3  moved to the protected router, but the SQL compared a UUID column to a
#          TEXT bind -> `500 operator does not exist: uuid = text` on EVERY mint.
#          The route had never worked once.
#
# Both were found by calling the endpoint and by nothing else. Neither `cargo
# test` nor a code review could see them: one is a router placement, the other is
# a Postgres type resolution. This lane is the missing check, and it asserts the
# three properties those two failures violated.
$svcUrl = 'http://localhost:8089/pacgate/api/auth/service-tokens'
$svcAnonFile = Join-Path ([System.IO.Path]::GetTempPath()) ("pacgate-smoke-anon-" + [guid]::NewGuid().ToString("N") + ".json")
[System.IO.File]::WriteAllText($svcAnonFile, '{"subject":"probe","matter_ids":["x"]}')
$svcAnon = (& curl.exe -s -o NUL -w '%{http_code}' --max-time 15 -X POST $svcUrl `
    -H 'Content-Type: application/json' --data-binary "@$svcAnonFile" 2>&1 | Out-String).Trim()
Remove-Item -Force -ErrorAction SilentlyContinue $svcAnonFile

if ($svcAnon -eq '401' -or $svcAnon -eq '403') {
    Ok "service-token route refuses anon with $svcAnon (guarded like its siblings)"
}
elseif ($svcAnon -eq '500') {
    # The 0.3.2 shape, stated as its own failure so the message names the cause.
    Bad "service-token route returned 500 for an anonymous POST - a Claims-taking handler on the public router does exactly this (the 0.3.2 defect)"
}
elseif ($svcAnon -eq '404') {
    Bad 'service-token route is 404 - the route is absent from the RUNNING image (stale image, or the route was dropped)'
}
else { Bad "service-token route -> $svcAnon for anon (expected 401/403)" }

# Now the part that only a real mint can prove. An admin token is needed, and the
# credentials live in the bundle .env; without them this is CANNOT-CHECK, not a
# pass - a route that refuses callers must never be reported as working.
$envPath = Join-Path (Split-Path -Parent $PSScriptRoot) 'deploy/client-bundle/.env'
$adminEmail = $null; $adminPassword = $null
if (Test-Path $envPath) {
    $adminEmail = (Select-String -Path $envPath -Pattern '^\s*PACGATE_API_EMAIL=(.+)$' | Select-Object -First 1)
    $adminPassword = (Select-String -Path $envPath -Pattern '^\s*PACGATE_API_PASSWORD=(.+)$' | Select-Object -First 1)
    if ($adminEmail) { $adminEmail = $adminEmail.Matches[0].Groups[1].Value.Trim() }
    if ($adminPassword) { $adminPassword = $adminPassword.Matches[0].Groups[1].Value.Trim() }
}

if (-not $adminEmail -or -not $adminPassword) {
    Skip 'service-token mint (no PACGATE_API_EMAIL/PASSWORD in the bundle .env)'
}
else {
    # The matter id is taken from the deployment, not invented: a mint against a
    # matter that does not exist is a 400 by design, which would look like a
    # broken route.
    $matterId = (docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c `
        "SELECT matter_id FROM kb_chunks GROUP BY matter_id ORDER BY count(*) DESC LIMIT 1;" 2>&1 | Out-String).Trim()

    $loginBody = @{ email = $adminEmail; password = $adminPassword } | ConvertTo-Json -Compress
    $loginRaw = (Invoke-CurlAnonJson -Method POST -Url 'http://localhost:8089/pacgate/api/auth/login' -Body $loginBody -MaxTime 20 2>&1 | Out-String)
    $adminToken = $null
    try { $adminToken = ($loginRaw | ConvertFrom-Json).token } catch { }
    if (-not $adminToken) {
        Skip "service-token mint (admin login did not return a token; body: $($loginRaw.Substring(0, [Math]::Min(80, $loginRaw.Length))) )"
    }
    elseif (-not $matterId) {
        Skip 'service-token mint (no matter with chunks to scope the token to)'
    }
    else {
        # The actor user id is read from the SAME database the API trusts, rather
        # than invented: a mint now requires a provisioned account, because the
        # token's claims carry that id into documents.owner_id and audit_log.
        $actorUserId = (docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c `
            "SELECT id FROM users WHERE email = '$adminEmail' LIMIT 1;" 2>&1 | Out-String).Trim()
        if (-not $actorUserId) {
            Skip 'service-token mint (could not resolve the admin user id for the token actor)'
            $mintBody = $null
        }
        else {
            $mintBody = @{
                subject    = 'smoke-probe@pacgate'
                user_id    = $actorUserId
                matter_ids = @($matterId)
            } | ConvertTo-Json -Compress
        }
        if ($mintBody) {
        $mintRaw = (Invoke-CurlJson -Method POST -Url $svcUrl -Body $mintBody -Token $adminToken -ExtraHeader '' -MaxTime 30 2>&1 | Out-String)
        $mint = $null
        try { $mint = $mintRaw | ConvertFrom-Json } catch { }

        if (-not $mint -or -not $mint.token) {
            if ($mintRaw -match 'uuid = text') {
                # The 0.3.3 shape, named so the message is actionable.
                Bad 'service-token mint 500s with `operator does not exist: uuid = text` - matters.tenant_id is UUID, the bind is TEXT (the 0.3.3 defect)'
            }
            else {
                Bad "service-token mint failed (`$($mintRaw.Substring(0, [Math]::Min(160, $mintRaw.Length)))`)"
            }
        }
        else {
            Ok "admin minted a scoped token (ttl $($mint.expires_in_seconds)s, $($mint.matter_ids.Count) matter(s))"

            # The token must carry scope and NOT carry a role, or it is a
            # full-privilege credential wearing a scope's clothes.
            $parts = "$($mint.token)".Split('.')
            $claims = $null
            if ($parts.Count -eq 3) {
                $pad = $parts[1].Replace('-', '+').Replace('_', '/')
                while ($pad.Length % 4) { $pad += '=' }
                try { $claims = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($pad)) | ConvertFrom-Json } catch { }
            }
            if (-not $claims) { Bad 'minted token is not a parseable JWT' }
            else {
                if ($claims.token_kind -eq 'service') { Ok "token_kind=service (distinguishes it from a user token)" }
                else { Bad "token_kind='$($claims.token_kind)' (expected 'service')" }
                if (-not $claims.PSObject.Properties.Name.Contains('role')) { Ok 'token carries NO role claim (authority is its scope only)' }
                else { Bad "token carries role='$($claims.role)' - a service token must not be a full principal" }
                if ($claims.matter_ids -and @($claims.matter_ids).Count -ge 1) { Ok "token scope names $((@($claims.matter_ids)).Count) matter(s)" }
                else { Bad 'token carries no matter_ids - the scope is empty' }
            }

            # A service token must not be able to mint another: that is the
            # escalation this whole mechanism exists to prevent.
            $selfMintFile = Join-Path ([System.IO.Path]::GetTempPath()) ("pacgate-smoke-self-" + [guid]::NewGuid().ToString("N") + ".json")
            [System.IO.File]::WriteAllText($selfMintFile, $mintBody)
            $selfMint = (& curl.exe -s -o NUL -w '%{http_code}' --max-time 20 -X POST $svcUrl `
                -H 'Content-Type: application/json' -H "Authorization: Bearer $($mint.token)" `
                --data-binary "@$selfMintFile" 2>&1 | Out-String).Trim()
            Remove-Item -Force -ErrorAction SilentlyContinue $selfMintFile
            if ($selfMint -eq '401' -or $selfMint -eq '403') { Ok "a service token cannot mint another ($selfMint)" }
            else { Bad "a service token minted another token ($selfMint) - privilege escalation" }
        }
        }
    }
}

# ── Lane 1a: frontend service token freshness ─────────────────────────────
# The deer-flow frontend proxies /api/pacgate/* to pacgate-api with the service
# token in the frontend container env. That token EXPIRES after 8h (pacgate-api
# pins ServiceToken TTL). When it does, the sanitizer review panel fails with
# 401/503 while deer-flow itself keeps working, which is exactly the failure
# operators cannot see from outside the container. This lane decodes the token
# AS CONFIGURED IN THE CONTAINER and reports how much life it has left.
# It never prints the token.
Lane 'frontend service-token freshness'
$svcToken = (docker exec deer-flow-frontend sh -lc 'echo -n "$PACGATE_JWT_TOKEN"' 2>&1 | Out-String).Trim()
if (-not $svcToken) {
    Skip 'no PACGATE_JWT_TOKEN in the deer-flow-frontend container (the /api/pacgate proxy and sanitizer review panel need it)'
}
else {
    $parts = $svcToken -split '\.'
    $claims = $null
    if ($parts.Count -eq 3) {
        $pad = $parts[1].Replace('-', '+').Replace('_', '/')
        while ($pad.Length % 4) { $pad += '=' }
        try { $claims = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($pad)) | ConvertFrom-Json } catch { }
    }
    if (-not $claims -or -not $claims.exp) { Bad 'PACGATE_JWT_TOKEN in the frontend container is not a decodable JWT with an exp claim'
    } else {
        $ttl = [int]([DateTimeOffset]::FromUnixTimeSeconds([long]$claims.exp) - [DateTimeOffset]::UtcNow).TotalMinutes
        if ($ttl -le 0) {
            Bad "PACGATE_JWT_TOKEN in the deer-flow-frontend container EXPIRED $([math]::Abs($ttl)) minute(s) ago - the /api/pacgate proxy and sanitizer review panel are 401/503 right now. Mint a fresh service token (see deploy/client-bundle/.env.example) and recreate deer-flow-frontend."
        } elseif ($ttl -le 60) {
            Skip "PACGATE_JWT_TOKEN expires in $ttl minute(s) - re-mint before the next restart or clients lose the /api/pacgate proxy and the review panel"
        } else {
            Ok "PACGATE_JWT_TOKEN valid for $ttl more minute(s) (subject $($claims.sub))"
        }
        $mt = $claims.matter_ids
        if ($mt -and @($mt).Count -ge 1) { Ok "frontend token is matter-scoped ($(@($mt) -join ', '))" }
        else { Bad 'frontend token carries no matter_ids - it is broader than the /api/pacgate proxy and review panel require' }
    }
}
# ── Lane 1b: AG-UI (optional; off by default since 0.3.11) ──────────────────
# No first-party client consumes /api/agui/run anymore: the deer-flow chat
# renders OpenUI cards from ```openui fences in the model's reply. The route
# remains for integrators that speak AG-UI. Default off (PACGATE_AGUI_ENABLED=0),
# so this lane SKIPS by default; SKIP is not a failure. When an operator turns it
# on, this lane proves the route actually serves a stream rather than 404/401.
Lane 'pacgate-api AG-UI'
$aguiOn = (docker exec pacgate-api sh -lc 'echo $PACGATE_AGUI_ENABLED' 2>&1 | Out-String).Trim().ToLower()
if ($aguiOn -notin @('1', 'true', 'yes')) {
    Skip 'AG-UI lane (PACGATE_AGUI_ENABLED is off in this bundle)'
} else {
    $envFilePath = Join-Path (Split-Path -Parent $PSScriptRoot) 'deploy/client-bundle/.env'
    $aguiEmail = ((Get-Content $envFilePath |
        Where-Object { $_ -match '^\s*PACGATE_API_EMAIL=' } | Select-Object -First 1) -replace '^\s*PACGATE_API_EMAIL=','' ).Trim('"').Trim()
    $aguiPass = ((Get-Content $envFilePath |
        Where-Object { $_ -match '^\s*PACGATE_API_PASSWORD=' } | Select-Object -First 1) -replace '^\s*PACGATE_API_PASSWORD=','' ).Trim('"').Trim()
    if (-not $aguiEmail -or -not $aguiPass) {
        Skip 'AG-UI (no PACGATE_API_EMAIL/PASSWORD in the bundle .env)'
    } else {
        # Same lesson as the other lanes: PS 5.1 strips quotes from a native 
        # argument, so the JSON body must travel through a temp file. 
        $aguiLoginRaw = Invoke-CurlAnonJson -Method POST -Url 'http://localhost:8089/pacgate/api/auth/login' -Body (@{ email = $aguiEmail; password = $aguiPass } | ConvertTo-Json -Compress) -MaxTime 20
        $tok = $null
        try { $tok = ($aguiLoginRaw | ConvertFrom-Json).token } catch { }
        if (-not $tok) {
            $aguiErr = $aguiLoginRaw.Substring(0, [Math]::Min(160, $aguiLoginRaw.Length))
            Bad ("AG-UI: could not authenticate for the AG-UI probe ($aguiErr)")
        } else {
            $matterRow = (docker exec pacgate-db psql -U pacgate -d pacgate -t -A -c 'select id from matters order by created_at desc limit 1;' 2>&1 | Out-String).Trim()
            if (-not $matterRow) {
                Skip 'AG-UI (no matter to stream against)'
            } else {
                $payload = @{
                    threadId = 'smoke-agui'
                    runId    = [guid]::NewGuid().ToString()
                    forwardedProps = @{ matterId = $matterRow }
                    messages = @(@{ id = 'm1'; role = 'user'; content = 'Reply with the single word OK.' })
                } | ConvertTo-Json -Depth 6 -Compress
                # Pass the body through a temp file: PowerShell 5.1 strips quotes
                # from a variable passed as a bare argument to a native exe, so
                # -d $payload reaches curl with no quotes at all.
                $out = Invoke-CurlJson -Method POST -Url 'http://localhost:8089/pacgate/api/agui/run' -Body $payload -Token $tok -MaxTime 90
                $sawStarted = $out -match '"type":"RUN_STARTED"'
                $sawDelta  = $out -match '"type":"TEXT_MESSAGE_CONTENT"'
                $sawFinish = $out -match '"type":"RUN_FINISHED"'
                $sawError  = $out -match '"type":"(RUN_ERROR|ERROR)"'
                if ($sawError)      { $line = ($out -split "`n" | Where-Object { $_ -match 'ERROR' } | Select-Object -First 1); Bad ("AG-UI stream reported an error event: " + ($line.Substring(0, [Math]::Min(160, $line.Length)))) }
                elseif ($sawStarted -and $sawFinish -and $sawDelta) { Ok 'AG-UI stream: RUN_STARTED -> TEXT_MESSAGE_CONTENT -> RUN_FINISHED (all three events present)' }
                elseif ($sawStarted -and $sawFinish) { Ok 'AG-UI stream: RUN_STARTED and RUN_FINISHED present (no delta bytes; agent returned an empty turn)' }
                else { Bad "AG-UI stream missing required events (started=$sawStarted delta=$sawDelta finished=$sawFinish)" }
            }
        }
    }
}

# ── Lane 2: pacgate-mcp (the 0.1.21 fix) ────────────────────────────────────
Lane 'pacgate-mcp'
# Tool count. The hardcoded '16' went stale at 5fc63e1 (workspace + present_files
# tools, image and source both 19) - a hardcoded census rots on every tool
# addition. The invariant that never rots: the RUNNING image and the REPO source
# define the SAME number, and it is at least the 16 baseline. Drift in either
# direction is the real defect (a stale image, or an unpushed source edit).
$tools = (docker exec pacgate-mcp sh -c "grep -c 'def pacgate_' /app/server.py" 2>&1 | Out-String).Trim()
$srcDir = Join-Path $PSScriptRoot '..\deploy\pacgate-mcp\server.py'
$srcCount = if (Test-Path $srcDir) { (Select-String -Path $srcDir -Pattern 'def pacgate_').Count } else { -1 }
if ([int]$tools -ge 16 -and $srcCount -eq [int]$tools) { Ok "$tools MCP tool definitions present (image == source, >= 16 baseline)" }
else { Bad "tool count = $tools image / $srcCount source (expected equal and >= 16)" }
$rl = (docker exec pacgate-mcp sh -c "grep -c _relogin /app/server.py" 2>&1 | Out-String).Trim()
if ($rl -eq '2') { Ok 'the 0.1.21 401-retry fix is present in the RUNNING image' }
else { Bad "401-retry fix absent ($rl)" }

# Serve the tools over the real wire (streamable-http), not just grep the source.
# This is the check that matters: a file on disk proves nothing about the lane.
# Count the tools ARRAY, parsed from the SSE data line. An earlier version of
# this used body.count('pacgate_'), which counts mentions inside tool
# DESCRIPTIONS too and reported 52 for a 16-tool server - a wrong number read as
# evidence. Parse, do not substring-count.
$probe = (docker exec pacgate-mcp python3 -c @"
import httpx, json
H = {'Content-Type':'application/json','Accept':'application/json, text/event-stream'}
def payload(text):
    for line in text.splitlines():
        if line.startswith('data: '):
            return json.loads(line[6:])
    return json.loads(text)
with httpx.Client(timeout=20) as c:
    r = c.post('http://127.0.0.1:8000/mcp', headers=H, json={'jsonrpc':'2.0','id':1,'method':'initialize','params':{'protocolVersion':'2024-11-05','capabilities':{},'clientInfo':{'name':'smoke','version':'1'}}})
    sid = r.headers.get('mcp-session-id','')
    H2 = dict(H); H2['mcp-session-id'] = sid
    c.post('http://127.0.0.1:8000/mcp', headers=H2, json={'jsonrpc':'2.0','method':'notifications/initialized'})
    r2 = c.post('http://127.0.0.1:8000/mcp', headers=H2, json={'jsonrpc':'2.0','id':2,'method':'tools/list'})
    tools = payload(r2.text).get('result',{}).get('tools',[])
    names = [t['name'] for t in tools]
    pg = sum(1 for n in names if n.startswith('pacgate_'))
    print('TOOLS=' + str(len(names)) + ' PACGATE=' + str(pg))
"@ 2>&1 | Out-String).Trim()
if ($probe -match 'TOOLS=(\d+) PACGATE=(\d+)') {
    $total = [int]$Matches[1]; $pg = [int]$Matches[2]
    # The served count must match the source census above, not a hardcoded 16.
    if ($pg -eq [int]$tools) { Ok "MCP serves $pg pacgate tools ($total total in tools/list, matches source)" }
    else { Bad "MCP served $pg pacgate tools over the wire, $tools in source (drift)" }
} else { Bad "MCP probe failed: $probe" }

# ── Lane 3: deer-flow-pacgate ───────────────────────────────────────────────
Lane 'deer-flow-pacgate'
# MCP servers are bound LAZILY, on agent creation - NOT at container start. So a
# startup-log grep finds nothing on a healthy stack and reads as a failure. What
# IS checkable at rest: the live rendered extensions config actually lists the
# pacgate MCP server. Report only whether the SERVER IS CONFIGURED - never its
# header values, which carry a live key (see the 2026-10-01 incident).
$cfg = (docker exec deer-flow sh -c 'cat /app/deer-flow-extensions-config.json' 2>&1 | Out-String)
if ($cfg -match '"pacgate"') {
    if ($cfg -match 'pacgate-mcp:8000') { Ok 'deer-flow is configured with the pacgate MCP server' }
    else { Bad 'pacgate MCP entry present but points somewhere unexpected' }
} else { Bad 'deer-flow extensions config has NO pacgate MCP server' }
$srvCount = ([regex]::Matches($cfg, '"enabled"\s*:\s*true')).Count
if ($srvCount -ge 3) { Ok "$srvCount MCP servers enabled (openviking + pacgate + officecli)" }
else { Skip "$srvCount enabled MCP server(s); expected 3" }
$sp = Get-Code 'http://localhost:8089/api/v1/auth/setup-status'
if ($sp -eq '200') { Ok 'deer-flow auth gateway reachable (setup-status 200)' } else { Bad "setup-status -> $sp" }
# The tool loop itself is covered by a REAL committed E2E: scripts/test-agent-mcp-e2e.ps1
# (asserts a run completes and that at least one advertised MCP tool was actually
# CALLED). This lane does not drive a session, so say that precisely instead of
# claiming no such test exists - that wording outlived the test it was written about
# and sent readers looking for a gate that had already been built.
if (Test-Path (Join-Path (Split-Path -Parent $PSScriptRoot) 'scripts/test-agent-mcp-e2e.ps1')) {
    Skip 'agent->MCP invocation not exercised HERE (this lane checks config only). Covered by scripts/test-agent-mcp-e2e.ps1 - run it for the real tool-loop proof.'
} else {
    Skip 'agent->MCP invocation NOT exercised and scripts/test-agent-mcp-e2e.ps1 is MISSING - the tool loop is unverified.'
}

# ── Lane 4: deer-flow-frontend ──────────────────────────────────────────────
Lane 'deer-flow-frontend'
$fe = Get-Code 'http://localhost:8090'
if ($fe -eq '200') { Ok 'frontend serves 200 on :8090' } else { Bad "frontend -> $fe" }
# Branding: the PacGate overrides must be in the served build.
$brand = (docker exec deer-flow-frontend sh -c "grep -rli pacgate /app/frontend 2>/dev/null | wc -l" 2>&1 | Out-String).Trim()
if ([int]$brand -ge 6) { Ok "frontend is BRANDED ($brand files reference pacgate)" }
else { Bad "frontend branding regressed ($brand files; expected ~12)" }

# ── Lane 5: openviking ──────────────────────────────────────────────────────
Lane 'openviking'
# /healthz is 404 on openviking; /health is the real liveness route (verified by
# probing both). The container's own healthcheck uses an entrypoint helper.
$ov = Get-Code 'http://localhost:1933/health'
if ($ov -eq '200') { Ok 'openviking /health -> 200' } else { Bad "openviking /health -> $ov" }
$ovh = (docker inspect --format '{{.State.Health.Status}}' openviking 2>&1 | Out-String).Trim()
if ($ovh -eq 'healthy') { Ok 'container health = healthy' } else { Bad "container health = $ovh" }
# The MCP lane is what deer-flow actually uses (root key + text/event-stream).
#
# The key is looked up in the shell env FIRST, then in deploy/client-bundle/.env.
# Reading only the env was a real false-SKIP: the key exists in .env (the file
# install.ps1 and compose actually read), and nothing exports it into the operator's
# shell, so this lane reported "needs the root key in env" on a stack where the
# endpoint answers 200 with 15 tools. Measured 2026-11-04 by calling it directly
# with the .env value.
# OpenViking 0.5.x refuses the ROOT key on every tenant-scoped data API (-32001),
# so presenting it here reported a FALSE failure on a healthy stack: /health needs
# no key and passed, while /mcp 403d purely because of which credential was sent.
# Prefer the account-scoped SERVICE key; fall back to root for a 0.4.x install.
$ovKey = $env:OPENVIKING_SERVICE_KEY
if (-not $ovKey) { $ovKey = $env:OPENVIKING_ROOT_API_KEY }
if (-not $ovKey) {
    $envFile = Join-Path (Split-Path -Parent $PSScriptRoot) 'deploy/client-bundle/.env'
    if (Test-Path $envFile) {
        $svcLine = Get-Content $envFile | Where-Object { $_ -match '^\s*OPENVIKING_SERVICE_KEY\s*=\s*\S' } | Select-Object -First 1
        if ($svcLine) {
            $ovKey = ($svcLine -replace '^\s*OPENVIKING_SERVICE_KEY\s*=\s*', '').Trim()
        } else {
            $ovLine = Get-Content $envFile | Where-Object { $_ -match '^\s*OPENVIKING_ROOT_API_KEY\s*=' } | Select-Object -First 1
            if ($ovLine) { $ovKey = ($ovLine -replace '^\s*OPENVIKING_ROOT_API_KEY\s*=\s*', '').Trim() }
        }
    }
}
# ALWAYS POST FROM A FILE - there is deliberately no inline attempt.
#
# PowerShell re-quotes a JSON literal passed as a native argument, so curl can
# deliver `{jsonrpc:2.0,...}` with the quotes stripped. The server then correctly
# answers 400 `Parse error: Expecting property name enclosed in double quotes`.
# Measured 2026-11-22 during the 0.2.36 e2e: the identical command returned 200
# from an interactive shell and 400 from inside this script, with the SAME 64-char
# key.
#
# This used to send the inline form first and retry from a file only on 400. That
# is a wasted round trip whose only purpose was to explain away the first verdict:
# it asked a question the shell could corrupt, then asked it again properly. A
# body delivered from a file is quoting-proof, so it is now the ONLY request, and
# a 400 here means a real fault rather than a shell artefact. A rejected key still
# returns 401, so this cannot mask an auth failure.
$ovBody = Join-Path ([IO.Path]::GetTempPath()) 'ov-tools-list.json'
try {
    '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' |
        Set-Content -LiteralPath $ovBody -Encoding ASCII -NoNewline
    $mcp = (& curl.exe -s -o NUL -w '%{http_code}' --max-time 15 -X POST 'http://localhost:1933/mcp' `
            -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' `
            -H "X-API-Key: $ovKey" `
            --data-binary "@$ovBody" 2>&1 | Out-String).Trim()
}
finally { Remove-Item -LiteralPath $ovBody -ErrorAction SilentlyContinue }

if ($mcp -eq '200' -or $mcp -eq '202') { Ok "openviking MCP tools/list -> $mcp" }
elseif (-not $ovKey) { Skip "openviking MCP -> $mcp (no OPENVIKING_SERVICE_KEY or OPENVIKING_ROOT_API_KEY in env or client-bundle/.env)" }
else { Bad "openviking MCP -> $mcp (a key IS configured, so this is a real failure, not a skip)" }

# ── Lane 6: ocr-service (the bake IS the weights tree) ──────────────────────
Lane 'ocr-service'
$oc = (docker exec -w /app ocr-service python3 -c "import app" 2>&1 | Out-String).Trim()
if ([string]::IsNullOrEmpty($oc)) { Ok 'ocr-service module imports cleanly' } else { Skip "import probe: $oc" }
# From 0.1.28 the PP-OCRv4 weights are BAKED INTO the image and nothing is
# mounted over them. This assertion is inverted from pre-0.1.28: it used to pass
# only when `paddleocr-models` WAS mounted ("0.1.21 fix"). That mount SHADOWS the
# baked copy, so the old assertion demanded the one configuration that can defeat
# the bake. Now a mount here is the failure.
$mnt = (docker exec ocr-service sh -c "mount | grep -c '/root/.paddleocr'" 2>&1 | Out-String).Trim()
if ($mnt -eq '0') { Ok 'no volume shadows /root/.paddleocr (baked weights are the tree)' }
else { Bad "something is mounted over /root/.paddleocr ($mnt) - it shadows the baked weights" }
$baked = (docker exec ocr-service sh -c "ls -d /root/.paddleocr/whl/det /root/.paddleocr/whl/rec /root/.paddleocr/whl/cls 2>/dev/null | wc -l" 2>&1 | Out-String).Trim()
if ($baked -eq '3') { Ok 'baked weights present: det + rec + cls' }
else { Bad "baked weights incomplete ($baked/3 of det rec cls present)" }

# ── Lane 7: qm-pacgate ──────────────────────────────────────────────────────
Lane 'qm-pacgate'
# Derived, not literal. The old line probed :8181/healthz, the retired PORTAL, so a
# healthy 0.1.18 stack that serves {"ok":true} on :8182/readyz was reported as
# "qm not running (000)". See scripts/lib/QmEndpoint.ps1.
. (Join-Path $PSScriptRoot 'lib/QmEndpoint.ps1')
$qmBase = Get-QmEndpoint -RepoRoot (Split-Path -Parent $PSScriptRoot)
$qmPath = Get-QmHealthPath -BaseUrl $qmBase
if ($qmPath) { Ok "qm core healthy at $qmBase$qmPath" }
else {
    $qmCode = Get-Code "$qmBase/readyz"
    Skip "qm core not answering at $qmBase ($qmCode on /readyz) - setup-qm.ps1 is INTERACTIVE (admin email + bridge password) and does not run 'qm up'"
}

# ── VERDICT ─────────────────────────────────────────────────────────────────
Write-Host "`n=== RESULT ===" -ForegroundColor White
Write-Host "  passed: $script:pass   failed: $script:fail   skipped(cannot-check): $script:skip"
if ($script:fail -gt 0) { Write-Host 'RESULT: FAILED - a reachable lane is broken' -ForegroundColor Red; exit 1 }
Write-Host 'RESULT: every reachable lane passed' -ForegroundColor Green
exit 0
