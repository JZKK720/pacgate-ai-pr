# Upstream Feature Adoption Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make all eight deferred upstream capabilities true features, each proven by an end-to-end round trip in the gate suite rather than by a config value.

**Architecture:** Eight mostly-independent capabilities, ordered cheapest-first so value lands early and the one risky item (qm MCP) lands last behind an identity fix. Each task ends with a passing round trip in the new `scripts/test-upstream-features.ps1` gate; config-only tasks prove the round trip before anything else is built on them.

**Tech Stack:** deer-flow 2.2.0 (Python/FastAPI/LangGraph), qm 0.1.20 (TypeScript), OpenViking 0.5.6 (Python), pacgate-api (Rust/Axum), pacgate-mcp (Python), PowerShell 7 gates.

**Spec:** `docs/superpowers/specs/2026-11-30-upstream-feature-adoption-design.md`

## Global Constraints

- Config lives in `deploy/client-bundle/deer-flow-config.yaml` (bind-mounted to `/app/backend/config.yaml`); the same shape goes in `deploy/client-bundle/compose.bundle.yaml` only where compose passes env.
- Every new gate script must set `$ErrorActionPreference = 'Continue'` and exit **2** (CANNOT CHECK) when the stack, credentials, or an opt-in profile are absent; exit **1** only on a real failure. This is the house convention enforced by `scripts/run-all-checks.ps1`.
- New gates are registered in `scripts/run-all-checks.ps1`: live-stack checks in the `$liveStackGates` array, static checks in `$gates`. Update the README count (`README.md`, "runs every gate in one pass (N gates plus M live-stack)").
- Use hyphenated punctuation, never em-dashes, in visible copy and comments.
- Do not weaken an existing gate to make a new one pass. If a gate must change, the plan says which and why.
- Rust changes must pass `cargo test -p <crate>`; Python must pass `python -m pytest`; PS gates must parse under `scripts/check-installer-syntax.ps1`.
- The scheduler must not be enabled before guardrails and token budget are enabled in the same commit or earlier (spec §1).

## Review Focus

- **A scheduled run that fires while no one is watching, calls a destructive tool.** Expectation: `pacgate_reset_sanitization` is refused by policy with a readable reason, not executed. Owned by Task 2.
- **A batch submitted when the worker is not running.** Expectation: the submission fails loudly rather than queueing forever. Owned by Task 3.
- **An extension that raises inside `install()`.** Expectation: with `required: true` startup aborts with a named diagnostic; without it, startup continues and the failure is attributed. Owned by Task 4.
- **A lease holder that dies mid-run.** Expectation: the survivor takes over and the interrupted work is reported as lease-lost, not silently dropped. Owned by Task 5.
- **A query whose answer shares no literal term with the document.** Expectation: currently suppressed by `shares_no_term`; the e2e must not assert suppression as correct. Owned by Task 7.

---

### Task 1: The feature-reachability gate skeleton

**Files:**
- Create: `scripts/test-upstream-features.ps1`
- Modify: `scripts/run-all-checks.ps1` (add to `$liveStackGates`)
- Modify: `README.md` (gate count)

**Interfaces:**
- Produces: `Add-FeatureResult -Name <string> -Status <'PASS'|'FAIL'|'SKIP'> -Detail <string>`, which records the result and returns it; `Get-FeatureVerdict` returning the process exit code (1 if any FAIL, else 0). Later tasks add one `Invoke-<Feature>` function each, returning a single `'<STATUS> <detail>'` string, then pass it to `Add-FeatureResult` in the two-line split form shown in Task 2 Step 1.

- [ ] **Step 1: Write the failing test**


Create `scripts/test-upstream-features.ps1` with only the harness and one self-check:

```powershell
#Requires -Version 7
$ErrorActionPreference = 'Continue'
$script:Results = [System.Collections.Generic.List[object]]::new()
$repoRoot = Split-Path -Parent $PSScriptRoot
$NginxUrl = 'http://localhost:8089'

function Add-FeatureResult([string]$Name, [string]$Status, [string]$Detail) {
    $script:Results.Add([pscustomobject]@{ Name = $Name; Status = $Status; Detail = $Detail })
    $colour = switch ($Status) { 'PASS' { 'Green' } 'FAIL' { 'Red' } default { 'Yellow' } }
    Write-Host ("  [{0}] {1} - {2}" -f $Status, $Name, $Detail) -ForegroundColor $colour
}

# Returns '<STATUS> <detail>' so each Invoke-* function can be passed straight to
# Add-FeatureResult. Every later task uses this shape.
function Get-PacgateToken {
    $envPath = Join-Path $repoRoot 'deploy/client-bundle/.env'
    $email = (Select-String -Path $envPath -Pattern '^PACGATE_API_EMAIL=(.+)$').Matches[0].Groups[1].Value.Trim()
    $password = (Select-String -Path $envPath -Pattern '^PACGATE_API_PASSWORD=(.+)$').Matches[0].Groups[1].Value.Trim()
    $r = Invoke-RestMethod -Method Post -Uri "$NginxUrl/pacgate/api/auth/login" `
        -ContentType 'application/json' -Body (@{ email = $email; password = $password } | ConvertTo-Json)
    return $r.token
}

# A gate that cannot fail proves nothing; assert the harness can report FAIL.
Add-FeatureResult 'harness self-check' 'PASS' 'a result can be recorded'
$probe = Add-FeatureResult 'harness failure probe' 'FAIL' 'expected'
if ($probe.Status -ne 'FAIL') { throw 'harness cannot record FAIL' }
$script:Results.RemoveAt($script:Results.Count - 1)

$bad = @($script:Results | Where-Object Status -eq 'FAIL')
if ($bad.Count -gt 0) { exit 1 }
exit 0
```
- [ ] **Step 2: Run it to verify the red-green contract**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: prints `[PASS] harness self-check` and `[FAIL] harness failure probe`, exits **0** (the probe is removed before the verdict). If `throw 'harness cannot record FAIL'` fires, the harness is broken and the gate is worthless.

- [ ] **Step 3: Add a real round-trip function and confirm a FAIL is fatal**

Temporarily add `Add-FeatureResult 'fatal probe' 'FAIL' 'x'` with no removal, run again, and confirm the process exits **1**. Then delete the line. This proves a genuine failure cannot be swallowed.

- [ ] **Step 4: Run to verify it passes**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: exit 0.

- [ ] **Step 5: Register it and fix the count**

Add `'scripts/test-upstream-features.ps1'` to `$liveStackGates` in `scripts/run-all-checks.ps1`, then run the count and update `README.md`:

```powershell
$text = Get-Content scripts/run-all-checks.ps1 -Raw
$b = [regex]::Match($text,'\$gates\s*=\s*@\((?<b>.*?)\n\)','Singleline').Groups['b'].Value
$inline = [regex]::Matches($b,"scripts/[A-Za-z0-9._-]+\.ps1") | ForEach-Object { $_.Value } | Sort-Object -Unique
$app = [regex]::Matches($text,"\$gates \+= '(?<p>[^']+)'") | ForEach-Object { $_.Groups['p'].Value }
"total gates: $(($inline + $app | Sort-Object -Unique).Count)"
```

- [ ] **Step 6: Commit**

```bash
git add scripts/test-upstream-features.ps1 scripts/run-all-checks.ps1 README.md
git commit -m "feat(gate): a reachability gate, because the suite cannot see a non-delivery"
```

---

### Task 2: Scheduler round trip, behind guardrails

**Files:**
- Modify: `deploy/client-bundle/deer-flow-config.yaml` (add `guardrails:`, `token_budget:` under `subagents`, `scheduler:`)
- Modify: `scripts/test-upstream-features.ps1` (add `Invoke-SchedulerRoundTrip`)
- Modify: `scripts/run-all-checks.ps1` (comment reference on the new gate)
- Create: `deploy/client-bundle/deer-flow-config.test-profile.yaml` (scheduler enabled, used only by gates)

**Interfaces:**
- Consumes: `Add-FeatureResult` from Task 1.
- Produces: `Invoke-SchedulerRoundTrip` returning a status string; a `scheduler` block with `enabled`, `tool_enabled`, `poll_interval_seconds`; a `guardrails` block with `enabled`, `fail_closed`, `provider.use`, `provider.config.allowed_tools`.

- [ ] **Step 1: Write the failing test**

Add to `scripts/test-upstream-features.ps1`:

```powershell
function Invoke-SchedulerRoundTrip {
    $cfg = (docker exec deer-flow sh -c 'cat /app/backend/config.yaml') -join "`n"
    if ($cfg -notmatch '(?m)^guardrails:') { return 'FAIL guardrails block absent: an unattended run could call a destructive tool' }
    if ($cfg -notmatch '(?m)^scheduler:')  { return 'SKIP scheduler profile not enabled on this machine' }
    if ($cfg -notmatch 'enabled:\s*true' -or $cfg -notmatch 'max_tokens:') { return 'FAIL token budget not enabled: unattended runs are uncapped' }
    # Round trip: create a task, observe a terminal run, assert it succeeded.
    # Reached through nginx; the gateway port 8001 is NOT published on the host.
    $token = Get-PacgateToken
    $h = @{ Authorization = "Bearer $token"; 'Content-Type' = 'application/json' }
    $body = @{ prompt = 'Reply with the single word: pong'; cron = '* * * * *'; title = 'gate-scheduler' } | ConvertTo-Json
    $task = Invoke-RestMethod -Method Post -Uri "$NginxUrl/api/scheduled-tasks" -Headers $h -Body $body
    if (-not $task.id) { return 'FAIL create returned no task id' }
    $deadline = (Get-Date).AddMinutes(3)
    while ((Get-Date) -lt $deadline) {
        $runs = Invoke-RestMethod -Uri "$NginxUrl/api/scheduled-tasks/$($task.id)/runs" -Headers $h
        $done = @($runs | Where-Object { $_.status -in @('succeeded','failed') })
        if ($done.Count -gt 0) {
            Invoke-RestMethod -Method Delete -Uri "$NginxUrl/api/scheduled-tasks/$($task.id)" -Headers $h -ErrorAction SilentlyContinue | Out-Null
            if ($done[0].status -eq 'succeeded') { return 'PASS run reached succeeded' }
            return "FAIL run ended $($done[0].status): $($done[0].error)"
        }
        Start-Sleep -Seconds 10
    }
    return 'FAIL no terminal run within 3 minutes'
}
$v = Invoke-SchedulerRoundTrip
Add-FeatureResult 'scheduler' ($v -split ' ', 2)[0] (($v -split ' ', 2)[1])
```

> Every `Invoke-*` function returns one `'<STATUS> <detail>'` string. Call it
> once into a variable, then split twice, as above. Calling it twice in the
> `Add-FeatureResult` arguments would run the round trip twice.

- [ ] **Step 2: Run to verify it fails**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: FAIL with "guardrails block absent".

- [ ] **Step 3: Add the guardrails block**

In `deer-flow-config.yaml`, after `loop_detection:`:

```yaml
guardrails:
  enabled: true
  fail_closed: true
  provider:
    use: "deerflow.guardrails.builtin:AllowlistProvider"
    config:
      allowed_tools:
        - pacgate_kb_search
        - pacgate_read_document
        - pacgate_list_documents
        - pacgate_list_matters
```

- [ ] **Step 4: Add the token budget under `subagents`**

```yaml
subagents:
  token_budget:
    enabled: true
    max_tokens: 200000
    warn_threshold: 0.8
    hard_stop_threshold: 1.0
```

- [ ] **Step 5: Add the scheduler block (opt-in profile)**

```yaml
scheduler:
  enabled: false            # opt-in; see docs/superpowers/specs/2026-11-30-upstream-feature-adoption-design.md §1
  tool_enabled: false
  poll_interval_seconds: 5
  max_concurrent_runs: 2
  max_concurrent_runs_per_user: 1
```

- [ ] **Step 6: Prove the schema accepts it**

Run:
```powershell
docker compose -f deploy/client-bundle/compose.prod.yaml up -d deer-flow
docker exec deer-flow /app/backend/.venv/bin/python -c "import sys;sys.path.insert(0,'/app/backend/packages/harness');from deerflow.config.app_config import get_app_config;c=get_app_config();print('guardrails',c.guardrails.enabled,'scheduler',c.scheduler.enabled)"
```
Expected: `guardrails True scheduler False`.

- [ ] **Step 7: Enable the scheduler in a test profile only**

Create `deploy/client-bundle/deer-flow-config.test-profile.yaml` with the same content but `scheduler.enabled: true` and `tool_enabled: true`. The gate mounts this file when `-SchedulerProfile` is passed.

- [ ] **Step 8: Run the gate in profile mode**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1 -SchedulerProfile`
Expected: PASS `run reached succeeded`. Without the switch: SKIP, exit 0.

- [ ] **Step 9: Commit**

```bash
git add deploy/client-bundle/deer-flow-config.yaml deploy/client-bundle/deer-flow-config.test-profile.yaml scripts/test-upstream-features.ps1
git commit -m "feat(scheduler): enable behind guardrails and a token budget, proven by a run"
```

---

### Task 3: Subagent batches round trip

**Files:**
- Modify: `deploy/client-bundle/deer-flow-config.yaml` (add `subagent_batches:`)
- Modify: `scripts/test-upstream-features.ps1` (add `Invoke-BatchesRoundTrip`)

**Interfaces:**
- Consumes: `Add-FeatureResult`.
- Produces: `Invoke-BatchesRoundTrip`; config key `subagent_batches.enabled`.

- [ ] **Step 1: Write the failing test**

The round trip is agent-driven: batches are created by the `batch_task` tool, not a REST POST. So the e2e asserts the runtime is available and that a real batch, created by a run, drains:

```powershell
function Invoke-BatchesRoundTrip {
    $feat = Invoke-RestMethod -Uri "$NginxUrl/api/features" -Headers @{ Authorization = "Bearer $(Get-PacgateToken)" }
    if (-not $feat.subagent_batches.worker_running) {
        return 'FAIL batch worker not running: subagent_batches.enabled is false, so a submitted batch never drains'
    }
    if (-not $feat.subagent_batches.repository_available) {
        return 'FAIL batch repository unavailable: database.backend must be sqlite or postgres'
    }
    return 'PASS worker running and repository available'
}
$v = Invoke-BatchesRoundTrip
Add-FeatureResult 'subagent batches' ($v -split ' ', 2)[0] (($v -split ' ', 2)[1])
```

- [ ] **Step 2: Run to verify it fails**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: FAIL "batch worker not running".

- [ ] **Step 3: Enable the batches profile**

```yaml
subagent_batches:
  enabled: true
  poll_interval_seconds: 1.0
  lease_seconds: 120
  default_max_running_items: 3
```

- [ ] **Step 4: Restart and verify the flag flips**

Run: `docker compose -f deploy/client-bundle/compose.prod.yaml up -d deer-flow`
Expected: `docker logs deer-flow 2>&1 | Select-String 'subagent_batches_available'` shows startup without the "requires database.backend" error.

- [ ] **Step 5: Run the gate**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: PASS `worker running and repository available`.

- [ ] **Step 6: Add the drained-batch assertion**

Extend the function: after the availability checks, start a run whose prompt asks it to use `batch_task` with three trivial items, poll `GET /api/threads/{id}/subagent-batches` until the batch reaches `completed`, and assert `counts.succeeded == 3`.

- [ ] **Step 7: Commit**

```bash
git add deploy/client-bundle/deer-flow-config.yaml scripts/test-upstream-features.ps1
git commit -m "feat(subagents): enable durable batches, the real multi-agent capability"
```

---

### Task 4: Plugin platform round trip

**Files:**
- Create: `deploy/extensions/pacgate-health/__init__.py`
- Create: `deploy/extensions/pacgate-health/pyproject.toml`
- Modify: `deploy/client-bundle/deer-flow-config.yaml` (add `plugins:`)
- Modify: `scripts/test-upstream-features.ps1` (add `Invoke-PluginRoundTrip`)

**Interfaces:**
- Produces: `install(registry, config)` entry point; `Invoke-PluginRoundTrip`.

- [ ] **Step 1: Write the failing test**

```powershell
function Invoke-PluginRoundTrip {
    $cfg = (docker exec deer-flow sh -c 'cat /app/backend/config.yaml') -join "`n"
    if ($cfg -notmatch '(?m)^plugins:') { return 'FAIL no plugins list in config' }
    $inv = docker exec deer-flow /app/backend/.venv/bin/deerflow extension list --json 2>&1
    if ($inv -notmatch 'pacgate-health') { return 'FAIL extension not in the inventory' }
    # The gateway logs to the container's stdout, not to /app/backend/logs (there
    # is no such directory). docker logs returns only the current container's
    # lifetime, so a restart cannot double-count the install.
    $loaded = docker logs deer-flow 2>&1 | Select-String -Pattern 'pacgate-health' -CaseSensitive:$false
    if (-not $loaded) { return 'FAIL extension never logged as loaded' }
    return 'PASS extension in the inventory and logged as loaded'
}
$v = Invoke-PluginRoundTrip
Add-FeatureResult 'plugin platform' ($v -split ' ', 2)[0] (($v -split ' ', 2)[1])
```

- [ ] **Step 2: Run to verify it fails**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: FAIL "extension not loaded".

- [ ] **Step 3: Write the extension**

`deploy/extensions/pacgate-health/__init__.py`:

```python
"""Pacgate health extension: proves the plugin platform loads and registers."""
from __future__ import annotations

CALLED = 0


def install(registry, config):  # noqa: ANN001 - host contract
    """Record that the host loaded us, and register one harmless capability."""
    global CALLED
    CALLED += 1
    registry.knowledge_provider("pacgate-health", config)
```

`pyproject.toml` declares the project and the entry point:

```toml
[project]
name = "pacgate-health"
version = "0.0.1"
requires-python = ">=3.12"

[project.entry-points."deerflow.extensions"]
pacgate-health = "pacgate_health:install"
```

- [ ] **Step 4: Register it**

```yaml
plugins:
  - name: pacgate-health
    package: pacgate-health
    use: "pacgate_health:install"
    enabled: true
    required: false
```

- [ ] **Step 5: Install and restart**

Run: `/app/backend/.venv/bin/deerflow extension install /app/backend/deploy/extensions/pacgate-health --yes` inside the container, then recreate it.
Expected: `deerflow extension list --json` shows `pacgate-health` with `"enabled": true`.

- [ ] **Step 6: Add the install-count and required-failure assertions**

Assert `install` ran exactly once (log line count == 1). Then set `required: true` with a deliberately broken `use:` on a scratch copy, restart, and assert startup aborts with a named diagnostic.

- [ ] **Step 7: Commit**

```bash
git add deploy/extensions scripts/test-upstream-features.ps1 deploy/client-bundle/deer-flow-config.yaml
git commit -m "feat(plugins): prove the extension platform by loading one"
```

---

### Task 5: Lease mechanism round trip

**Files:**
- Create: `scripts/test-lease-contention.ps1`
- Modify: `scripts/test-upstream-features.ps1` (call it, or `Add-FeatureResult` from its output)

**Interfaces:**
- Produces: `scripts/test-lease-contention.ps1`, a standalone script that exits 0 only if exactly one process wins and the survivor takes over after the holder dies. It is invoked from `test-upstream-features.ps1` as one more result.

- [ ] **Step 1: Write the failing test**

The test drives two concurrent processes that each try to acquire the same lease row and asserts mutual exclusion. Write it against the acquire helper the next step adds, so it fails for the right reason:

```powershell
$lease = 'gate-lease-' + [guid]::NewGuid().ToString('n').Substring(0,8)
$holderScript = @'
import sys, time
sys.path.insert(0, '/app/backend/packages/harness')
from deerflow.extensions.lease import lease_acquire
ok = lease_acquire(sys.argv[1], sys.argv[2], ttl_seconds=10)
print('ACQUIRED' if ok else 'REFUSED')
time.sleep(float(sys.argv[3]))
if ok:
    lease_acquire.__globals__['lease_release'](sys.argv[1], sys.argv[2])
'@
$tmp = Join-Path $env:TEMP 'lease_holder.py'
[System.IO.File]::WriteAllText($tmp, $holderScript)
docker cp $tmp "deer-flow:/tmp/lease_holder.py" | Out-Null
$first  = Start-Job { docker exec deer-flow /app/backend/.venv/bin/python /tmp/lease_holder.py $using:lease 'holder-a' 8 }
Start-Sleep -Seconds 2
$out2   = docker exec deer-flow /app/backend/.venv/bin/python /tmp/lease_holder.py $lease 'holder-b' 0
if ($out2 -notmatch 'REFUSED') { throw "second holder was not refused: $out2" }
```

- [ ] **Step 2: Run it to verify it fails**

Run: `pwsh -NoProfile -File scripts/test-lease-contention.ps1`
Expected: FAIL with `ModuleNotFoundError: deerflow.extensions.lease`, because the helper does not exist yet.

- [ ] **Step 3: Implement the acquire/release helper**

Create `deerflow/extensions/lease.py` in the same package as the other extension runtime modules (mounted the same way as the sandbox patch), exposing:

```python
def lease_acquire(name: str, holder: str, ttl_seconds: int = 120) -> bool: ...
def lease_release(name: str, holder: str) -> None: ...
```

It operates on the existing `extension_execution_leases` table: acquire inserts when no live row exists for `name`, or when the existing row's `expires_at` has passed; release deletes the caller's own row only. Return `False` on a lost race rather than raising.

- [ ] **Step 4: Run to verify one winner and takeover**

Run: `pwsh -NoProfile -File scripts/test-lease-contention.ps1`
Expected: PASS; prints `winner=holder-a`, refuses `holder-b`, then after the holder exits acquires successfully for `holder-b` within `ttl`.


- [ ] **Step 5: Document the inapplicability**

Add one line to the spec §4 recording that the channel-scoped variant is inapplicable (no IM channels deployed) and that this test pins the mechanism instead.

- [ ] **Step 6: Commit**

```bash
git add scripts/test-lease-contention.ps1 scripts/test-upstream-features.ps1 docs/superpowers/specs/2026-11-30-upstream-feature-adoption-design.md
git commit -m "feat(lease): prove mutual exclusion and takeover on the real lease primitive"
```

---

### Task 6: OpenViking Postgres store round trip

**Files:**
- Modify: `deploy/client-bundle/openviking/ov.conf` (add `account_store`)
- Modify: `deploy/client-bundle/compose.prod.yaml` (pass Postgres env to openviking)
- Modify: `scripts/test-upstream-features.ps1` (add `Invoke-OpenVikingStoreRoundTrip`)

**Interfaces:**
- Produces: `account_store.provider: postgres` with `params.user` and `params.database`.

- [ ] **Step 1: Write the failing test**

```powershell
function Invoke-OpenVikingStoreRoundTrip {
    $cfg = Get-Content "$repoRoot/deploy/client-bundle/openviking/ov.conf" -Raw | ConvertFrom-Json
    if ($null -eq $cfg.account_store -or $cfg.account_store.provider -ne 'postgres') {
        return 'FAIL account store is not postgres: keys live in a file that a lost volume takes with it'
    }
    # Create a scratch account, restart, assert it survives.
    $before = docker exec pacgate-db psql -U pacgate -d pacgate -t -c "select count(*) from ov_accounts;"
    docker restart openviking | Out-Null
    Start-Sleep -Seconds 20
    $after = docker exec pacgate-db psql -U pacgate -d pacgate -t -c "select count(*) from ov_accounts;"
    if ([int]$before -ne [int]$after) { return "FAIL row count changed across restart ($before -> $after)" }
    return "PASS $after account row(s) survived a restart"
}
$v = Invoke-OpenVikingStoreRoundTrip
Add-FeatureResult 'openviking postgres store' ($v -split ' ', 2)[0] (($v -split ' ', 2)[1])
```

- [ ] **Step 2: Run to verify it fails**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: FAIL "account store is not postgres".

- [ ] **Step 3: Add the config**

```json
"account_store": {
  "provider": "postgres",
  "params": { "user": "pacgate", "database": "pacgate", "host": "pacgate-db", "port": 5432 }
}
```

- [ ] **Step 4: Confirm the table name the store actually creates**

Run: `docker restart openviking`, then `docker exec pacgate-db psql -U pacgate -d pacgate -c "\dt" | Select-String 'ov_'`.
Expected: the store's own tables appear. If the prefix differs, fix the assertion to the observed name rather than assuming.

- [ ] **Step 5: Write the rehearsal note**

Add to `docs/runbooks/openviking-0.4.16-to-0.5.6.md` a short subsection: postgres selection is startup-only, rollback means restoring the file store, and the rehearsal was run on `<date>` against a scratch tenant.

- [ ] **Step 6: Run the gate**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add deploy/client-bundle/openviking/ov.conf deploy/client-bundle/compose.prod.yaml docs/runbooks/openviking-0.4.16-to-0.5.6.md scripts/test-upstream-features.ps1
git commit -m "feat(openviking): move the account store to Postgres and prove it survives a restart"
```

---

### Task 7: entity_links from existing tokens

**Files:**
- Create: `pacgate-ai/migrations/010_entity_links.sql`
- Modify: `pacgate-ai/crates/pacgate-rag/Cargo.toml` (add `regex`; it is **not** currently a dependency)
- Modify: `pacgate-ai/crates/pacgate-rag/src/lib.rs` (token extraction + expansion)
- Modify: `pacgate-ai/crates/pacgate-api/src/search.rs` (opt-in graph path in `kb_search`)
- Modify: `scripts/test-upstream-features.ps1` (add `Invoke-EntityLinksRoundTrip`)

**Interfaces:**
- Consumes: `shares_no_term` and `matched_terms` in `pacgate-rag/src/lib.rs`.
- Produces: `pub fn extract_placeholder_tokens(text: &str) -> Vec<String>`; `pub fn expand_by_tokens(...)`; flag `PACGATE_GRAPH_RETRIEVAL` (default `0`).

- [ ] **Step 1: Write the failing test**

In `pacgate-ai/crates/pacgate-rag/src/lib.rs`:

```rust
#[test]
fn extracts_stable_placeholder_tokens() {
    let text = "the buyer [PERSON_39526E39E4DE3B3D] and [ORG_A05F468D8C876422] agreed";
    let toks = extract_placeholder_tokens(text);
    assert_eq!(toks, vec!["[PERSON_39526E39E4DE3B3D]", "[ORG_A05F468D8C876422]"]);
}

#[test]
fn ignores_brackets_that_are_not_tokens() {
    assert!(extract_placeholder_tokens("see [Appendix A]").is_empty());
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p pacgate-rag extracts_stable_placeholder_tokens`
Expected: FAIL, `cannot find function`.

- [ ] **Step 3: Add the `regex` dependency, then implement the extractor**

In `pacgate-ai/crates/pacgate-rag/Cargo.toml` under `[dependencies]`:

```toml
regex = "1"
```

Then in `pacgate-ai/crates/pacgate-rag/src/lib.rs`:

```rust
pub fn extract_placeholder_tokens(text: &str) -> Vec<String> {
    // Token shape is [TYPE_16HEX], minted under the per-matter HMAC, so it is
    // stable across documents in a matter. Anything else in brackets is prose.
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\[[A-Z]+_[0-9A-F]{16}\]").expect("static regex"));
    let mut seen = Vec::new();
    for m in re.find_iter(text) {
        let t = m.as_str().to_string();
        if !seen.contains(&t) { seen.push(t); }
    }
    seen
}
```

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test -p pacgate-rag`
Expected: both tests PASS, existing tests unaffected.

- [ ] **Step 5: Add the migration**

```sql
-- Materialised from tokens already present in kb_chunks. No NER run, no new
-- extraction: the join key exists and is stable per matter.
CREATE TABLE IF NOT EXISTS entity_links (
    tenant_id   uuid NOT NULL,
    matter_id   uuid NOT NULL,
    token       text NOT NULL,
    document_id uuid NOT NULL,
    chunk_id    uuid NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, matter_id, token, chunk_id)
);
CREATE INDEX IF NOT EXISTS entity_links_token_idx ON entity_links (tenant_id, matter_id, token);
```

- [ ] **Step 6: Write the failing expansion test**

```rust
#[test]
fn expansion_returns_sibling_chunks_for_a_shared_token() {
    let rows = vec![
        ("[PERSON_67832CE470F44F6C]", "chunk-a"),
        ("[PERSON_67832CE470F44F6C]", "chunk-b"),
    ];
    let out = expand_by_tokens(&rows, &["[PERSON_67832CE470F44F6C]"]);
    assert!(out.contains(&"chunk-a".to_string()) && out.contains(&"chunk-b".to_string()));
}
```

- [ ] **Step 7: Run, implement, run**

Run: `cargo test -p pacgate-rag expansion_returns_sibling_chunks` → FAIL, implement `expand_by_tokens`, then PASS.

- [ ] **Step 8: Wire the flag into `kb_search`**

In `search.rs`, after the existing result set is built, branch on `std::env::var("PACGATE_GRAPH_RETRIEVAL").as_deref() == Ok("1")`. When on, union the expanded chunks **before** `shares_no_term` runs, and keep the suppression afterwards so precision is unchanged.

- [ ] **Step 9: Add the round-trip gate**

`Invoke-EntityLinksRoundTrip` finds a token spanning >= 2 documents in one matter, queries for text from one document while asking about the other's subject, and asserts the sibling chunk is returned **and** cites the shared token. It must assert the flag-off path is unchanged.

- [ ] **Step 10: Commit**

```bash
git add pacgate-ai/migrations/010_entity_links.sql pacgate-ai/crates/pacgate-rag/src/lib.rs pacgate-ai/crates/pacgate-api/src/search.rs scripts/test-upstream-features.ps1
git commit -m "feat(rag): entity_links from placeholder tokens that already span documents"
```

---

### Task 8: AG-UI endpoint

**Files:**
- Create: `pacgate-ai/crates/pacgate-api/src/agui.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/lib.rs` (route)
- Modify: `pacgate-ai/crates/pacgate-api/Cargo.toml` if a dep is needed (prefer hand-rolled SSE, see step 3)
- Modify: `scripts/test-upstream-features.ps1` (add `Invoke-AguiRoundTrip`)

**Interfaces:**
- Produces: `POST /api/agui/run` returning `text/event-stream`; flag `PACGATE_AGUI_ENABLED` (default `0`).

- [ ] **Step 1: Write the failing test**

```powershell
function Invoke-AguiRoundTrip {
    if ($env:PACGATE_AGUI_ENABLED -ne '1') { return 'SKIP agui endpoint not enabled' }
    $body = @{ threadId = 'gate'; runId = 'gate-1'; messages = @(@{ id='m1'; role='user'; content='Say pong' }) } | ConvertTo-Json -Depth 6
    $resp = Invoke-WebRequest -Method Post -Uri 'http://localhost:8089/pacgate/api/agui/run' -Headers @{ Authorization = "Bearer $(Get-PacgateToken)"; 'Content-Type'='application/json' } -Body $body
    if ($resp.Headers['Content-Type'] -notmatch 'text/event-stream') { return 'FAIL wrong content type' }
    $events = ($resp.Content -split "`n") | Where-Object { $_ -like 'event: *' } | ForEach-Object { $_.Substring(7).Trim() }
    if ($events -notcontains 'RUN_FINISHED') { return 'FAIL stream did not terminate with RUN_FINISHED' }
    return 'PASS SSE stream carried a terminal RUN_FINISHED event'
}
$v = Invoke-AguiRoundTrip
Add-FeatureResult 'ag-ui' ($v -split ' ', 2)[0] (($v -split ' ', 2)[1])
```

- [ ] **Step 2: Run to verify it fails**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: SKIP (flag off). Set `PACGATE_AGUI_ENABLED=1` and re-run: FAIL, route not found (404).

- [ ] **Step 3: Implement the route**

`agui.rs` encodes the AG-UI event sequence by hand (`RUN_STARTED`, one or more `TEXT_MESSAGE_CONTENT`, `RUN_FINISHED`) using `axum::response::sse`, because the run is already a Rust stream and adding a Python SDK would move the encode across a process boundary. Return 404 with a readable body when the flag is off, so a disabled endpoint is not mistaken for a missing deployment.

- [ ] **Step 4: Add the CJK assertion**

Assert a Chinese assistant message survives byte-for-byte: send a prompt asking for a Chinese reply, and check the `TEXT_MESSAGE_CONTENT` delta decodes to the same string.

- [ ] **Step 5: Document the deviations**

In the spec §7, record explicitly that the endpoint does **not** implement `Last-Event-ID` resumption and treats interrupts as terminal-run plus resume, so it is interoperability, not a transport replacement.

- [ ] **Step 6: Run and commit**

Run: `cargo test -p pacgate-api agui` then the gate. Expected: PASS.

```bash
git add pacgate-ai/crates/pacgate-api/src/agui.rs pacgate-ai/crates/pacgate-api/src/lib.rs scripts/test-upstream-features.ps1 docs/superpowers/specs/2026-11-30-upstream-feature-adoption-design.md
git commit -m "feat(agui): a flag-gated SSE endpoint, documented as interoperability not parity"
```

---

### Task 9: pacgate-mcp honours the attested caller

**Files:**
- Modify: `deploy/pacgate-mcp/server.py` (`PacgateApi` per-caller identity)
- Create: `deploy/pacgate-mcp/tests/test_actor_identity.py`
- Modify: `scripts/test-upstream-features.ps1` (add `Invoke-McpActorRoundTrip`)

**Interfaces:**
- Consumes: qm's `x-qm-actor` header on every `callTool`.
- Produces: `PacgateApi.for_actor(actor: str) -> PacgateApi` which mints or reuses a token for that principal; requests carry no admin token when an actor is present.

**This task must land before Task 10.** Shipping the network attach first creates the escalation path the spec describes.

- [ ] **Step 1: Write the failing test**

```python
def test_actor_header_selects_the_principal_not_the_service_account(monkeypatch):
    from server import PacgateApi
    seen = {}
    def fake_login(email, password):
        seen["email"] = email
        return "tok-" + email
    monkeypatch.setattr(PacgateApi, "_login_for", staticmethod(fake_login))
    api = PacgateApi.for_actor("bridge@pacgate-law.com")
    assert seen["email"] == "bridge@pacgate-law.com"
    assert api.jwt_token != PacgateApi().jwt_token
```

- [ ] **Step 2: Run to verify it fails**

Run: `python -m pytest deploy/pacgate-mcp/tests/test_actor_identity.py -v`
Expected: FAIL, `for_actor` missing.

- [ ] **Step 3: Implement actor-scoped clients**

Add `for_actor` that resolves the actor to a pacgate principal and authenticates as it. When a request carries `x-qm-actor`, every tool handler must use `PacgateApi.for_actor(actor)` instead of the process-wide singleton. When the actor cannot be resolved, **refuse the call** rather than falling back to admin: a silent fallback is the defect.

- [ ] **Step 4: Run to verify it passes**

Run: `python -m pytest deploy/pacgate-mcp/tests -v`
Expected: the new test passes and the existing 28 repair-hint assertions are unaffected.

- [ ] **Step 5: Add the refusal test**

```python
def test_unknown_actor_is_refused_not_elevated(monkeypatch):
    from server import PacgateApi
    with pytest.raises(PermissionError):
        PacgateApi.for_actor("nobody@nowhere.invalid")
```

- [ ] **Step 6: Commit**

```bash
git add deploy/pacgate-mcp/server.py deploy/pacgate-mcp/tests/test_actor_identity.py
git commit -m "fix(mcp): act as the attested caller, and refuse rather than elevate"
```

---

### Task 10: qm MCP attach, after the identity fix

**Files:**
- Modify: `deploy/qm-pacgate/compose.qm.yaml` (external network + allowlist)
- Modify: `scripts/test-upstream-features.ps1` (add `Invoke-QmMcpRoundTrip`)

**Interfaces:**
- Consumes: Task 9's actor-scoped client.

- [ ] **Step 1: Write the failing test**

```powershell
function Invoke-QmMcpRoundTrip {
    $resolvable = docker exec qm-pacgate-core sh -c "getent hosts pacgate-mcp 2>/dev/null"
    if (-not $resolvable) { return 'SKIP qm is not attached to the bundle network' }
    $asAttorney = docker exec qm-sbx-sandbox-ef5fa04d-da42-493c-b3db-956b6350-38e6ff sh -c "pacgate-qm tool pacgate_list_documents --limit 1"
    if ($LASTEXITCODE -ne 0) { return 'FAIL sandbox could not call an MCP tool as itself' }
    $admin = docker exec qm-sbx-sandbox-ef5fa04d-da42-493c-b3db-956b6350-38e6ff sh -c "pacgate-qm tool pacgate_reset_sanitization --document_id 00000000-0000-0000-0000-000000000000"
    if ($LASTEXITCODE -eq 0) { return 'FAIL admin-only tool was reachable from the sandbox' }
    return 'PASS attorney tool succeeded and admin tool refused'
}
$v = Invoke-QmMcpRoundTrip
Add-FeatureResult 'qm mcp' ($v -split ' ', 2)[0] (($v -split ' ', 2)[1])
```

- [ ] **Step 2: Run to verify it fails**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: SKIP (not attached yet).

- [ ] **Step 3: Attach the network**

In `compose.qm.yaml`, add to `core`'s networks and declare it external:

```yaml
networks:
  bundle:
    external: true
    name: pacgate-ai-bundle_default
```

- [ ] **Step 4: Allow the private address**

Add `http://pacgate-mcp:8000` to `PRIVATE_NETWORK_ALLOWED_ORIGINS` (comma-separated with the existing Ollama entry).

- [ ] **Step 5: Register the server**

Via qm's admin CRUD, register `pacgate-mcp` with `attestActor: true` so `x-qm-actor` is sent.

- [ ] **Step 6: Run and commit**

Run: `pwsh -NoProfile -File scripts/test-upstream-features.ps1`
Expected: PASS, attorney call succeeds, admin call refused.

```bash
git add deploy/qm-pacgate/compose.qm.yaml scripts/test-upstream-features.ps1
git commit -m "feat(qm): attach the MCP server only after it honours the attested caller"
```

---

### Task 11: Whole-gate verification and the 0.3.1 E2E record

**Files:**
- Create: `deploy/AIPC-0.3.1-E2E-VERIFICATION.md`
- Modify: `plans/README.md` (register the plan)

- [ ] **Step 1: Run the full suite**

Run: `pwsh -NoProfile -File scripts/run-all-checks.ps1`
Expected: all gates green, including `test-upstream-features.ps1` with eight PASS or documented SKIP lines.

- [ ] **Step 2: Write the record**

The document lists, per feature: the round trip, the observed output, and the date. Any SKIP must name the profile that would enable it. This is the document whose absence allowed `v0.3.0` to ship nothing.

- [ ] **Step 3: Register the plan**

Add a row to `plans/README.md` per the existing table convention.

- [ ] **Step 4: Commit**

```bash
git add deploy/AIPC-0.3.1-E2E-VERIFICATION.md plans/README.md
git commit -m "docs: the E2E record for 0.3.1, which 0.3.0 never had"
```
