# Pacgate-ai QM bootstrap script
# Run this AFTER install.ps1 has started the main Docker Compose stack.
#
# This script:
#   1. Checks prerequisites (Node 24+, npm, Docker, Ollama)
#   2. Stages qm-pacgate/ into the target directory (from the tracked source)
#   3. Generates signing secrets (openssl rand -hex 32)
#   4. Creates .env with the generated secrets plus the values qm requires
#   5. Prompts for admin email + Pacgate bridge credentials
#   6. Validates config with `qm check`
#   7. Builds the sandbox image with `qm sandbox build`
#
# It does NOT run `qm up` — the engineer should verify config first.

param(
    # Where to stage the deployment. Defaults to <bundle>\qm-pacgate.
    [string]$QmDir,
    # Tracked source of the deployment definition.
    [string]$QmSourceDir,
    # Base URL the bridge account is verified against, from the HOST.
    # 8089 is what compose.prod.yaml publishes for nginx; the /pacgate prefix is
    # nginx's route to pacgate-api (it strips the prefix before proxying).
    # This said 8081 until 2026-10-03 - a port from the old dev layout - so the
    # verification curl at the end of this script pointed at nothing and read as
    # "the bridge account is missing" when it was a wrong URL. It must agree with
    # qm.config.jsonc's PACGATE_API_URL (http://host.docker.internal:8089/pacgate).
    [string]$PacgateApiUrl = "http://localhost:8089/pacgate",

    # --- non-interactive inputs (OPTIONAL) ---------------------------------
    # Left unset, the script prompts exactly as before. When supplied, the three
    # Read-Host prompts are skipped, which makes this script usable from a
    # headless bring-up or a test harness. Additive on purpose: the interactive
    # path an on-site engineer uses is unchanged, because a wrong default here
    # would silently create an account nobody chose.
    [string]$AdminEmail,
    [string]$BridgeEmail,
    # Plain text on the command line is a real exposure (shell history, process
    # list). It exists for automated bring-up only; an operator should let the
    # script prompt, which reads it as a SecureString and never echoes it.
    [string]$BridgePassword
)

$ErrorActionPreference = "Stop"

# Run a native command that may write to stderr WITHOUT the Windows built-in
# PowerShell 5.1 turning that stderr into a terminating error.
#
# Same defect as install.ps1 documents at length: under $ErrorActionPreference =
# "Stop", PS 5.1 turns ANY native command that writes to stderr into a
# TERMINATING error when a redirection is attached - `2>&1`, `2>$null` and `*>`
# are all affected. PowerShell 7 does not. try/catch does not help (the rest of
# the try block is skipped and the assignment is lost). This lowers the
# preference for the duration of the scriptblock and restores it; $LASTEXITCODE
# survives the boundary. A `2>$null` capture is byte-identical to PowerShell 7's.
function Invoke-WithNativeStderr {
    param([Parameter(Mandatory = $true)][scriptblock]$Script)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try { & $Script } finally { $ErrorActionPreference = $previous }
}

# The address the operator must actually open, read from the value the stack is
# running with rather than written into the message.
#
# The auth service accepts a sign-in POST only from the single Origin derived from
# QM_PUBLIC_URL; every other host is refused with "403 cross-origin request refused".
# That makes the printed URL load-bearing, not cosmetic. Measured on 0.2.34 with
# QM_PUBLIC_URL=http://laptop-<x>:8182: localhost:8182 -> 403, 127.0.0.1:8182 -> 403,
# laptop-<x>:8182 -> 200. This function previously did not exist, so the message
# said localhost while the .env said the hostname - the installer's own instructions
# were guaranteed to be refused exactly when the fix was working.
#
# Falls back to compose's own default (${QM_PUBLIC_URL:-http://localhost:8182}) when
# the key is absent, because that is then the origin the auth service really enforces.
# Printing the key when present and the default when absent keeps the message honest
# in both cases; it never reports a host the service would refuse.
#
# 0.1.18 collapsed portal/web-ui/admin/auth into `core`, which publishes 8182
# (QM_PUBLIC_PORT). 8181 was the pre-0.1.18 portal port and serves nothing now.
function Get-PortalUrl {
    $fallback = 'http://localhost:8182'
    $envPath = Join-Path $QmDir '.env'
    if (-not (Test-Path $envPath)) { return $fallback }
    try { $raw = [System.IO.File]::ReadAllText($envPath) } catch { return $fallback }
    $m = [regex]::Match($raw, '(?m)^\s*QM_PUBLIC_URL\s*=\s*(.+?)\s*$')
    if (-not $m.Success) { return $fallback }
    $value = $m.Groups[1].Value.Trim().Trim('"').Trim("'").TrimEnd('/')
    if ([string]::IsNullOrWhiteSpace($value)) { return $fallback }
    return $value
}

# Compute SHA-256 via .NET streaming rather than Get-FileHash: on Windows
# PowerShell 5.1 machines that also have PowerShell 7 installed, PSModulePath can
# point Get-FileHash's module autoload at PS 7's Microsoft.PowerShell.Utility,
# throwing "Get-FileHash is not recognized" mid-install (observed live on this
# machine during install.ps1 -Update at line 1537). Streaming also avoids loading
# multi-MB files into memory.
function Get-PacgateFileSha256 {
    param([Parameter(Mandatory = $true)][string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $fs = New-Object System.IO.FileStream((Resolve-Path -LiteralPath $Path).Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        return ([System.BitConverter]::ToString($sha.ComputeHash($fs)) -replace '-', '').ToUpperInvariant()
    } finally {
        $fs.Dispose()
        $sha.Dispose()
    }
}

function Get-QmSandboxImage {
    param(
        [Parameter(Mandatory = $true)][string]$ComposePath
    )

    if ($env:LOCAL_SANDBOX_IMAGE) {
        return $env:LOCAL_SANDBOX_IMAGE.Trim()
    }
    if (-not (Test-Path -LiteralPath $ComposePath)) {
        throw "Cannot resolve LOCAL_SANDBOX_IMAGE: compose file not found at $ComposePath"
    }

    $compose = [System.IO.File]::ReadAllText($ComposePath)
    $match = [regex]::Match(
        $compose,
        'LOCAL_SANDBOX_IMAGE:\s*\$\{LOCAL_SANDBOX_IMAGE:-(?<image>[^}]+)\}'
    )
    if (-not $match.Success) {
        throw 'Cannot resolve LOCAL_SANDBOX_IMAGE: compose.qm.yaml has no default image'
    }

    $image = $match.Groups['image'].Value.Trim()
    if ($image -notmatch '^ghcr\.io/jzkk720/qm-pacgate-sandbox-local:\d+\.\d+\.\d+$') {
        throw "Cannot resolve LOCAL_SANDBOX_IMAGE: unexpected compose default '$image'"
    }
    return $image
}

function Ensure-QmDockerCli {
    param(
        [Parameter(Mandatory = $true)][string]$QmDir
    )

    $dockerCliPath = Join-Path $QmDir 'patch\docker-cli\docker'
    $dockerCliReady = (Test-Path -LiteralPath $dockerCliPath -PathType Leaf) -and
        ((Get-Item -LiteralPath $dockerCliPath).Length -ge 10MB)
    if ($dockerCliReady) {
        Write-Host "[OK] docker CLI already present" -ForegroundColor DarkGray
        return
    }

    $dockerVer = '28.5.2'
    $tgzName = "docker-$dockerVer.tgz"
    $expectSha = 'ea90cfd12e1eeb12aa1c971741adb8bd4ed88e2a574eaac13f5029a1dbc6300d'
    $url = "https://download.docker.com/linux/static/stable/x86_64/$tgzName"
    Write-Host "`nFetching the static docker CLI ($dockerVer) for the core container..." -ForegroundColor Cyan
    $tgzPath = Join-Path $env:TEMP $tgzName
    Invoke-WebRequest -Uri $url -OutFile $tgzPath -TimeoutSec 300
    $actualSha = (Get-PacgateFileSha256 -Path $tgzPath).ToLower()
    if ($actualSha -ne $expectSha) {
        Write-Host "ERROR: docker CLI checksum mismatch: want $expectSha got $actualSha" -ForegroundColor Red
        Write-Host "       Do NOT install an unverified binary. Check the version and update the hash." -ForegroundColor Red
        exit 1
    }
    if (Test-Path -LiteralPath $dockerCliPath) {
        # Docker creates an empty directory at a missing bind-mount source.
        # Remove only this generated path before installing the real binary.
        Remove-Item -LiteralPath $dockerCliPath -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dockerCliPath) | Out-Null
    tar -xzf $tgzPath -C $env:TEMP "docker/docker"
    Copy-Item (Join-Path $env:TEMP "docker\docker") $dockerCliPath -Force
    Remove-Item $tgzPath, (Join-Path $env:TEMP 'docker') -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host "[OK] docker CLI staged: $dockerCliPath" -ForegroundColor Green
}

# $PSScriptRoot = <repo>\deploy\client-bundle, so the repo root is two levels up
# and the tracked deployment definition lives in deploy/qm-pacgate.
if (-not $QmSourceDir) { $QmSourceDir = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'deploy/qm-pacgate' }
if (-not $QmDir) { $QmDir = Join-Path $PSScriptRoot 'qm-pacgate' }

Write-Host "=== Pacgate-ai QM Bootstrap ===" -ForegroundColor Cyan

# 1. Check prerequisites
if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
    Write-Host "ERROR: Node.js not found. Install Node.js 24+ from https://nodejs.org" -ForegroundColor Red
    exit 1
}
$nodeVersion = Invoke-WithNativeStderr { node --version 2>$null }
if ($nodeVersion -and [int]($nodeVersion -replace 'v(\d+).*', '$1') -lt 24) {
    Write-Host "ERROR: Node.js 24+ required, found $nodeVersion" -ForegroundColor Red
    exit 1
}
Write-Host "[OK] Node.js $nodeVersion" -ForegroundColor Green

if (-not (Get-Command npm -ErrorAction SilentlyContinue)) {
    Write-Host "ERROR: npm not found" -ForegroundColor Red
    exit 1
}
Write-Host "[OK] npm detected" -ForegroundColor Green

if (-not (Get-Command docker -ErrorAction SilentlyContinue)) {
    Write-Host "ERROR: Docker not found" -ForegroundColor Red
    exit 1
}
Write-Host "[OK] Docker detected" -ForegroundColor Green

# 2. Stage the qm-pacgate deployment.
#
# THIS WAS DOCUMENTED BUT NEVER IMPLEMENTED. The header said the script "Copies
# qm-pacgate/ to the target directory" and .gitignore described the runtime copy
# as "staged by setup-qm.ps1" - but no Copy-Item existed, so a fresh machine hit
# 'qm-pacgate directory not found' at the default path and the operator was told
# to copy it by hand. The tracked source is deploy/qm-pacgate/; the runtime copy
# lives in the (gitignored) bundle path because `qm` writes generated files into
# its deployment directory.
if (-not (Test-Path $QmSourceDir)) {
    Write-Host "ERROR: qm deployment source not found at $QmSourceDir" -ForegroundColor Red
    Write-Host "  Expected the tracked definition at <repo>\deploy\qm-pacgate." -ForegroundColor Yellow
    Write-Host "  Pass -QmSourceDir <path> if your checkout differs." -ForegroundColor Yellow
    exit 1
}

if (Test-Path $QmDir) {
    # Re-staging an existing deployment must not silently discard local edits to
    # the config, so only the tracked definition files are refreshed and .env and
    # node_modules are left alone.
    Write-Host "[OK] $QmDir already exists - refreshing the deployment definition" -ForegroundColor Green
}
else {
    Write-Host "`nStaging qm-pacgate into $QmDir..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Force -Path $QmDir | Out-Null
}

# Copy the deployment definition, excluding anything machine-local or generated.
# .env holds the generated secrets and must never be overwritten by a re-run.
$exclude = @('.env', 'node_modules', '.generated')
Get-ChildItem -LiteralPath $QmSourceDir -Force | Where-Object { $exclude -notcontains $_.Name } | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination $QmDir -Recurse -Force
}
Write-Host "[OK] Deployment definition staged from $QmSourceDir" -ForegroundColor Green

# 3. Install dependencies
Write-Host "`nInstalling qm dependencies..." -ForegroundColor Cyan
Push-Location $QmDir
try {
    if (Test-Path package-lock.json) {
        npm ci
    } else {
        npm install
    }
    if ($LASTEXITCODE -ne 0) {
        Write-Host "ERROR: npm install failed" -ForegroundColor Red
        exit 1
    }
    Write-Host "[OK] Dependencies installed" -ForegroundColor Green

    # 4. Generate signing secrets
    Write-Host "`nGenerating signing secrets..." -ForegroundColor Cyan

    function New-SecretHex {
        $bytes = New-Object byte[] 32
        [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
        return -join ($bytes | ForEach-Object { $_.ToString("x2") })
    }

    $secrets = @{
        CAPABILITY_SECRET      = New-SecretHex
        CONNECTOR_SECRET_KEY   = New-SecretHex
        CORE_SIGNING_SECRET    = New-SecretHex
        PORTAL_IDENTITY_SECRET = New-SecretHex
        SKILL_SIGNING_SECRET   = New-SecretHex
    }

    # 5. Admin email + Pacgate bridge credentials (prompted, or taken from params).
    #
    # THE BRIDGE IS A SEPARATE, LEAST-PRIVILEGE SERVICE ACCOUNT, and the default
    # here is restored to match the rest of the documentation. This block briefly
    # defaulted the bridge to the deployment's own PACGATE_API_EMAIL; that was
    # wrong and is reverted.
    #
    # What the documentation actually says, in the repo's own words:
    #   QM-BRINGUP-RUNBOOK.md - "Pacgate bridge (a service account in
    #   pacgate-api, used by the sandbox tool): PACGATE_API_EMAIL=
    #   qm-bridge@pacgate.local"
    #   README-client.md - "Register a service account in pacgate-api ... This
    #   account is used by the qm sandbox bridge tool to authenticate with
    #   pacgate-api."
    # Fifteen files reference it, including the client-facing handbooks. It is a
    # deliberate boundary: the sandbox is the least-trusted lane in the stack - it
    # runs model-directed tool calls - so it gets its own attorney-scoped
    # credential rather than the deployment's own identity. Collapsing the two
    # would hand a sandbox the same principal the install path uses.
    #
    # Why the earlier "register is first-user-only, so a second account is
    # impossible" reasoning was wrong: it was true only while register was the
    # ONLY provisioning route. That was the real gap - the 403 said "An
    # administrator must create further accounts" while no such route existed.
    # `POST /api/auth/users` now exists for exactly this, so provisioning the
    # bridge is a supported operation and the boundary can be kept.
    Write-Host "`n=== Configuration ===" -ForegroundColor Cyan

    $existingEnvValues = @{}
    if (Test-Path -LiteralPath '.env') {
        foreach ($line in Get-Content -LiteralPath '.env') {
            if ($line -match '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$') {
                $existingEnvValues[$Matches[1]] = $Matches[2].Trim()
            }
        }
    }
    $existingAdmin = ''
    if ($existingEnvValues.ContainsKey('AUTH_ALLOWED_EMAILS') -and $existingEnvValues['AUTH_ALLOWED_EMAILS']) {
        $existingAdmin = ($existingEnvValues['AUTH_ALLOWED_EMAILS'] -split ',')[0].Trim()
    } elseif ($existingEnvValues.ContainsKey('ADMIN_GRANTS') -and $existingEnvValues['ADMIN_GRANTS']) {
        $existingAdmin = (($existingEnvValues['ADMIN_GRANTS'] -split ',')[0] -split ':')[0].Trim()
    }
    $existingBridgeEmail = if ($existingEnvValues.ContainsKey('PACGATE_API_EMAIL')) {
        $existingEnvValues['PACGATE_API_EMAIL']
    } else { '' }
    $existingBridgePassword = if ($existingEnvValues.ContainsKey('PACGATE_API_PASSWORD')) {
        $existingEnvValues['PACGATE_API_PASSWORD']
    } else { '' }

    $adminEmail = if ($AdminEmail) {
        $AdminEmail
    } elseif ($existingAdmin) {
        $existingAdmin
    } else {
        Read-Host "Enter the administrator's work email (lowercased)"
    }
    if (-not $adminEmail) {
        Write-Host "ERROR: Admin email is required" -ForegroundColor Red
        exit 1
    }
    $adminEmail = $adminEmail.ToLowerInvariant()

    $bridgeEmail = if ($BridgeEmail) {
        $BridgeEmail
    } elseif ($existingBridgeEmail) {
        $existingBridgeEmail
    } else {
        Read-Host "Enter the Pacgate bridge service-account email (e.g. qm-bridge@pacgate.local)"
    }
    if (-not $bridgeEmail) {
        Write-Host "ERROR: Bridge email is required" -ForegroundColor Red
        exit 1
    }

    if ($BridgePassword) {
        # Non-interactive: the value arrived as plain text, so it is already a
        # string. Never echoed, never written to a log.
        $plainPassword = $BridgePassword
    } elseif ($existingBridgePassword) {
        $plainPassword = $existingBridgePassword
    }
    else {
        $bridgePassword = Read-Host "Enter the Pacgate bridge service-account password" -AsSecureString
        $plainPassword = [System.Runtime.InteropServices.Marshal]::PtrToStringAuto(
            [System.Runtime.InteropServices.Marshal]::SecureStringToBSTR($bridgePassword)
        )
    }
    if (-not $plainPassword) {
        Write-Host "ERROR: Bridge password is required" -ForegroundColor Red
        exit 1
    }

    # ------------------------------------------------------------------
    # VERIFY THE BRIDGE CREDENTIAL BEFORE IT IS WRITTEN INTO .env.
    #
    # Added 2026-10-17 after a real divergence was found in the field: qm's .env
    # held a password that authenticated with NOTHING, so every pacgate tool call
    # from a qm sandbox returned 401, while every container reported healthy and
    # the entire 39-gate suite stayed green. See
    # deploy/INCIDENT-2026-10-17-cross-stack-credential-divergence.md.
    #
    # The old flow wrote whatever was typed and only PROBED later, at line ~480 -
    # and even then a failure was a [WARN] with a successful exit. That ordering is
    # the defect: a bad credential got persisted, and the operator was left to fix
    # it by hand. Verifying BEFORE the write converts a silent, persistent
    # misconfiguration into a loud stop, and it costs one HTTP call.
    #
    # The probe is intentionally read-only: a login, never a create. Account
    # creation still happens downstream so the existing provisioning comments
    # (and their 403 reasoning) stay accurate.
    #
    # A non-401 outcome (DNS, TLS, 500, timeout) must NOT block setup - the API
    # being briefly unreachable is not evidence that the password is wrong. Only
    # a definite rejection stops the run.
    # ------------------------------------------------------------------
    $loginProbePath = Join-Path ([System.IO.Path]::GetTempPath()) "qm-bridge-probe-$PID.json"
    try {
        [System.IO.File]::WriteAllText(
            $loginProbePath,
            (@{ email = $bridgeEmail; password = $plainPassword } | ConvertTo-Json -Compress),
            [System.Text.UTF8Encoding]::new($false)
        )
        $probeStatus = $null
        $probeOk = $false
        try {
            $probe = Invoke-RestMethod -Uri "$PacgateApiUrl/api/auth/login" -Method Post `
                -ContentType 'application/json' -InFile $loginProbePath -TimeoutSec 20
            if ($probe.token) { $probeOk = $true }
        } catch {
            if ($_.Exception.Response) { $probeStatus = [int]$_.Exception.Response.StatusCode }
        }

        if ($probeOk) {
            Write-Host "[OK] Bridge credential verified against $PacgateApiUrl" -ForegroundColor Green
        } elseif ($probeStatus -eq 401) {
            # A 401 here is the NORMAL first-install outcome, not a failure.
            #
            # WHY THIS CHANGED (2026-10-19). Step 8b below creates the bridge
            # account when its own login probe fails, and it says so plainly ("with
            # open registration closed, nothing mints the bridge account on a fresh
            # DB"). But this pre-check ran FIRST and exited 1 on 401, so on a fresh
            # database step 8b was unreachable - the script died at the check whose
            # entire purpose is to protect a write that had not happened yet.
            #
            # Measured on a genuinely fresh install: `setup-qm.ps1` refused with
            # "the supplied password was REJECTED by pacgate-api (401)" and the qm
            # stack then failed to boot with 7 misconfigurations, because no .env
            # had ever been written. install.ps1 reports that only as a [WARN] and
            # still prints "Pacgate-ai is running".
            #
            # Distinguishing the two 401 cases is what keeps the 2026-10-17 guard
            # intact: if the account EXISTS and the password differs, step 8b's
            # create attempt hits the unique constraint and its re-probe reports
            # "exists, password DIFFERS from .env" with a [WARN]. So the real
            # divergence is still surfaced - it is just no longer fatal before the
            # account has had a chance to be created.
            Write-Host "[..] Bridge account not found yet (401) - expected on a first install." -ForegroundColor Gray
            Write-Host "     Step 8b creates it after qm is configured. If this account" -ForegroundColor Gray
            Write-Host "     already EXISTS, step 8b will report that its password differs." -ForegroundColor Gray
        } else {
            Write-Host "[WARN] Could not verify the bridge credential (pacgate-api said $probeStatus)." -ForegroundColor Yellow
            Write-Host "  Continuing - an unreachable API is not proof the password is wrong. Re-run" -ForegroundColor Yellow
            Write-Host "  this script once pacgate-api is reachable to verify." -ForegroundColor Yellow
        }
    } finally {
        if (Test-Path -LiteralPath $loginProbePath) { Remove-Item -LiteralPath $loginProbePath -Force -ErrorAction SilentlyContinue }
    }

    # ── Ensure-BridgeAccount ────────────────────────────────────────────────
    # Mint the Pacgate bridge account if it does not already work.
    #
    # Called from BOTH exits: the first-install path (step 8b) and the
    # ".env already exists" path. It must run on every setup-qm invocation,
    # because a qm .env carrying valid-shaped credentials for a nonexistent
    # account is exactly the state that 401s on the first sandbox tool call.
    function Ensure-BridgeAccount {
        if (-not $bridgeEmail -or -not $plainPassword) {
            Write-Host "[..] No bridge credentials supplied - skipping bridge check." -ForegroundColor Gray
            return
        }
        Write-Host "`nEnsuring the Pacgate bridge account works (login probe, then create if missing)..." -ForegroundColor Cyan
        $pairBody = Join-Path $env:TEMP "qm-pair-$PID.json"
        $mkBody   = Join-Path $env:TEMP "qm-mkuser-$PID.json"
        try {
            [System.IO.File]::WriteAllText($pairBody, (@{ email = $bridgeEmail; password = $plainPassword } | ConvertTo-Json -Compress), [System.Text.UTF8Encoding]::new($false))
            $bridgeLogin = $null
            try { $bridgeLogin = Invoke-RestMethod -Uri "$PacgateApiUrl/api/auth/login" -Method Post -ContentType 'application/json' -InFile $pairBody -TimeoutSec 20 } catch { }
            if ($bridgeLogin -and $bridgeLogin.token) {
                Write-Host "[OK] Bridge account already works: $bridgeEmail" -ForegroundColor Green
                return
            }

            # Creation needs an ADMIN token: /api/auth/users requires the admin
            # role, and the bridge account it mints is deliberately only an
            # attorney. Without this the call would 403 and the bridge would stay
            # unminted - which is what happened on the fresh install this was
            # written for (the account did not exist AND there was no admin token).
            $adminToken = $null
            $adminEmailInEnv = $null
            $adminPassInEnv  = $null
            $mainEnvPath = Join-Path (Split-Path -Parent $PSScriptRoot) '.env'
            if (Test-Path -LiteralPath (Join-Path $PSScriptRoot '.env')) { $mainEnvPath = Join-Path $PSScriptRoot '.env' }
            if (Test-Path -LiteralPath $mainEnvPath) {
                foreach ($line in (Get-Content -LiteralPath $mainEnvPath -ErrorAction SilentlyContinue)) {
                    if ($line -match '^\s*PACGATE_API_EMAIL\s*=\s*(.+)$')    { $adminEmailInEnv = $Matches[1].Trim() }
                    if ($line -match '^\s*PACGATE_API_PASSWORD\s*=\s*(.+)$') { $adminPassInEnv  = $Matches[1].Trim() }
                }
            }
            if ($adminEmailInEnv -and $adminPassInEnv) {
                $admBody = Join-Path $env:TEMP "qm-adm-$PID.json"
                try {
                    [System.IO.File]::WriteAllText($admBody, (@{ email = $adminEmailInEnv; password = $adminPassInEnv } | ConvertTo-Json -Compress), [System.Text.UTF8Encoding]::new($false))
                    $adm = Invoke-RestMethod -Uri "$PacgateApiUrl/api/auth/login" -Method Post -ContentType 'application/json' -InFile $admBody -TimeoutSec 20
                    if ($adm.token) { $adminToken = $adm.token }
                } catch { }
                finally { Remove-Item $admBody -Force -ErrorAction SilentlyContinue }
            }

            if (-not $adminToken) {
                Write-Host "[WARN] cannot create the bridge account: no admin token." -ForegroundColor Yellow
                Write-Host "       The account it needs is PACGATE_API_EMAIL in the main .env, and" -ForegroundColor Yellow
                Write-Host "       that login failed. Reset that password, then re-run this script." -ForegroundColor Yellow
                Write-Host "       Until then the first sandbox tool call will 401." -ForegroundColor Yellow
                return
            }

            [System.IO.File]::WriteAllText($mkBody, (@{ email = $bridgeEmail; password = $plainPassword; role = 'attorney' } | ConvertTo-Json -Compress), [System.Text.UTF8Encoding]::new($false))
            try {
                $created = Invoke-RestMethod -Uri "$PacgateApiUrl/api/auth/users" -Method Post -ContentType 'application/json' -Headers @{ Authorization = "Bearer $adminToken" } -InFile $mkBody -TimeoutSec 20
                Write-Host "[OK] Bridge account created: $bridgeEmail (user_id $($created.user_id))" -ForegroundColor Green
            }
            catch {
                # Duplicate on a re-run lands here with a 500 unique-constraint
                # body. Re-probe login to distinguish "exists, password matches"
                # (fine) from "exists, password DIFFERS from .env" (real problem).
                $bridgeLogin2 = $null
                try { $bridgeLogin2 = Invoke-RestMethod -Uri "$PacgateApiUrl/api/auth/login" -Method Post -ContentType 'application/json' -InFile $pairBody -TimeoutSec 20 } catch { }
                if ($bridgeLogin2 -and $bridgeLogin2.token) {
                    Write-Host "[OK] Bridge account exists (password matches .env): $bridgeEmail" -ForegroundColor Green
                }
                else {
                    Write-Host "[WARN] bridge account creation failed and login does not match - the first sandbox tool call will 401." -ForegroundColor Yellow
                    Write-Host "       Fix: reset the bridge password in pacgate-api, or update qm's .env PACGATE_API_* to the working credential." -ForegroundColor Yellow
                }
            }
        }
        finally {
            Remove-Item $pairBody, $mkBody -Force -ErrorAction SilentlyContinue
        }
    }

    # 6. Create .env
    #
    # GUARDED, and this guard is the point. Re-running this script used to fall
    # through to step 6 and OVERWRITE .env with freshly generated secrets. That
    # contradicts the rule this script already states at line ~104 ("`.env` holds
    # the generated secrets and must never be overwritten by a re-run") and it
    # breaks the running stack in a way that looks like an auth bug:
    #
    #   - POSTGRES_PASSWORD is regenerated, but the qm-pacgate-pgdata volume still
    #     holds the old role password. qm-pacgate-core then cannot open its
    #     DATABASE_URL. (Hit for real on 2026-10-03; the fix was recreating the
    #     volume.)
    #   - AUTH_TOKEN_SECRET / CORE_SIGNING_SECRET / AUTH_SIGNING_JWK rotate, so
    #     every issued session is silently invalidated mid-use.
    #
    # Secrets are per-deployment and are never typed by a human, so there is no
    # scenario where regenerating them automatically is the right default. Refuse,
    # and tell the operator how to do it deliberately.
    if (Test-Path '.env') {
        Write-Host "`n[SKIP] .env already exists - preserved, NOT regenerated." -ForegroundColor Green
        Write-Host "       qm secrets (POSTGRES_PASSWORD, AUTH_TOKEN_SECRET, AUTH_SIGNING_JWK)" -ForegroundColor Gray
        Write-Host "       are pinned to the data already in the qm volumes. Regenerating them" -ForegroundColor Gray
        Write-Host "       here would leave core unable to open its own database and would" -ForegroundColor Gray
        Write-Host "       invalidate every live session." -ForegroundColor Gray
        Write-Host "       To rotate on purpose: stop qm, delete .env AND the volume" -ForegroundColor Gray
        Write-Host "       'qm-pacgate-pgdata', then re-run. That loses qm's data." -ForegroundColor Gray
        Write-Host "`nReusing the existing bridge identity from .env:" -ForegroundColor Gray
        foreach ($line in (Get-Content -LiteralPath '.env')) {
            if ($line -match '^\s*PACGATE_API_EMAIL\s*=\s*(.+)$') {
                Write-Host "  PACGATE_API_EMAIL=$($Matches[1].Trim())" -ForegroundColor DarkGray
            }
        }

        # Config is still validated so a stale/broken .env is reported rather than
        # discovered later as a crash-looping container.
        Write-Host "`nValidating qm config..." -ForegroundColor Cyan

        # Additive repair of QM_PUBLIC_URL (fix 2026-10-19). Machines installed
        # before this key existed have no QM_PUBLIC_URL, so compose falls back to
        # http://localhost:8182 for the OIDC issuer, redirect URI and portal URL -
        # and since OAuth is a BROWSER redirect, every remote user lands on their
        # own loopback and cannot sign in. This key is NOT a secret and is not
        # pinned to any data, so it can be repaired in place without touching the
        # secrets or volumes that made regeneration unsafe.
        $qmEnvPath = Join-Path (Get-Location) '.env'
        $qmEnvRaw = [System.IO.File]::ReadAllText($qmEnvPath)
        if ($qmEnvRaw -match '(?m)^\s*QM_PUBLIC_URL\s*=') {
            Write-Host "[OK] QM_PUBLIC_URL already set" -ForegroundColor Green
        }
        else {
            $repairHost = try { ([System.Net.Dns]::GetHostName()).ToLower() } catch { 'localhost' }
            $repairUrl = if ($env:QM_PUBLIC_URL) { $env:QM_PUBLIC_URL.TrimEnd('/') } else { "http://${repairHost}:8182" }
            $prefix = if ($qmEnvRaw.Length -eq 0 -or $qmEnvRaw.EndsWith("`n")) { '' } else { "`r`n" }
            [System.IO.File]::AppendAllText(
                $qmEnvPath,
                "$prefix" + "QM_PUBLIC_URL=$repairUrl`r`n",
                [System.Text.UTF8Encoding]::new($false)
            )
            Write-Host "[OK] Added QM_PUBLIC_URL=$repairUrl (browser-facing OAuth origin)." -ForegroundColor Green
            Write-Host "     Without it the OIDC issuer advertised localhost and remote" -ForegroundColor Gray
            Write-Host "     sign-in redirected users to their own machine." -ForegroundColor Gray
            Write-Host "     Only core needs recreating - it IS the front door in 0.1.18+." -ForegroundColor Gray
            Write-Host "       docker compose -f compose.qm.yaml up -d --force-recreate --no-deps core" -ForegroundColor Gray
            $qmEnvRaw = [System.IO.File]::ReadAllText($qmEnvPath)
        }

        # Additive repair of FIRECRAWL_API_KEY (fix 2026-11-05).
        #
        # The sandbox tool `firecrawl-qm` and the qm agent's web SKILL both read
        # FIRECRAWL_API_KEY from the sandbox secretEnv, which compose.qm.yaml
        # forwards from this .env. The generator below only writes it on a FIRST
        # bootstrap, so every machine installed before the key existed had no
        # web lane - and because the tool exits non-zero rather than degrading,
        # the agent just saw "FIRECRAWL_API_KEY is required" with no hint that a
        # one-line paste would fix it.
        #
        # Read from the main bundle's .env, exactly like the first-run path: the
        # key is per-machine, so the operator pastes it once there. Like
        # QM_PUBLIC_URL this is not a secret that is pinned to data, so it can be
        # added in place without disturbing the generated secrets.
        $fcMainEnv = Join-Path $PSScriptRoot '.env'
        $fcRepairKey = ''
        if (Test-Path -LiteralPath $fcMainEnv) {
            foreach ($line in (Get-Content -LiteralPath $fcMainEnv)) {
                if ($line -match '^\s*FIRECRAWL_API_KEY\s*=\s*(.*)$') { $fcRepairKey = $Matches[1].Trim() }
            }
        }
        $qmFirecrawl = [regex]::Match($qmEnvRaw, '(?m)^\s*FIRECRAWL_API_KEY\s*=\s*(.*)$')
        if ($qmFirecrawl.Success) {
            $qmFirecrawlKey = $qmFirecrawl.Groups[1].Value.Trim()
            if ($qmFirecrawlKey -ne $fcRepairKey) {
                $qmEnvRaw = [regex]::Replace(
                    $qmEnvRaw,
                    '(?m)^\s*FIRECRAWL_API_KEY\s*=.*$',
                    "FIRECRAWL_API_KEY=$fcRepairKey"
                )
                [System.IO.File]::WriteAllText(
                    $qmEnvPath,
                    $qmEnvRaw,
                    [System.Text.UTF8Encoding]::new($false)
                )
                Write-Host "[OK] Reconciled FIRECRAWL_API_KEY from the main bundle .env." -ForegroundColor Green
                Write-Host "     Recreate the core so the sandbox picks it up:" -ForegroundColor Gray
                Write-Host "       docker compose -f compose.qm.yaml up -d --force-recreate --no-deps core" -ForegroundColor Gray
            } elseif ($qmFirecrawlKey) {
                Write-Host "[OK] FIRECRAWL_API_KEY already matches the qm .env" -ForegroundColor Green
            } else {
                Write-Host "[WARN] FIRECRAWL_API_KEY is blank in the qm .env" -ForegroundColor Yellow
            }
        }
        elseif (-not $fcRepairKey) {
            Write-Host "[WARN] FIRECRAWL_API_KEY is not set in $fcMainEnv" -ForegroundColor Yellow
            Write-Host "  The qm agent's firecrawl-qm tool will report 'FIRECRAWL_API_KEY is required'" -ForegroundColor Yellow
            Write-Host "  and web search/scrape will be unavailable. Set it in the bundle .env and re-run." -ForegroundColor Yellow
        }
        else {
            $fcPrefix = if ($qmEnvRaw.Length -eq 0 -or $qmEnvRaw.EndsWith("`n")) { '' } else { "`r`n" }
            [System.IO.File]::AppendAllText(
                $qmEnvPath,
                "$fcPrefix" + "FIRECRAWL_API_KEY=$fcRepairKey`r`n",
                [System.Text.UTF8Encoding]::new($false)
            )
            Write-Host "[OK] Added FIRECRAWL_API_KEY to the qm .env (web search/scrape lane)." -ForegroundColor Green
            Write-Host "     Recreate the core so the sandbox picks it up:" -ForegroundColor Gray
            Write-Host "       docker compose -f compose.qm.yaml up -d --force-recreate --no-deps core" -ForegroundColor Gray
        }

        npm exec qm -- check
        if ($LASTEXITCODE -ne 0) {
            Write-Host "ERROR: qm check failed against the EXISTING .env - the file needs review." -ForegroundColor Red
            exit 1
        }
        Write-Host "[OK] qm check passed" -ForegroundColor Green

        # `.env` was preserved, but the bridge account still has to exist. This
        # used to be unreachable on a re-run: the block that mints the account sat
        # after this return. See Ensure-BridgeAccount's own comment.
        Ensure-BridgeAccount
        Ensure-QmDockerCli -QmDir $QmDir
        $keeper = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'scripts/ensure-qm-sandbox.ps1'
        if (Test-Path -LiteralPath $keeper) {
            & $keeper -StagedDir $QmDir
            if ($LASTEXITCODE -ne 0) {
                Write-Host "[WARN] could not establish the sandbox image holder; a prune may remove the image." -ForegroundColor Yellow
                Write-Host "       Re-run: $keeper" -ForegroundColor DarkGray
            }
        }

        Write-Host "`n=== QM already bootstrapped (nothing regenerated) ===" -ForegroundColor Green
        Write-Host "  Start/refresh the stack with:" -ForegroundColor White
        Write-Host "    cd qm-pacgate" -ForegroundColor Gray
        Write-Host "    docker compose -f compose.qm.yaml up -d" -ForegroundColor Gray
        Write-Host "  Sign in at: $(Get-PortalUrl)" -ForegroundColor White
        Write-Host "  (The auth service accepts ONE origin - the one in QM_PUBLIC_URL. A" -ForegroundColor Gray
        Write-Host "   different host is refused with 403 cross-origin, so use this URL" -ForegroundColor Gray
        Write-Host "   exactly as shown.)" -ForegroundColor Gray
        return
    }

    Write-Host "`nCreating .env..." -ForegroundColor Cyan

    # Postgres password for the qm stack's own database. Generated, not prompted:
    # it is internal to the deployment and never typed by a human. compose.qm.yaml
    # has NO default for POSTGRES_PASSWORD, so an unset value substitutes an EMPTY
    # string into DATABASE_URL and qm fails to reach its own database.
    $pgPassword = New-SecretHex

    # OpenViking credentials. Required because qm sandbox declares them in
    # secretEnv and compose has no default. Read from the main bundle .env.
    #
    # 2026-11-25 (OpenViking 0.5.x): the key the sandbox presents to /mcp is the
    # ACCOUNT-SCOPED SERVICE key, not the root key. The previous note said /mcp
    # authenticated with the ROOT key and the app key returned 401 - true on 0.4.16,
    # and INVERTED on 0.5.x, where the root key returns
    #   -32001 "ROOT API keys cannot access tenant-scoped data APIs"
    # while the service key works. Passing the root key breaks every ov-* sandbox
    # tool on upgrade - measured live 2026-11-25 as lane E7 -> 403.
    $mainEnv = Join-Path $PSScriptRoot '.env'
    $ovRoot = ''; $ovApi = ''; $fcKey = ''; $ovService = ''
    if (Test-Path $mainEnv) {
        foreach ($line in (Get-Content -LiteralPath $mainEnv)) {
            if ($line -match '^\s*OPENVIKING_SERVICE_KEY\s*=\s*(.+)$') { $ovService = $Matches[1].Trim() }
            elseif ($line -match '^\s*OPENVIKING_ROOT_API_KEY\s*=\s*(.+)$') { $ovRoot = $Matches[1].Trim() }
            elseif ($line -match '^\s*OPENVIKING_API_KEY\s*=\s*(.+)$') { $ovApi = $Matches[1].Trim() }
            elseif ($line -match '^\s*FIRECRAWL_API_KEY\s*=\s*(.+)$') { $fcKey = $Matches[1].Trim() }
        }
    }
    # The sandbox presents OPENVIKING_API_KEY. Point it at the service key when
    # one exists; leave the operator value alone when it does not (0.4.16).
    if ($ovService) { $ovApi = $ovService }
    if (-not $ovRoot) {
        Write-Host "[WARN] OPENVIKING_ROOT_API_KEY not found in $mainEnv" -ForegroundColor Yellow
        Write-Host "  The qm sandbox ov-* tools will return 401 until it is set." -ForegroundColor Yellow
        Write-Host "  Run install.ps1 first, or add the key to $mainEnv and re-run." -ForegroundColor Yellow
    }
    if (-not $ovService) {
        # Distinct from the warning above and worth its own message: the ROOT key
        # is NOT a substitute. OpenViking 0.5.x answers it with 403 on every data
        # API, so a deployment carrying only the root key looks configured and
        # still fails every ov-* call from a sandbox.
        Write-Host "[WARN] OPENVIKING_SERVICE_KEY not found in $mainEnv" -ForegroundColor Yellow
        Write-Host "  The qm sandbox ov-* tools need the SERVICE key; the ROOT key is refused" -ForegroundColor Yellow
        Write-Host "  with 403 by OpenViking 0.5.x. Re-run install.ps1 to mint it." -ForegroundColor Yellow
    }

    # Nine further variables that compose.qm.yaml requires as BARE `${VAR}` (no
    # default), so an unset value substitutes an EMPTY string and fails later as
    # an auth error rather than at bootstrap. Found 2026-10-03 - audit-qm-bootstrap
    # had been suppressing all nine via a by-name "optional" allowlist, so nothing
    # reported them until that checker was corrected. See that script's comment.
    #
    # The self-issuable ones are generated here, exactly like the signing secrets
    # above: they are per-deployment, never typed by a human, and a weak or shared
    # value would be a real weakness (AUTH_TOKEN_SECRET signs sessions).
    $authTokenSecret      = New-SecretHex
    $portalSessionSecret  = New-SecretHex
    $authClientSecret     = New-SecretHex
    # A JWK for signing. The auth broker enforces the exact shape at boot:
    #   "[auth] FATAL: AUTH_SIGNING_JWK must be a P-256 private JSON Web Key
    #    (kty EC, crv P-256, with d)"
    # RSA-2048 was tried first and crash-looped qm-pacgate-auth on that line.
    # So: EC P-256, and `crv` must be present - a plain `privateKey.export({format:'jwk'})`
    # includes it, but assert it anyway so a future node change fails loudly here
    # rather than as a restart loop in the auth container.
    # NOTE on the quoting: this MUST stay a single-line -e argument. An earlier
    # version used a PowerShell here-string (@"..."@) INSIDE the double-quoted
    # argument, which PowerShell does not nest - it failed with "unrecognized
    # token". One line with single-quoted JS strings avoids the problem entirely.
    $jwkJs = "const c=require('node:crypto');const{privateKey}=c.generateKeyPairSync('ec',{namedCurve:'P-256'});const j=privateKey.export({format:'jwk'});if(j.kty!=='EC'||j.crv!=='P-256'||!j.d){console.error('unexpected jwk shape');process.exit(1)}process.stdout.write(JSON.stringify({kty:j.kty,crv:j.crv,x:j.x,y:j.y,d:j.d}));"
    $authSigningJwk = Invoke-WithNativeStderr { (& node -e $jwkJs 2>$null | Out-String).Trim() }
    if (-not $authSigningJwk -or $authSigningJwk -notmatch '"crv":"P-256"') {
        Write-Host "[WARN] could not generate a P-256 AUTH_SIGNING_JWK with node - the qm auth broker will refuse to start" -ForegroundColor Yellow
    }

    # Email transport. Local Mailpit accepts ANY credentials
    # (MP_SMTP_AUTH_ACCEPT_ANY=1, MP_SMTP_AUTH_ALLOW_INSECURE=1) with SMTP_TLS=none,
    # so placeholders are correct for a local bring-up and the mail is captured at
    # http://localhost:8025. For a real deployment these MUST be replaced with the
    # firm's SMTP account - the values are non-empty so nothing silently 401s.
    $smtpUser = if ($env:QM_SMTP_USERNAME) { $env:QM_SMTP_USERNAME } else { 'pacgate-local' }
    $smtpPass = if ($env:QM_SMTP_PASSWORD) { $env:QM_SMTP_PASSWORD } else { 'pacgate-local' }

    # OpenViking scope. The 0.5.x service key is bound to the account/user used when
    # scripts/ov-issue-service-key.ps1 minted it: default / pacgate-service. Sandbox
    # requests carry these values as X-OpenViking-Account/User alongside the service
    # key, so defaults must match that principal rather than the firm/admin identity.
    $ovAccount = if ($env:OPENVIKING_ACCOUNT) { $env:OPENVIKING_ACCOUNT } else { 'default' }
    $ovUser    = if ($env:OPENVIKING_USER)    { $env:OPENVIKING_USER }    else { 'pacgate-service' }

    # Browser-facing public origin for the staff portal (fix 2026-10-19).
    #
    # The compose file derives AUTH_ISSUER, AUTH_REDIRECT_URI, OIDC_ISSUER,
    # OIDC_AUTH_ENDPOINT, PORTAL_PUBLIC_URL and PUBLIC_WEB_URL from
    # QM_PUBLIC_URL. Those were hardcoded to localhost, and because OAuth is a
    # BROWSER redirect, every remote user was sent to their own loopback - the
    # portal could only be signed into while sitting at the AIPC. Deriving it
    # here means each machine is configured for the address staff actually use,
    # instead of every AIPC advertising localhost.
    #
    # Precedence: explicit env override > derived from this machine's hostname.
    # The hostname (not the LAN IP) is preferred because it survives DHCP
    # changes; on the AIPCs both resolve to the same box.
    $qmPublicUrl = $env:QM_PUBLIC_URL
    if ([string]::IsNullOrWhiteSpace($qmPublicUrl)) {
        $qmHost = try { ([System.Net.Dns]::GetHostName()).ToLower() } catch { 'localhost' }
        if ([string]::IsNullOrWhiteSpace($qmHost)) { $qmHost = 'localhost' }
        $qmPublicUrl = "http://${qmHost}:8182"
    }
    $qmPublicUrl = $qmPublicUrl.TrimEnd('/')

    # PUBLIC_API_URL must name the SAME host the browser is served from, because
    # qm's cross-origin guard compares the request's Origin against the single
    # origin derived from QM_PUBLIC_URL (enforced on proxied POSTs). "localhost:8180"
    # on a hostname-served page is a cross-origin call: the browser sends
    # Origin http://<machine>:8182, the server expects exactly that, and the POST is
    # refused - which the UI surfaces as an LLM error, not as an address problem.
    #
    # Only the HOST is shared with QM_PUBLIC_URL. The port stays 8180 (core's API
    # port), because reusing the public front-door port here would point the API
    # calls at the front door itself.
    # Derived from qmPublicUrl when the operator set that explicitly, so a
    # deliberately different public host (a reverse proxy, say) carries over instead
    # of being overwritten with this machine's name.
    $qmPublicUri = $null
    if ([Uri]::TryCreate($qmPublicUrl, [UriKind]::Absolute, [ref]$qmPublicUri) -and $qmPublicUri.Host) {
        $qmHostForEnv = $qmPublicUri.Host
    } else {
        $qmHostForEnv = try { ([System.Net.Dns]::GetHostName()).ToLower() } catch { 'localhost' }
        if ([string]::IsNullOrWhiteSpace($qmHostForEnv)) { $qmHostForEnv = 'localhost' }
    }
    $qmCorePort = if ($env:QM_CORE_PORT) { $env:QM_CORE_PORT } else { '8180' }

    # ADMIN_GRANTS is `email:role`, NOT a bare email. Core's parseAdminGrants
    # splits on the LAST colon and silently DROPS any entry whose role is not
    # exactly `org_admin` - so a bare address parses to [] and, because the
    # postgres store is durable, bootAdminGrantSeed seeds NOTHING. The result is
    # a deployment where the admin can sign in but is not an admin, with no
    # error anywhere: the portal simply derives /admin access from a grant that
    # does not exist. Measured on AIPC2 2026-10-22: admin_grants was empty and
    # the value in .env was the bare address.
    #
    # AUTH_ALLOWED_EMAILS is the opposite - a PLAIN list, no suffix. The two
    # keys look alike and take different formats; keep them visibly different.
    $envContent = @"
ADMIN_GRANTS=${adminEmail}:org_admin
AUTH_ALLOWED_EMAILS=$adminEmail
ANTHROPIC_API_KEY=
MODEL_API_KEY=ollama
CAPABILITY_SECRET=$($secrets.CAPABILITY_SECRET)
CONNECTOR_SECRET_KEY=$($secrets.CONNECTOR_SECRET_KEY)
CORE_SIGNING_SECRET=$($secrets.CORE_SIGNING_SECRET)
PORTAL_IDENTITY_SECRET=$($secrets.PORTAL_IDENTITY_SECRET)
SKILL_SIGNING_SECRET=$($secrets.SKILL_SIGNING_SECRET)
AUTH_TOKEN_SECRET=$authTokenSecret
PORTAL_SESSION_SECRET=$portalSessionSecret
AUTH_CLIENT_SECRET=$authClientSecret
AUTH_SIGNING_JWK=$authSigningJwk
AUTH_EMAIL_FROM=$adminEmail
SMTP_USERNAME=$smtpUser
SMTP_PASSWORD=$smtpPass
OPENVIKING_ACCOUNT=$ovAccount
OPENVIKING_USER=$ovUser
POSTGRES_PASSWORD=$pgPassword
OPENVIKING_ROOT_API_KEY=$ovRoot
OPENVIKING_SERVICE_KEY=$ovService
OPENVIKING_API_KEY=$ovApi
FIRECRAWL_API_KEY=$fcKey
PUBLIC_API_URL=http://${qmHostForEnv}:${qmCorePort}
PACGATE_API_EMAIL=$bridgeEmail
PACGATE_API_PASSWORD=$plainPassword
QM_PUBLIC_URL=$qmPublicUrl
"@

    # BOM-safe write. The previous `Out-File -Encoding utf8` is Windows
    # PowerShell 5.1's BOM-add variant: it prepends EF BB BF, and docker compose
    # interpolates the first key as "\ufeffPACGATE..." - the value silently
    # doesn't resolve and the stack boots with an empty DATABASE_URL password.
    # (BOM traps hit twice already in this workspace's sessions.) UTF8Encoding
    # with $false explicitly means no BOM in BOTH PowerShell 5.1 and 7+.
    [System.IO.File]::WriteAllText((Join-Path (Get-Location) '.env'), $envContent, [System.Text.UTF8Encoding]::new($false))

    # Secure the file
    if ($IsLinux -or $IsMacOS) {
        chmod 600 .env
    }

    Write-Host "[OK] .env created (secrets generated, NOT printed)" -ForegroundColor Green

    # 7. Validate config
    Write-Host "`nValidating qm config..." -ForegroundColor Cyan
    npm exec qm -- check
    if ($LASTEXITCODE -ne 0) {
        Write-Host "ERROR: qm check failed. Review the errors above." -ForegroundColor Red
        exit 1
    }
    Write-Host "[OK] qm check passed" -ForegroundColor Green

    # 8. Build sandbox
    Write-Host "`nBuilding sandbox image..." -ForegroundColor Cyan
    npm exec qm -- sandbox build
    if ($LASTEXITCODE -ne 0) {
        Write-Host "ERROR: qm sandbox build failed." -ForegroundColor Red
        exit 1
    }
    Write-Host "[OK] Sandbox built" -ForegroundColor Green

    # 8-keep. Give the sandbox image an OWNER, or it will be pruned.
    #
    # MEASURED 2026-12-12: the 5.0 GB image vanished between sessions and nothing
    # noticed until a qm tool ran. The cause was not our tooling - no script here
    # prunes - it was that SANDBOX_BACKEND=local destroys its container between
    # turns, leaving the image unreferenced. An unreferenced image is what Docker
    # Desktop's own reclaim, a host cleanup, or a human freeing space collects.
    #
    # A stopped holder container makes it unattractive to `docker image prune -a`.
    # Verified with a positive control: an unreferenced test image was deleted by
    # the same prune that left this one intact. The holder runs nothing; qm still
    # provisions and destroys its own per-scope containers.
    # $PSScriptRoot is <repo>\deploy\client-bundle, so the repo root is two up.
    $keeper = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'scripts/ensure-qm-sandbox.ps1'
    if (Test-Path -LiteralPath $keeper) {
        & $keeper -StagedDir $QmDir
        if ($LASTEXITCODE -ne 0) {
            # Not fatal: the stack works until a prune removes the image, and this
            # install is otherwise complete. Say so loudly rather than aborting.
            Write-Host "[WARN] could not establish the sandbox image holder; a prune may remove the image." -ForegroundColor Yellow
            Write-Host "       Re-run: $keeper" -ForegroundColor DarkGray
        }
    }

    # 8a-1. The docker CLI the core shells (plan 025: the local sandbox backend
    # runs the docker CLI INSIDE the core container via a socket mount; the
    # Alpine core ships no client). compose.qm.yaml mounts
    # ./patch/docker-cli/docker from the deployment directory, but a 43 MB
    # binary is deliberately not in git (plan 025 follow-up 3 chose vendor-or-
    # fetch; fetch is what keeps the repo clone small). Fetch the official
    # static client when the staged copy is absent, verify its SHA-256, and
    # install just the client binary. dockerd/runc are NOT installed here - the
    # core must never run a daemon.
    Ensure-QmDockerCli -QmDir $QmDir

    # 8a-2. The LOCAL sandbox backend's exec-daemon wrapper image
    # (plan 025, live E2E 2026-10-05). SANDBOX_BACKEND=local reads
    # LOCAL_SANDBOX_IMAGE: the published pacgate-sandboxes image only carries the
    # TOOLING (its CMD is an idle sleep loop) while the local backend requires an
    # exec daemon (microvm-agent on :8080).
    #
    # PULL FIRST, BUILD AS FALLBACK. This image used to exist only as a
    # machine-local tag, which is why the sandbox lane was the one thing a fresh
    # AIPC could not get from the registry. `build-ghcr.yml` now publishes it, so
    # the installer pulls the release tag and only compiles when the pull fails
    # (air-gapped machine, or a release that did not publish it).
    $sandboxImage = Get-QmSandboxImage -ComposePath (Join-Path $QmDir 'compose.qm.yaml')
    Write-Host "`nResolving the sandbox exec-daemon wrapper ($sandboxImage)..." -ForegroundColor Cyan
    Invoke-WithNativeStderr { docker pull $sandboxImage | Out-Null } | Out-Null
    if ($LASTEXITCODE -eq 0) {
        Write-Host "[OK] Wrapper image pulled from GHCR" -ForegroundColor Green
    }
    elseif (Test-Path 'sandbox-local\Dockerfile') {
        Write-Host "[WARN] Pull failed - building the wrapper locally from the tracked qm deployment." -ForegroundColor Yellow
        docker buildx build --platform linux/amd64 --provenance=false --load `
            -f sandbox-local/Dockerfile -t $sandboxImage .
        if ($LASTEXITCODE -ne 0) {
            Write-Host "ERROR: sandbox-local wrapper build failed - the SANDBOX_BACKEND=local lane will not boot." -ForegroundColor Red
            exit 1
        }
        Write-Host "[OK] Wrapper image built locally" -ForegroundColor Green
    }
    else {
        Write-Host "[WARN] Wrapper image unavailable (pull failed, no sandbox-local\Dockerfile staged)." -ForegroundColor Yellow
        Write-Host "       The sandbox lane will fail preflight until this image exists." -ForegroundColor Yellow
    }

    # 8b. Ensure the Pacgate bridge account exists in pacgate-api.
    #
    # WHY THIS EXISTS (plan 025, found live 2026-10-04/05): with open
    # registration closed (0.1.22), nothing mints the bridge account on a fresh
    # DB - the first sandbox tool call then 401s with "invalid email or
    # password" even though qm's .env carries valid-shaped credentials.
    #
    # Method note (fixed 2026-10-05 after live re-run): earlier this step
    # GET-listed /api/auth/users to check existence - but that route is
    # POST-only (405 on GET; there is NO user-list route in the API), so the
    # existence check always failed silently and duplicate creation 500ed on
    # the users_tenant_id_email_key constraint. The correct idempotent probe
    # is the BRIDGE'S OWN LOGIN: 200 proves the account exists AND that the
    # password matches what this script writes into qm's .env; any failure →
    # attempt creation once and report honestly.
    #
    # EXTRACTED INTO A FUNCTION 2026-10-19. This block used to sit AFTER the
    # "`.env` already exists → return" branch, so it only ever ran on a FIRST
    # install. On a re-run - and on any install where `.env` had been created by
    # an earlier failed attempt - the script returned before reaching it, leaving
    # the bridge unminted. Measured: a fresh install whose first setup-qm run had
    # died before creating `.env`, then succeeded on the second run, ended with a
    # qm .env full of valid-shaped credentials for an account that did not exist.
    # Both paths now call this, because "the bridge account must exist" is true
    # regardless of whether `.env` was just created.
    Ensure-BridgeAccount

    # 9. Next steps
    Write-Host "`n=== QM Bootstrap Complete ===" -ForegroundColor Green
    Write-Host "`nNext steps:" -ForegroundColor Cyan
    Write-Host "  1. Verify the Pacgate bridge account exists in pacgate-api:" -ForegroundColor White
    Write-Host "     curl $PacgateApiUrl/api/auth/login -d '{`"email`":`"$bridgeEmail`",`"password`":`"...`"}'" -ForegroundColor Gray
    Write-Host "  2. Start qm:" -ForegroundColor White
    Write-Host "     npm exec qm -- up" -ForegroundColor Gray
    Write-Host "  3. Open: $(Get-PortalUrl)" -ForegroundColor White
    Write-Host "     (8182 is core's public front door in 0.1.18+ - sign in there." -ForegroundColor Gray
    Write-Host "      8180 is core's API port and is not the browser entry point.)" -ForegroundColor Gray
    Write-Host "  4. Sign in with: $adminEmail" -ForegroundColor White
    Write-Host "     Sign-in is a PASSWORD form in 0.1.18+; email delivery is off unless" -ForegroundColor Gray
    Write-Host "     AUTH_EMAIL_TRANSPORT is configured. Use the SAME host shown in step 3" -ForegroundColor Gray
    Write-Host "     - any other host is refused with 403 cross-origin." -ForegroundColor Gray

}
finally {
    Pop-Location
}
