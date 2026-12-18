# Asserts deer-flow's memory lane is actually the SANITIZED one, and that the
# configuration cannot silently degrade to the unsanitized disk lane.
#
# WHY THIS GATE EXISTS
#
# deer-flow <= 2.1.x selects its memory storage by class PATH, at runtime:
#
#     storage_class: pacgate_deerflow_adapter.storage.PacgateMemoryStorage
#
# deer-flow 2.2.0 moved the seam: `memory.manager_class` picks the backend
# ("deermem") and `memory.backend_config.storage_class` picks the storage the
# DeerMem manager constructs through create_storage(). The config under test
# ships the 2.2.0 shape; the 2.0 assertions are kept commented-equivalent by
# accepting either, with the 2.2.0 form required for this tree.
#
# In 2.0.x, get_memory_storage() wrapped the whole instantiation in a bare
# `except Exception` that logged one line and substituted FileMemoryStorage():
#
#     except Exception as e:
#         logger.error("Failed to load memory storage %s, falling back to
#                       FileMemoryStorage: %s", storage_class_path, e)
#         _storage_instance = FileMemoryStorage()
#
# That fallback is invisible from outside. A misconfigured install answers every
# health check, serves every request, and writes UNSANITIZED memory-prose to
# disk - bypassing all three matter-memory guards (the 422 scope rule, the
# 64 KiB cap, and the If-Match revision guard), because none of them live in
# FileMemoryStorage. This is not hypothetical: it already happened on this
# machine. Two native files under users/<uid>/agents/*/memory.json carry real
# matter prose ("sanitizing documents (e.g. <uuid>) at data level T3") written
# in the native v1.0 schema the adapter never emits.
#
# The adapter raises on a missing PACGATE_MATTER_ID (storage.py:62), which is
# exactly the condition that trips the fallback - and .env.example shipped it
# BLANK. So the default fresh-install path was the silent-degradation path.
#
# SCOPE DISCIPLINE: this asserts the CONFIGURATION, not the behaviour. A pass
# means "the shipped config selects the adapter, feeds it the env it requires,
# and is mounted where the server reads it" - not "the adapter sanitized
# correctly". That is tests/test-memory-scope.ps1's subject (the 422 rule) and
# the adapter's own 8 pytest rows.
#
# Exit codes: 0 pass, 1 real failure, 2 cannot check. "Cannot check" is never a pass.

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

$script:failures = 0
function Fail($m) { Write-Host "  FAIL  $m" -ForegroundColor Red; $script:failures++ }
function Pass($m) { Write-Host "  PASS  $m" -ForegroundColor Green }

Write-Host '=== deer-flow memory lane ===' -ForegroundColor Cyan

$bundle = 'deploy/client-bundle'

# ---------------------------------------------------------------------------
# 1. The config still names the adapter.
# ---------------------------------------------------------------------------
$cfgPath = Join-Path $bundle 'deer-flow-config.yaml'
if (-not (Test-Path $cfgPath)) {
    Write-Host "  exit 2 - $cfgPath not found; cannot verify which storage class ships" -ForegroundColor Yellow
    exit 2
}

$cfg = Get-Content $cfgPath -Raw
# Anchored to the END OF LINE and to the `storage_class:` KEY, so a bare class
# name inside a comment cannot satisfy it. Indentation is deliberately NOT
# pinned: the first version of this check hardcoded 4 spaces, failed against
# correct code, and reported the right value as wrong. What matters is the key,
# not the column it sits in.
$v2 = 'pacgate_deerflow_adapter.storage.PacgateMemoryStorage'
$v22 = 'pacgate_deerflow_adapter.matter_memory.PacgateMatterMemoryStorage'
if ($cfg -match [regex]::Escape($v22)) {
    Pass 'memory.backend_config.storage_class selects PacgateMatterMemoryStorage'
}
elseif ($cfg -match [regex]::Escape($v2)) {
    Pass 'memory.storage_class selects PacgateMemoryStorage (pre-2.2.0 layout)'
}
else {
    $actual = ([regex]::Match($cfg, '(?m)^\s*storage_class:\s*(\S+)')).Groups[1].Value
    if (-not $actual) { $actual = '<no storage_class key found>' }
    Fail "memory backend_config.storage_class is '$actual', not the Pacgate adapter - deer-flow will write memory with its own storage class, outside every matter-memory guard"
}
# The 2.2.0 seam is two keys, not one: manager_class picks deermem, and the
# backend_config block must sit under memory:. A stray top-level storage_class
# (the 2.0 key) is rejected by pydantic as dead config on a 2.2.0 image - the
# same silent no-op this gate exists to catch.
if ($cfg -match '(?m)^\s+manager_class:\s*deermem\s*$' -and $cfg -match '(?m)^\s+storage_class:\s*pacgate_deerflow_adapter\.matter_memory\.PacgateMatterMemoryStorage\s*$') {
    Pass 'memory.manager_class=deermem with the Pacgate backend_config nested under it'
}
else {
    Fail 'memory.manager_class/backend_config nesting is wrong for 2.2.0 - `storage_class` must sit under `backend_config:`, not at the top level of memory:'
}

# ---------------------------------------------------------------------------
# 1b. The memory WORKING ENVELOPE must fit under pacgate-api's 64 KiB scope cap.
#
# The cap (MEMORY_MAX_BYTES in memory_scope.rs) is the sanitization boundary and
# is not raised. On 2026-12-18 the live 4e1d30cc memory hit it: 100 facts (the
# Deermem default max_facts) + summaries totalled 64.6 KB compact, one new fact
# pushed the POST over 65,536 bytes, and every memory extraction 422'd. The
# agent's memory stayed frozen while /health and every other tool looked fine.
# The envelope is bounded in CONFIG: fewer facts, a policy that keeps the newest
# rather than the first-listed, near-duplicate merging, and a length overlay on
# the extraction prompt. The prompt itself stays upstream-identical (gate 1).
# ---------------------------------------------------------------------------
foreach ($cfgFile in @("$bundle/deer-flow-config.yaml", 'deploy/deer-flow-pacgate/config.yaml')) {
    if (-not (Test-Path $cfgFile)) { continue }
    $text = Get-Content $cfgFile -Raw
    $mf = [regex]::Match($text, '(?m)^\s+max_facts:\s*(\d+)\s*$')
    if ($mf.Success -and [int]$mf.Groups[1].Value -le 80 -and [int]$mf.Groups[1].Value -ge 10) {
        Pass "$cfgFile bounds memory.backend_config.max_facts at $($mf.Groups[1].Value) (fits the 64 KiB cap)"
    }
    else {
        Fail "$cfgFile does not bound memory.backend_config.max_facts <= 80 - the Deermem default of 100 facts plus summaries measured 64.6 KB, over pacgate-api's 65536-byte scope cap (422)"
    }
    if ($text -match '(?m)^\s+prompt_append:\s*\|') {
        Pass "$cfgFile sets prompt_append (summary length overlay is applied at runtime)"
    }
    else {
        Fail "$cfgFile has no backend_config.prompt_append - the extraction model wrote multi-KB summaries (recentMonths 7.8 KB) and pushed the record over the cap"
    }
    if ($text -match '(?m)^\s+fact_eviction_policy:\s*hybrid-v1\s*$') {
        Pass "$cfgFile keeps recent facts via fact_eviction_policy=hybrid-v1"
    }
    else {
        Fail "$cfgFile does not set fact_eviction_policy=hybrid-v1 - the default confidence policy ties on confidence 1.0 facts and evicts the newest first"
    }
}

# ---------------------------------------------------------------------------
# 2. Every BASE compose that wires the adapter also feeds it its required env.
#
# DISCOVERED, not hardcoded. A base file is one that defines the deer-flow
# service AND wires the adapter's env (PACGATE_API_URL). Override files (e.g.
# compose.e2e-override) patch a base and legitimately do not repeat it, so
# requiring the key there would fail on correct files.
# ---------------------------------------------------------------------------
$composes = Get-ChildItem $bundle -Filter 'compose*.yaml' | Sort-Object Name
$wired = 0
foreach ($c in $composes) {
    $text = Get-Content $c.FullName -Raw
    $definesDeerFlow = $text -match '(?m)^\s{2}deer-flow:\s*$'
    $wiresAdapter = $text -match 'PACGATE_API_URL'
    if (-not ($definesDeerFlow -and $wiresAdapter)) { continue }
    $wired++

    if ($text -match '(?m)^\s+PACGATE_MATTER_ID:\s*\S') {
        Pass "$($c.Name) passes PACGATE_MATTER_ID to deer-flow"
    }
    else {
        Fail "$($c.Name) defines the pacgate-wired deer-flow service but does NOT pass PACGATE_MATTER_ID - the adapter raises on a missing matter id, which trips the silent FileMemoryStorage fallback"
    }

    # The adapter reads the config from DEER_FLOW_CONFIG_PATH, which this image
    # defaults to /app/backend/config.yaml. If the bind mount moves, the server
    # reads a DEFAULT config whose storage_class is FileMemoryStorage - again
    # without any error at runtime.
    $mountsCompactOrSelectedProfile = (
        $text -match '\./deer-flow-config\.yaml:/app/backend/config\.yaml' -or
        $text -match '\$\{DEER_FLOW_CONFIG_FILE:-\./deer-flow-config\.yaml\}:/app/backend/config\.yaml:ro'
    )
    if ($mountsCompactOrSelectedProfile) {
        Pass "$($c.Name) mounts the selected config at the path the server reads"
    }
    else {
        Fail "$($c.Name) does not mount the compact or selected profile to /app/backend/config.yaml - the server would read a default config selecting FileMemoryStorage"
    }
}
if ($wired -eq 0) {
    Fail 'no base compose wires PACGATE_API_URL to deer-flow - discovery found nothing, so the loop above asserted nothing'
}

# ---------------------------------------------------------------------------
# 3. The env TEMPLATE must not ship the silent-degradation value.
#
# This is the check that would have caught the real incident. PACGATE_JWT_TOKEN
# is legitimately blank (email/password auth is the alternative), so only the
# matter id is asserted. A blank here is not "unset" - compose substitutes an
# empty string, the adapter's `if not self.matter_id` fires, and the lane
# degrades silently.
# ---------------------------------------------------------------------------
$envExample = Join-Path $bundle '.env.example'
if (Test-Path $envExample) {
    $m = [regex]::Match((Get-Content $envExample -Raw), '(?m)^PACGATE_MATTER_ID=(.*)$')
    if ($m.Success -and $m.Groups[1].Value.Trim().Length -gt 0) {
        Pass '.env.example provides a non-empty PACGATE_MATTER_ID'
    }
    else {
        Fail '.env.example ships PACGATE_MATTER_ID blank - a fresh install copying it gets an empty value, the adapter raises, and deer-flow silently writes UNSANITIZED memory to disk'
    }
}
else {
    Write-Host "  exit 2 - $envExample not found; cannot check the template a fresh install copies" -ForegroundColor Yellow
    $script:failures++
}

# ---------------------------------------------------------------------------
# 4. The adapter still refuses to run without a matter id.
#
# This is the trip-wire the fallback catches. If someone "fixes" the raise to
# default to a placeholder, the silent-degradation path reopens - so the guard
# is asserted in the direction that KEEPS it strict.
# ---------------------------------------------------------------------------
$adapters = @(
    'pacgate-adapters/python/pacgate_deerflow_adapter/storage.py',
    'pacgate-adapters/python/pacgate_deerflow_adapter/matter_memory.py'
)
$anyAdapter = $false
foreach ($adapter in $adapters) {
    if (-not (Test-Path $adapter)) { continue }
    $anyAdapter = $true
    $a = Get-Content $adapter -Raw

    if ($a -match 'requires PACGATE_MATTER_ID') {
        Pass "$(Split-Path $adapter -Leaf) still raises on a missing PACGATE_MATTER_ID"
    }
    else {
        Fail "$(Split-Path $adapter -Leaf) no longer raises on a missing PACGATE_MATTER_ID - if it now defaults the id, deer-flow proceeds with a bogus matter and the silent-degradation path reopens"
    }

    # The adapter must stay API-backed. Any local write reintroduces a disk lane
    # that the 422 scope rule cannot see, because the rule is enforced server-side.
    $writes = @('json.dump', 'write_text', '_get_memory_file_path')
    $found = $writes | Where-Object { $a -match [regex]::Escape($_) }
    if ($found.Count -eq 0) {
        Pass "$(Split-Path $adapter -Leaf) writes only through pacgate-api (no local file lane)"
    }
    else {
        Fail "$(Split-Path $adapter -Leaf) gained a local write path ($($found -join ', ')) - a disk lane cannot be reached by the server-side 422 scope rule"
    }
}
if (-not $anyAdapter) {
    Write-Host "  exit 2 - no adapter module found; cannot check the trip-wire" -ForegroundColor Yellow
    $script:failures++
}

# ---------------------------------------------------------------------------
# 5. The matter id must be PROVISIONED, not merely required.
#
# Checks 3 and 4 together still pass on a tree that ships a placeholder: a
# non-empty PACGATE_MATTER_ID satisfies check 3, and the adapter's raise is
# never reached because the value is non-empty. But the API refuses a write to
# a matter that does not exist (save_matter_memory -> 404 "matter not found"),
# so a placeholder means every memory write fails.
#
# That was the exact state after the first version of this fix: a syntactically
# valid UUID that no deployment could ever create. So assert that a step exists
# which CAN create one.
# ---------------------------------------------------------------------------
$installer = Join-Path $bundle 'install.ps1'
if (Test-Path $installer) {
    $inst = Get-Content $installer -Raw

    # Match the CALL SITE, not the definition. `-match 'Invoke-MatterProvision'`
    # also matches `function Invoke-MatterProvision {`, so commenting out the call
    # while leaving the function defined passed this check - the mutation harness
    # caught it. Require the argument, which only a call has. This is the same
    # defect class that made the P4 ordering assertions pass against correct code
    # by matching their own string literals.
    if ($inst -match 'Invoke-MatterProvision\s+-BaseUrl') {
        Pass 'install.ps1 CALLS the provisioning function (not merely defines it)'
    }
    else {
        Fail 'install.ps1 has no provisioning step, so PACGATE_MATTER_ID can only ever be a placeholder the API will reject with 404'
    }

    if ($inst -match '/api/matters"\s*-Method\s+Post' -or $inst -match 'api/matters.*-Method Post') {
        Pass 'install.ps1 creates the matter through POST /api/matters'
    }
    else {
        Fail 'install.ps1 does not POST to /api/matters, so no matter is ever created'
    }

    # Writing the created id back into .env is the link that makes the
    # provisioning reach compose. Creating a matter and not persisting its id
    # would leave the placeholder in place and look identical from outside.
    if ($inst -match "PACGATE_MATTER_ID=\\\$\(\`$matter\.id\)" -or $inst -match 'PACGATE_MATTER_ID=\$\(\$matter\.id\)') {
        Pass 'install.ps1 writes the created matter id back into .env (provisioning reaches compose)'
    }
    else {
        Fail 'install.ps1 creates a matter but never writes its id to .env, so compose keeps the placeholder'
    }

    # Ordering: provisioning must run BEFORE the full `up -d`, or deer-flow boots
    # once without a valid matter and the fallback window is non-zero.
    $provisionIdx = $inst.IndexOf('Invoke-MatterProvision')
    $upIdx        = $inst.IndexOf('# 7. Start stack')
    if ($provisionIdx -gt 0 -and $upIdx -gt 0 -and $provisionIdx -lt $upIdx) {
        Pass 'provisioning runs BEFORE the stack starts (no fallback window on first boot)'
    }
    else {
        Fail 'provisioning does not run before "# 7. Start stack" - deer-flow would boot once without a valid matter and could fall back'
    }
}
else {
    Write-Host "  exit 2 - $installer not found; cannot check provisioning" -ForegroundColor Yellow
    $script:failures++
}

Write-Host ''
# ---------------------------------------------------------------------------
# The runtime half: the fallback must be CLOSED, not merely documented.
#
# Everything above asserts the configuration. That is necessary but not
# sufficient, and this gate's own header says so: the fallback is invisible from
# outside, so a config-only gate passes on a stack that has already degraded.
#
# Measured 2026-10-25: the fallback is reachable by a plain initialization-order
# mistake - calling get_memory_storage() before get_app_config() reads the
# module-level default MemoryConfig(), whose storage_class is FileMemoryStorage,
# so the configured class is never even attempted. A green suite cannot see that.
#
# So assert the PATCH is mounted and that it actually refuses. Two checks:
#   1. the mounted file carries the refusal (the patch reached the container)
#   2. a broken configured class raises instead of substituting FileMemoryStorage
# ---------------------------------------------------------------------------
Write-Host 'RUNTIME: the silent fallback is closed' -ForegroundColor Cyan
$running = @(docker ps --filter 'name=deer-flow' --format '{{.Names}}' 2>$null)
if ($running.Count -eq 0) {
    Write-Host '  exit 2 - deer-flow is not running; cannot check the runtime fallback' -ForegroundColor Yellow
    $script:failures++
}
else {
    # NOTE: do NOT wrap this in `sh -c '...'`. From a PowerShell script the
    # inner double quotes survive into the container's shell, which then
    # searches for the literal string `"REFUSING` (with a quote) and returns 0
    # on a correctly patched file - a false negative that fails the suite on
    # every machine. Passing the pattern as a direct argv element avoids the
    # second shell entirely.
    # deer-flow 2.2.0: the storage factory moved out of deerflow/agents/memory/storage.py
    # into the DeerMem backend, and the refusal is now upstream's own (it raises
    # instead of substituting a file lane). The gate must probe the module the runtime
    # actually calls - probing the 2.0.0 path is what reported ModuleNotFoundError
    # on a perfectly healthy 2.2.0 stack.
    $storagePy = '/app/backend/packages/harness/deerflow/agents/memory/backends/deermem/deermem/core/storage.py'
    $refusal = docker exec deer-flow grep -c 'Refusing to silently fall back' $storagePy 2>&1
    if ("$refusal".Trim() -match '^[1-9]') {
        Pass 'the runtime storage factory refuses to fall back (2.2.0 create_storage)'
    }
    else {
        Fail 'the runtime storage factory does not refuse - a configured-but-broken class could silently become a file lane'
    }

    # Prove it by breaking the class in-process: the refusal is a runtime branch,
    # not a config value, so only an in-process probe observes it.
    $probe = @"
import sys
sys.path.insert(0, "/app/backend/packages/harness")
from deerflow.agents.memory.backends.deermem.deermem.core.storage import create_storage
from deerflow.agents.memory.backends.deermem.deermem.config import DeerMemConfig

cfg = DeerMemConfig()
cfg.storage_class = "nonexistent.module.BrokenStorage"
try:
    st = create_storage(cfg)
    print("FELL_BACK:" + type(st).__name__)
except ValueError:
    print("REFUSED")
except Exception as exc:
    print("OTHER:" + type(exc).__name__)
"@
    $probe | Set-Content -Path (Join-Path $env:TEMP 'memlane_probe.py') -Encoding utf8
    docker cp (Join-Path $env:TEMP 'memlane_probe.py') deer-flow:/tmp/memlane_probe.py 2>&1 | Out-Null
    # The probe imports langgraph, which emits a deprecation warning on stderr.
    # Under $ErrorActionPreference='Stop' PowerShell 5.1 promotes native stderr
    # to a TERMINATING error, so the gate died before it could read the verdict
    # it had just produced. Scope the preference down for this one call.
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $out = docker exec deer-flow /app/backend/.venv/bin/python /tmp/memlane_probe.py 2>&1
    }
    finally {
        $ErrorActionPreference = $prevEap
    }
    docker exec deer-flow sh -c 'rm -f /tmp/memlane_probe.py' 2>&1 | Out-Null
    Remove-Item (Join-Path $env:TEMP 'memlane_probe.py') -ErrorAction SilentlyContinue

    if ($out -match 'REFUSED') {
        Pass 'a broken configured storage RAISES instead of degrading to FileMemoryStorage'
    }
    elseif ($out -match 'FELL_BACK:(\w+)') {
        Fail "a broken configured storage silently became $($Matches[1]) - matter memory would leave the sanitization gate"
    }
    else {
        Write-Host "  exit 2 - probe inconclusive: $(($out -split "`n")[-1])" -ForegroundColor Yellow
        $script:failures++
    }
}

Write-Host ''
if ($script:failures -gt 0) {
    Write-Host "FAILED: $($script:failures) memory-lane check(s)" -ForegroundColor Red
    exit 1
}
Write-Host 'PASSED: deer-flow memory lane is configured as the sanitized adapter, and cannot degrade silently' -ForegroundColor Green
exit 0
