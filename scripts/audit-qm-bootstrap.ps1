# Does setup-qm.ps1 generate every variable that qm actually requires?
#
# Read-only. Names only, no values.
#
# The bootstrap script writes a .env from a fixed here-string. If a variable that
# qm.config.jsonc or compose.qm.yaml requires is absent from that here-string, the
# client deployment is missing a secret - and compose substitutes an EMPTY string
# for an unset ${VAR}, so the failure surfaces later as an auth error or an empty
# password rather than as a missing-config error at bootstrap time.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

$passed = 0
$failed = 0
function Assert-True {
    param([bool]$Cond, [string]$Label, [string]$Detail = '')
    if ($Cond) { Write-Host ("  [PASS] {0}" -f $Label) -ForegroundColor Green; $script:passed++ }
    else {
        Write-Host ("  [FAIL] {0}" -f $Label) -ForegroundColor Red
        if ($Detail) { Write-Host ("         {0}" -f $Detail) -ForegroundColor Gray }
        $script:failed++
    }
}

# 1. What does setup-qm.ps1 WRITE into .env?
$setup = Get-Content 'deploy/client-bundle/setup-qm.ps1' -Raw
$hereBlock = [regex]::Match($setup, '(?s)\$envContent\s*=\s*@"(.*?)"@').Groups[1].Value
$generated = @([regex]::Matches($hereBlock, '(?m)^([A-Z][A-Z0-9_]*)=', 'Multiline') | ForEach-Object { $_.Groups[1].Value })
# The regex above needs Multiline; do it explicitly.
$generated = @($hereBlock -split "`r?`n" | ForEach-Object {
        $m = [regex]::Match($_, '^([A-Z][A-Z0-9_]*)=')
        if ($m.Success) { $m.Groups[1].Value }
    } | Select-Object -Unique)

Write-Output '=== 1. Variables setup-qm.ps1 writes into .env ==='
$generated | ForEach-Object { "  $_" }
Write-Output ("  total: {0}" -f $generated.Count)
Write-Output ''

# 2. What does the deployment REQUIRE?
#    (a) ${VAR} interpolations in compose.qm.yaml and qm.config.jsonc
#
# COMMENT LINES ARE STRIPPED FIRST. The first version scanned raw text and
# reported a required variable named 'VAR' - which came from the documentation
# line `# via ${VAR}; never hardcode them here.` A check that reports a comment as
# a missing requirement is a check people stop reading, so comments and blank
# lines are removed before scanning.
$required = [System.Collections.Generic.HashSet[string]]::new()
function Get-CodeText {
    param([string]$Path)
    $out = @()
    foreach ($line in (Get-Content -LiteralPath $Path)) {
        $trim = $line.TrimStart()
        if ($trim.StartsWith('#') -or $trim.StartsWith('//') -or $trim -eq '') { continue }
        $out += $line
    }
    return ($out -join "`n")
}

$composeCode = Get-CodeText 'deploy/qm-pacgate/compose.qm.yaml'
$cfgCode = Get-CodeText 'deploy/qm-pacgate/qm.config.jsonc'

foreach ($raw in @($composeCode, $cfgCode)) {
    foreach ($m in [regex]::Matches($raw, '\$\{([A-Z][A-Z0-9_]*)\}')) { [void]$required.Add($m.Groups[1].Value) }
    foreach ($m in [regex]::Matches($raw, '\$\{([A-Z][A-Z0-9_]*):-')) { [void]$required.Add($m.Groups[1].Value) }
}
# (b) sandbox secretEnv entries in qm.config.jsonc - these are JSON strings, not
#     ${} interpolations, so they need their own extraction.
$cfg = Get-Content 'deploy/qm-pacgate/qm.config.jsonc' -Raw
$secMatch = [regex]::Match($cfg, '"secretEnv"\s*:\s*\[(.*?)\]')
if ($secMatch.Success) {
    foreach ($m in [regex]::Matches($secMatch.Groups[1].Value, '"([A-Z][A-Z0-9_]*)"')) { [void]$required.Add($m.Groups[1].Value) }
}

# Optional vars (those with a :- default, or documented optional) do not need a value.
$optional = [System.Collections.Generic.HashSet[string]]::new()
$allRaw = $composeCode + $cfgCode
foreach ($m in [regex]::Matches($allRaw, '\$\{([A-Z][A-Z0-9_]*):-')) { [void]$optional.Add($m.Groups[1].Value) }
foreach ($o in @('ANTHROPIC_API_KEY', 'OPENROUTER_API_KEY', 'PACGATE_API_TOKEN')) { [void]$optional.Add($o) }
# CORRECTED 2026-10-03. This block used to hardcode NINE variables as optional:
#
#   SMTP_USERNAME SMTP_PASSWORD AUTH_EMAIL_FROM AUTH_SIGNING_JWK AUTH_CLIENT_SECRET
#   AUTH_TOKEN_SECRET PORTAL_SESSION_SECRET OPENVIKING_ACCOUNT OPENVIKING_USER
#
# which made them invisible to `$missing` and let this script report
# "the generated .env is complete - missing: 0" while all nine were in fact
# absent from the .env that setup-qm.ps1 generates. That is a check that cannot
# fail: it reported coverage while suppressing real requirements.
#
# The justification given was "the service is not enabled locally" / "compose
# gives them a literal default". Both are false for these nine - each appears in
# compose.qm.yaml as a BARE `${VAR}` with no default, so compose substitutes an
# EMPTY string. QM-BRINGUP-AUDIT-2026-09-21.md separately records that email
# transport is MANDATORY.
#
# The rule now: a variable is optional ONLY if compose gives it a default via
# `${VAR:-...}` (derived above) or it is a known third-party key. Never by name
# allowlist - an allowlist encodes the assumption it is meant to test.
#
# These nine are now correctly REPORTED. They are still genuinely OPEN WORK: the
# right long-term fix is for setup-qm.ps1 to generate the self-issuable ones
# (the AUTH_*/PORTAL_* secrets) and prompt for the operator's SMTP values, so the
# reported gap closes at the source rather than at the checker.

Write-Output '=== 2. Variables the deployment requires but setup-qm.ps1 does NOT write ==='
$missing = @($required | Where-Object { $generated -notcontains $_ -and $optional -notcontains $_ } | Sort-Object)
if ($missing.Count -eq 0) {
    Write-Host '  (none) - the generated .env is complete' -ForegroundColor Green
}
else {
    foreach ($v in $missing) {
        # Say why it matters, where we can tell.
        $why = switch ($v) {
            'POSTGRES_PASSWORD' { 'qm Postgres password; compose substitutes an EMPTY string if unset' }
            'OPENVIKING_ROOT_API_KEY' { 'admin/tenant API only - OpenViking 0.5.x refuses it on data APIs with 403' }
            'OPENVIKING_SERVICE_KEY' { 'sandbox ov-* tools: /mcp data access requires the SERVICE key, not ROOT' }
            'OPENVIKING_API_KEY' { 'sandbox OpenViking access' }
            'AUTH_ALLOWED_EMAILS' { 'auth/portal allow-list - without it, who may sign in is undefined' }
            'FIRECRAWL_API_KEY' { 'firecrawl-qm sandbox tool' }
            'SKILL_SIGNING_SECRET' { 'signing key (present in the here-string, check parsing)' }
            default { '' }
        }
        Assert-True $false "missing required variable: $v" $why
    }
}
Write-Output ("  missing: {0}" -f $missing.Count)
Write-Output ''

# 3. Does setup-qm.ps1 actually stage the qm-pacgate deployment?
#
# Checked by BEHAVIOUR, not by a literal string. The first version looked for
# `Copy-Item` on the same line as 'qm-pacgate', which reported "NO" both before
# the fix (correctly) and after it (incorrectly) - the implementation copies via
# a resolved source path, so the words never appear together. A check that goes
# wrong in both directions is worse than none, so this now asserts the three
# things staging actually requires.
Write-Output '=== 3. Does setup-qm.ps1 stage the qm-pacgate deployment? ==='
$setupText = Get-Content 'deploy/client-bundle/setup-qm.ps1' -Raw

$resolvesSource = $setupText -match 'QmSourceDir' -and $setupText -match 'deploy/qm-pacgate'
$doesCopy = $setupText -match 'Copy-Item'
$excludesEnv = $setupText -match "exclude\s*=\s*@\([^)]*'\.env'"
$refusesMissing = $setupText -match 'qm deployment source not found'

Assert-True $resolvesSource 'resolves the tracked source (deploy/qm-pacgate)'
Assert-True $doesCopy 'contains a Copy-Item that stages it'
Assert-True $excludesEnv 'excludes .env, so a re-run cannot destroy generated secrets'
Assert-True $refusesMissing 'fails loudly when the source is absent'
$existingEnvRead = $setupText.IndexOf('$existingEnvValues = @{}')
$firstAdminPrompt = $setupText.IndexOf('Read-Host "Enter the administrator')
Assert-True ($existingEnvRead -ge 0 -and $firstAdminPrompt -gt $existingEnvRead) `
    'setup-qm.ps1 reads a preserved .env before first-install prompts' `
    'A re-run with valid .env must be headless; prompting first makes the documented restage path unusable.'
Assert-True (
    $setupText -match '\$existingAdmin' -and
    $setupText -match '\$existingBridgeEmail' -and
    $setupText -match '\$existingBridgePassword'
) 'setup-qm.ps1 reuses existing admin and bridge values on re-run' `
    'Re-staging must preserve the identity and password already bound to the running data.'
Assert-True (
    $setupText -match '\$qmFirecrawlKey' -and
    $setupText -match '\$qmFirecrawlKey -ne \$fcRepairKey'
) 'setup-qm.ps1 reconciles a stale QM Firecrawl key with the main bundle' `
    'A key rotation that only changes the main .env leaves the QM sandbox on the rejected old credential.'
Assert-True (
    $setupText -match 'PathType Leaf' -and
    $setupText -match 'dockerCliReady' -and
    $setupText -match 'Length -ge 10MB' -and
    $setupText -match 'Remove-Item -LiteralPath \$dockerCliPath -Recurse -Force'
) 'setup-qm.ps1 replaces an empty docker CLI bind directory with the staged binary' `
    'Docker creates a directory for a missing bind source, so Test-Path alone falsely declares the CLI installed and qm sandbox calls fail at runtime.'
$dockerCliCalls = @([regex]::Matches($setupText, 'Ensure-QmDockerCli -QmDir \$QmDir'))
Assert-True ($dockerCliCalls.Count -ge 2) `
    'setup-qm.ps1 repairs the docker CLI on first install and re-run' `
    'A re-run with an existing .env must not return before rebuilding a missing generated docker CLI.'

$composeSandbox = [regex]::Match(
    (Get-Content 'deploy/qm-pacgate/compose.qm.yaml' -Raw),
    'LOCAL_SANDBOX_IMAGE:\s*\$\{LOCAL_SANDBOX_IMAGE:-(?<image>[^}]+)\}'
)
Assert-True $composeSandbox.Success `
    'qm compose declares the release-pinned sandbox wrapper image' `
    'setup-qm.ps1 needs this default to resolve the same artifact that qm will run.'
Assert-True (
    $setupText -match 'Get-QmSandboxImage' -and
    $setupText -match 'Get-QmSandboxImage -ComposePath' -and
    $setupText -notmatch 'qm-pacgate-sandbox-local:\d+\.\d+\.\d+'
) 'setup-qm.ps1 derives the sandbox wrapper pin from staged compose' `
    'A released image literal in setup-qm.ps1 drifts independently of compose and can install an older wrapper on a fresh AIPC.'

if ($resolvesSource -and $doesCopy -and $excludesEnv -and $refusesMissing) {
    Write-Host '  the header claim ("Copies qm-pacgate/ to the target directory") is now true' -ForegroundColor Green
}
Write-Output ''

# ---------------------------------------------------------------------------
# 3b. Can the qm sandbox actually provision?
#
# This section exists because the sandbox was dead for MONTHS and nothing said
# so. The failure mode is invisible from outside: core logs one swallowed line
# and carries on serving, so the qm stack looks healthy with `core` and `pg` up
# while every exec tool behind it is unavailable. `docker ps -a` showed a single
# `qm-sbx-sandbox-*` container that had exited 255 four days earlier.
#
# The launcher's preflight (local-sandbox.ts) requires THREE things before it
# will provision, and all three are cheap to assert statically:
#   a) SANDBOX_BACKEND=local, or qm is pointed at a hosted backend and none of
#      this applies;
#   b) net.ipv4.ip_forward=0 in core. With the local backend, core JOINS the
#      sandbox's private network, putting it on two networks at once. Forwarding
#      would make core a router between the sandbox and `qm-pacgate`, so
#      untrusted sandbox code could reach pg;
#   c) the sandbox image the config pins exists.
#
# (b) is the one that was missing, and it must live in compose: /proc/sys is
# read-only inside the container and `docker exec sysctl -w` does not survive a
# recreate. Asserting it here means a future edit that drops the `sysctls:` block
# fails this gate instead of silently disabling every sandbox tool.
Write-Output '=== 3b. Can the qm sandbox provision? ==='
$qmComposeText = Get-Content 'deploy/qm-pacgate/compose.qm.yaml' -Raw
$coreSysctlBlock = [regex]::Match($qmComposeText, '(?ms)^  core:\s*$(.*?)(?=^  [a-z][a-z0-9-]*:\s*$)')
$coreText = if ($coreSysctlBlock.Success) { $coreSysctlBlock.Groups[1].Value } else { '' }

$sandboxLocal = $coreText -match 'SANDBOX_BACKEND:\s*local'
Assert-True ($coreText -ne '') 'compose.qm.yaml declares a core service this check can read'

if ($sandboxLocal) {
    $setsForwarding = ($coreText -match 'sysctls:') -and
        ($coreText -match '(?m)^\s+net\.ipv4\.ip_forward:\s*["'']?0["'']?\s*$')
    Assert-True $setsForwarding 'core pins net.ipv4.ip_forward=0 so the sandbox may provision' `
        ('SANDBOX_BACKEND is local, but the core service has no net.ipv4.ip_forward=0 sysctl. The sandbox ' +
         'launcher refuses to provision without it and the error is swallowed, so the qm stack looks ' +
         'healthy while every exec tool is unavailable. /proc/sys is read-only in the container, so this ' +
         'MUST be a compose sysctl.')

    # The image the launcher boots. Machine-local tag, built from sandbox-local/.
    $sandboxImage = [regex]::Match($coreText, 'LOCAL_SANDBOX_IMAGE:\s*\$\{[^}]*:-([^}]+)\}')
    if ($sandboxImage.Success) {
        $imgTag = $sandboxImage.Groups[1].Value.Trim()
        $hasCtx = Test-Path 'deploy/qm-pacgate/sandbox-local/Dockerfile'
        Assert-True $hasCtx "the sandbox image ($imgTag) has a build context in this repo" `
            'deploy/qm-pacgate/sandbox-local/Dockerfile is missing, so the image cannot be rebuilt'

        # THE IMAGE MUST ALSO EXIST. A build context proves the image CAN be built;
        # it says nothing about whether it IS. Measured 2026-11-29: the context was
        # present, the image had been removed (docker prune, or an earlier session
        # that deleted it), and nothing noticed. Core logged the failure only when a
        # turn happened to ask for a sandbox:
        #
        #   [sandbox] resource <uuid> failed: local sandbox image
        #   qm-pacgate-sandbox-local:latest not found - run `npm run sandbox:local:build`
        #
        # Because provisioning is lazy, a stack with no sandbox image looks perfectly
        # healthy until the first exec tool is used, and then every qm agent turn that
        # touches Pacgate fails. This is the same "silently unavailable capability"
        # shape as 3b, one layer further out: 3b asks whether the sandbox MAY start,
        # this asks whether it still CAN.
        #
        # Docker's own `image inspect` is the authority, so this works whichever
        # engine the host uses.
        $imgState = & docker image inspect --format '{{.Id}}' $imgTag 2>&1
        $imgExists = ($LASTEXITCODE -eq 0) -and ($imgState -match '^sha256:')
        Assert-True $imgExists "the sandbox image ($imgTag) is present on this machine" `
            ("'$imgTag' is not in the local image store. SANDBOX_BACKEND=local hard-fails " +
             'preflight without it, so every qm tool that runs inside a sandbox will fail. ' +
             'Rebuild it: cd deploy/client-bundle/qm-pacgate; docker buildx build ' +
             "--platform linux/amd64 --provenance=false --load -t $imgTag sandbox-local")
    }
}
else {
    Write-Host '  [skip] SANDBOX_BACKEND is not local - the ip_forward rule does not apply' -ForegroundColor DarkGray
}
Write-Output ''

# ---------------------------------------------------------------------------
# 3c. Do the sandbox's own tools receive credentials?
#
# Provisioning succeeding is not the same as the tools inside working. Those are
# two separate wiring problems and the second was broken while the first passed:
# the sandbox comes up, `pacgate-qm` is on PATH, and every call fails with
# "PACGATE_API_URL is required" because nothing ever put the variable in the
# container.
#
# WHY IT REGRESSED. The retired 0.1.4 patch (patch/local-sandbox.ts) forwarded
# each FLY_RESIDENT_ENV_* from core's own environment into `docker run` with -e.
# Upstream 0.1.18 made that patch unnecessary - QM_CORE_CONTAINER replaced it -
# and it was deleted along with the `sandbox` config block. Upstream 0.1.18 does
# NOT read FLY_RESIDENT_ENV_*, and the docker run it builds passes no -e at all:
#   "run","-d","--name",... ,"--cap-drop=CAP_NET_RAW",... ,chosen ?? image
# So the compose variables below are inert, and a sandbox gets no credentials.
#
# This asserts the two things that ARE statically knowable: the credential
# variables still exist in compose (removing them removes the only record of
# what the sandbox needs), and the OpenViking one carries the SERVICE key.
#
# The ROOT key is NOT a substitute. OpenViking 0.5.x answers it with HTTP 403 on
# every data API ("ROOT API keys cannot access tenant-scoped data APIs in
# api_key mode"). Measured 2026-11-29 from both core and a sandbox: ROOT -> 403,
# OPENVIKING_SERVICE_KEY -> 200. Feeding ROOT here made every ov-* sandbox call
# fail while deer-flow's recall lane - which already sends the service key -
# kept working, so one healthy lane hid the broken one.
Write-Output '=== 3c. Do the sandbox tools receive credentials? ==='
$sandboxVars = @(
    'FLY_RESIDENT_ENV_PACGATE_API_URL',
    'FLY_RESIDENT_ENV_PACGATE_API_EMAIL',
    'FLY_RESIDENT_ENV_PACGATE_API_PASSWORD',
    'FLY_RESIDENT_ENV_OPENVIKING_URL',
    'FLY_RESIDENT_ENV_OPENVIKING_ROOT_API_KEY',
    'FLY_RESIDENT_ENV_FIRECRAWL_API_KEY'
)
foreach ($v in $sandboxVars) {
    Assert-True ($qmComposeText -match [regex]::Escape($v)) "compose still declares $v" `
        'The sandbox tools read these names. Deleting one removes the only record of what a sandbox needs.'
}

# Declaring the variables is NOT enough: upstream 0.1.18 reads none of them, and its
# `docker run` passes no -e flags. A reader must be mounted or the values never reach the
# container. This is the half that was missing and made the whole lane dead.
$patchMount = $qmComposeText -match '\./patch/local-sandbox\.ts:/app/src/sandbox/local-sandbox\.ts'
Assert-True $patchMount 'compose mounts patch/local-sandbox.ts over the upstream sandbox module' `
    ('Upstream 0.1.18 has NO reader for FLY_RESIDENT_ENV_* and its docker run passes no -e. ' +
     'Without this mount a sandbox is created with no credentials and every pacgate-qm call ' +
     'fails "PACGATE_API_URL is required" while the stack looks healthy.')

$patchFile = 'deploy/qm-pacgate/patch/local-sandbox.ts'
Assert-True (Test-Path $patchFile) 'the sandbox credential patch exists' `
    'The mount above points at a file that must exist, or Docker creates an empty directory in its place.'
if (Test-Path $patchFile) {
    $patchText = Get-Content $patchFile -Raw
    Assert-True ($patchText -match 'FLY_RESIDENT_ENV_') 'the patch reads FLY_RESIDENT_ENV_* from the core environment' `
        ('The patch must forward the prefix into the sandbox handle. If this block is lost - e.g. ' +
         'by regenerating the file from a newer core image without re-applying it - the lane goes dead again silently.')
    Assert-True ($patchText -match 'provOpts\?\.env') 'the patch still honours a turn-supplied env over the deployment default'
}

$ovSandboxKey = [regex]::Match($qmComposeText, '(?m)^\s+FLY_RESIDENT_ENV_OPENVIKING_ROOT_API_KEY:\s*(.+)$')
Assert-True $ovSandboxKey.Success 'the sandbox OpenViking key line is present and readable'
if ($ovSandboxKey.Success) {
    $ovKeySrc = $ovSandboxKey.Groups[1].Value.Trim()
    Assert-True ($ovKeySrc -match 'OPENVIKING_SERVICE_KEY') `
        ('the sandbox OpenViking key resolves to OPENVIKING_SERVICE_KEY, not the ROOT key ' +
         "(found: $ovKeySrc)") `
        ('OpenViking 0.5.x refuses ROOT keys on data APIs with 403. A deployment with only the root key ' +
         'looks configured and fails every ov-* call from a sandbox.')
}

# The SERVICE key must actually reach the qm .env, or compose substitutes "".
$setupQmText = Get-Content 'deploy/client-bundle/setup-qm.ps1' -Raw
Assert-True ($setupQmText -match '(?m)^\s*OPENVIKING_SERVICE_KEY=\$ovService') `
    'setup-qm.ps1 writes OPENVIKING_SERVICE_KEY into the qm .env' `
    'compose substitutes an empty string for an unset ${VAR}, so the key above would silently be blank.'
Assert-True ($setupQmText -match "\`$ovAccount\s*=\s*if.*?else\s*\{\s*'default'\s*\}") `
    'setup-qm.ps1 defaults OPENVIKING_ACCOUNT to the issued service-key account' `
    'The Pacgate service key is issued for account default. A different account value is refused or scopes sandbox calls incorrectly.'
Assert-True ($setupQmText -match "\`$ovUser\s*=\s*if.*?else\s*\{\s*'pacgate-service'\s*\}") `
    'setup-qm.ps1 defaults OPENVIKING_USER to the issued service-key user' `
    'The Pacgate service key belongs to user pacgate-service, not the staff admin email.'
Assert-True ($setupQmText -match 'qmPublicUrl\s*=\s*"http://\$\{qmHost\}:8182"') `
    'setup-qm.ps1 defaults QM_PUBLIC_URL to the 0.1.20 public port 8182' `
    'Port 8181 belonged to the removed portal container; the integrated front door is core :8000 -> host :8182.'

# 3d. The sandbox VIEWER must not pollute the installer's container count.
#
# A sandbox carries no compose label, so `docker compose ps` can never show one and
# an operator reading this stack sees only core + pg - reported as "the sandbox is
# missing" on 2026-11-29 while a sandbox was running. `sandbox-view` makes them
# visible without putting untrusted code on the qm network.
#
# It must stay OUT of the `qm-pacgate-` name prefix, because install.ps1 derives the
# expected container count by filtering that name; a viewer inside the prefix would
# inflate the count and mask a core or pg that failed to start. The name
# `qm-pacgate-sandbox-view` was tried first and did exactly that.
Write-Output '=== 3d. Sandbox visibility without widening the trust boundary ==='
Assert-True ($qmComposeText -match '(?m)^\s+sandbox-view:') `
    'compose declares a sandbox-view service' `
    'Without it, a running sandbox is invisible in `docker compose ps` and reads as a missing service.'
$viewBlock = [regex]::Match($qmComposeText, '(?ms)^\s+sandbox-view:(.*?)(?=^\s{2}[a-z][a-z0-9-]*:\s*$)')
Assert-True $viewBlock.Success 'the sandbox-view block is readable'
if ($viewBlock.Success) {
    $vb = $viewBlock.Groups[1].Value
    Assert-True ($vb -notmatch 'container_name:\s*qm-pacgate-') `
        'the viewer is NOT named into the qm-pacgate- prefix' `
        ('install.ps1 counts `docker ps --filter name=qm-pacgate-` to decide whether qm is up. ' +
         'A viewer inside that prefix inflates the count and can mask a dead core or pg.')
    Assert-True ($vb -match '--filter\s+label=qm\.sandbox=1') `
        'the viewer lists sandboxes by the qm.sandbox=1 label' `
        'The label is the ONLY membership test - the name and the compose project both exclude a sandbox.'
    Assert-True ($vb -match 'profiles:') `
        'the viewer is profile-gated, so a default `up` does not add it' `
        'It is a convenience view, not part of the qm runtime contract.'
}

# The installer DERIVES its expected container count from this compose file, and
# for a while that count included profile-gated services. Measured 2026-11-30: it
# derived 3 while 2 containers were up, so a healthy machine printed
# "NOT running (2 of 3 containers up)" and "[OK] qm is already running" could
# never print. The prefix check above could not catch it - the viewer stayed out
# of the `qm-pacgate-` name prefix, which is what that check asserts; the count
# was inflated by the profile rule, not the name.
#
# So assert the COUNT itself, by running the installer's own block rather than
# reimplementing it: a test that paraphrases the code under test agrees with its
# own bugs.
$installerText = Get-Content (Join-Path (Split-Path -Parent $PSScriptRoot) 'deploy/client-bundle/install.ps1') -Raw
$countBlock = [regex]::Match($installerText, '(?s)\$qmComposeForCount = Join-Path \$qmDir .compose\.qm\.yaml.*?\} else \{ 0 \}')
Assert-True $countBlock.Success 'the installer''s expected-count block is extractable' `
    'If the block is renamed this check silently stops covering it, so the extraction itself is asserted.'
if ($countBlock.Success) {
    $qmDir = Join-Path (Split-Path -Parent $PSScriptRoot) 'deploy/qm-pacgate'
    # The block ASSIGNS $qmExpected, so read the variable afterwards rather than
    # the expression's return value (which is the `if` result, not the count).
    $qmExpected = -1
    try { Invoke-Expression $countBlock.Value } catch { $qmExpected = -1 }
    Assert-True ($qmExpected -eq 2) `
        "the derived expected count is 2 (services a default 'up' starts), got $qmExpected" `
        ('Counting a profile-gated service makes a healthy machine report NOT running. ' +
         'Current services that start by default: core, pg.')
}
Write-Output '=== 3e. qm front door is patched and mounted ==='
# 3e: the mounted web-ui patch must exist and the compose must mount it, or the
# qm front door is unreachable from a plain-HTTP browser.
#
# WHY THIS IS ASSERTED STATICALLY. The runtime check lives in test-qm-currentness.ps1
# because it needs a running stack and a credential. This gate only proves the
# mounts and files are wired, so a dropped patch file fails the audit instead of
# resurfacing as an inscrutable blank white page in front of the client.
$webIndexMount = $qmComposeText -match '\./patch/web-index\.html:/app/plugins/web-ui/dist-web/index\.html'
Assert-True $webIndexMount 'compose mounts patch/web-index.html into the web UI bundle' `
    'Without it the browser boots qm with no secure-context shim and the app dies with crypto-randomUUID-not-a-function on any plain-HTTP origin.'
$shimMount = $qmComposeText -match '\./patch/qm-secure-context-shim\.js:/app/plugins/web-ui/dist-web/assets/qm-secure-context-shim\.js:ro'
Assert-True $shimMount 'compose mounts patch/qm-secure-context-shim.js into the web UI bundle' `
    'The mount must target assets/ so the script tag in web-index.html resolves; anything else and the page 404s the shim and stays broken.'
$authMount = $qmComposeText -match '\./patch/auth-server\.ts:/app/plugins/auth/src/server\.ts:ro'
Assert-True $authMount 'compose mounts patch/auth-server.ts over the broker' `
    'Without it the broker pages carry referrer-policy no-referrer, the browser sends Origin null, and every sign-in POST is refused as cross-origin.'
$portalMount = $qmComposeText -match '\./patch/portal-index\.ts:/app/plugins/portal/src/index\.ts:ro'
Assert-True $portalMount 'compose mounts patch/portal-index.ts over the portal shell' `
    'Without it the response header reverts to no-referrer and the portal refuses the same-origin sign-in POST.'
foreach ($f in @('web-index.html','qm-secure-context-shim.js','auth-server.ts','auth-pages.ts','portal-index.ts')) {
    $p3 = Join-Path 'deploy/qm-pacgate/patch' $f
    Assert-True (Test-Path $p3) "patch file $f exists" `
        'The mount points at a file that must exist, or Docker creates an empty directory in its place.'
}
$shimText = Get-Content (Join-Path 'deploy/qm-pacgate/patch' 'qm-secure-context-shim.js') -Raw
Assert-True ($shimText -match 'randomUUID') 'the shim defines crypto.randomUUID' `
    'Removing the shim defeats the purpose of mounting it.'
$webIndexText = Get-Content (Join-Path 'deploy/qm-pacgate/patch' 'web-index.html') -Raw
Assert-True ($webIndexText -match '/assets/qm-secure-context-shim\.js') 'web-index.html loads the shim' `
    'The shim file alone does nothing; index.html must reference it before the module bundle.'
Write-Output ''
# 4. Host-port coupling: does the main stack still publish what qm expects?
#
# R1 in deploy/qm-pacgate/INTEGRATION-MAP.md. qm does NOT join the client-bundle
# network - it is a separate compose stack that reaches the main stack only over
# published HOST ports, hardcoded in qm.config.jsonc. Nothing checked that those
# two files agreed.
#
# The failure is silent and confusing: change nginx's published port and qm's
# sandbox tools keep starting, keep accepting work, and fail with a connection
# error that points at qm rather than at the port change.
#
# This is not hypothetical for the dev box: it publishes nginx on 8081 while qm
# hardcodes 8089. See the -Live note below for why this check does not flag it.
Write-Output '=== 4. Host-port coupling (qm.config.jsonc vs compose.prod.yaml) ==='

$prodCode = Get-CodeText 'deploy/client-bundle/compose.prod.yaml'

# Host ports the main stack PUBLISHES: "- "<host>:<container>"" under ports:.
# Anchored on the mapping form so an env-var default or a containerPort alone
# does not register as a published port.
$published = @{}
foreach ($m in [regex]::Matches($prodCode, '(?m)^\s*-\s*"(?<host>\d+):(?<cont>\d+)"\s*$')) {
    $published[$m.Groups['host'].Value] = $m.Groups['cont'].Value
}

# Host ports qm REACHES the main stack on, from host.docker.internal:<port>.
#
# Scanned across BOTH deployment surfaces, not just the config. In 0.1.18 the `sandbox`
# config block was retired, so the sandbox tool environment moved to compose's
# FLY_RESIDENT_ENV_* variables. Reading only qm.config.jsonc then reports the coupling as
# "removed" when it merely moved - which is what this gate did the moment the pin moved to
# 0.1.18. Either surface is a legitimate home; the assertion is that the coupling EXISTS,
# not where it is written.
$qmReaches = @()
foreach ($m in [regex]::Matches($allRaw, 'host\.docker\.internal:(?<p>\d+)')) {
    $qmReaches += $m.Groups['p'].Value
}
$qmReaches = @($qmReaches | Select-Object -Unique | Sort-Object)

Write-Host ("  main stack publishes : {0}" -f (($published.Keys | Sort-Object) -join ', '))
Write-Host ("  qm reaches host on   : {0}" -f ($qmReaches -join ', '))
Write-Output ''

# Every port qm reaches must be one the main stack publishes, EXCEPT Ollama.
#
# Ollama is deliberately excluded: it runs natively on the AIPC host (the
# installer pulls models with the host `ollama` CLI), not as a compose service,
# so it appears in no ports: mapping and there is nothing here to check it
# against. Asserting it would mean asserting a constant equals itself.
$KNOWN_HOST_NATIVE = @('11434')

# THE EXPECTED SET IS NAMED, not derived from the config.
#
# The first version only iterated over ports FOUND in qm.config.jsonc, which
# meant the coupling could be removed rather than broken: deleting the
# OPENVIKING_URL line entirely left nothing to iterate, so the check silently
# stopped covering 1933 and stayed green. A mutation test caught it -
# "removing a URL is undetectable" - and it is the same shape as an earlier bug
# in this file, where a check reported success because the thing it inspected
# had gone away.
#
# Naming the set makes BOTH directions detectable: a port that appears without
# being published (added coupling), and a port that stops being reached
# (removed coupling). The second is the quieter failure - qm loses a capability
# and nothing says so.
$EXPECTED_QM_HOST_PORTS = @('8089', '1933', '11434')

$unexpected = @($qmReaches | Where-Object { $EXPECTED_QM_HOST_PORTS -notcontains $_ })
$vanished = @($EXPECTED_QM_HOST_PORTS | Where-Object { $qmReaches -notcontains $_ })
Assert-True ($unexpected.Count -eq 0) 'qm reaches no host port beyond the documented set' `
    ("qm now also reaches: {0} - add it to EXPECTED_QM_HOST_PORTS only after verifying the main stack publishes it" -f ($unexpected -join ', '))
Assert-True ($vanished.Count -eq 0) 'qm still reaches every documented host port' `
    ("qm no longer reaches: {0} - the coupling to that service was removed or retyped, so the sandbox tools for it will fail" -f ($vanished -join ', '))

foreach ($p in $qmReaches) {
    if ($KNOWN_HOST_NATIVE -contains $p) {
        Write-Host ("  [SKIP] {0} - host-native (Ollama), not a compose service" -f $p) -ForegroundColor DarkGray
        continue
    }
    Assert-True ($published.ContainsKey($p)) `
        "the main stack publishes host port $p, which qm reaches via host.docker.internal" `
        ("published ports are: {0}" -f (($published.Keys | Sort-Object) -join ', '))
}

# qm's OWN ports must not collide with anything the main stack publishes, or one
# of the two stacks fails to bind and it is ambiguous which.
$qmOwn = @()
$basePortMatch = [regex]::Match($cfgCode, '"basePort"\s*:\s*(?<b>\d+)')
if ($basePortMatch.Success) {
    $b = [int]$basePortMatch.Groups['b'].Value
    # qm derives its services from basePort; 8180-8182 is the observed range
    # (core/proxy/publicUrl).
    $qmOwn = @($b, ($b + 1), ($b + 2)) | ForEach-Object { "$_" }
}
if ($qmOwn.Count -gt 0) {
    Write-Host ("  qm reserves          : {0}" -f ($qmOwn -join ', '))
    $collisions = @($qmOwn | Where-Object { $published.ContainsKey($_) })
    Assert-True ($collisions.Count -eq 0) 'qm ports do not collide with main-stack published ports' `
        ("collision on: {0}" -f ($collisions -join ', '))
}
else {
    Assert-True $false 'qm basePort parsed from qm.config.jsonc' 'no "basePort" found - qm port reservation cannot be checked'
}

Write-Output ''
Write-Output ("RESULT: {0} of {1} checks passed" -f $passed, ($passed + $failed))
exit ([int]($failed -gt 0))
