# DeerFlow Run-Plane Adapter Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Project DeerFlow's authoritative run, checkpoint, cancellation, journal, and artifact lifecycle into Pacgate's durable AG-UI run plane without creating a second DeerFlow execution or checkpoint database.

**Architecture:** A small Python adapter at the existing DeerFlow worker boundary calls the authenticated Pacgate run-plane adapter routes. DeerFlow remains authoritative for execution state; Pacgate remains the cross-engine public index and ordered event journal. The current LangGraph stream, checkpoint store, native leases, and OpenUI fence behavior stay unchanged while the adapter is rolled out in an explicit shadow or required mode.

**Tech Stack:** Python 3.12, asyncio, httpx, Pydantic/DeerFlow run models, LangGraph `RunManager`/`RunJournal`, Rust Axum/SQLx adapter endpoints, Docker Compose bind mounts, stdlib `unittest`.

**Spec:** `docs/superpowers/specs/2026-12-07-ag-ui-background-run-plane-design.md`

## Global Constraints

- Execute this plan only after the Pacgate Durable Run Plane plan's Task 7 has produced scoped status, event replay, and server-owned run creation.
- DeerFlow `RunManager`, `RunJournal`, checkpoint rows, stream store, delivery receipts, and rollback logic remain authoritative.
- Pacgate stores references and normalized client-visible projections, not duplicate checkpoint values or artifact bytes.
- One DeerFlow engine run maps to exactly one Pacgate public run through a unique `(engine, engine_run_id)` binding.
- A continuation is a new engine run and a new Pacgate run linked to its immutable parent.
- A source-state mismatch is emitted as `CUSTOM(source_mismatch)` and retains both observations; the adapter never silently overwrites DeerFlow by guessing.
- Adapter retries must be idempotent by engine event ID, checkpoint ID, action ID, and receipt ID.
- `shadow` mode may not stop an existing DeerFlow run when Pacgate projection is unavailable; it records an evidence gap for later reconciliation. `required` mode fails run admission if the initial Pacgate registration cannot be committed.
- The frontend's existing DeerFlow stream is not removed by this plan.
- Hidden prompts, credentials, raw provider payloads, full tool arguments, and internal checkpoint values never enter Pacgate events.

## Review Focus

1. A missing Pacgate matter scope must not be inferred from a thread name, default tenant, or caller hint. Add a worker-context test in Task 3.
2. Adapter failure after a DeerFlow side effect must be recoverable from DeerFlow's journal/checkpoint, not retried as a blind mutation. Add the evidence-gap/replay test in Task 5.
3. A stale Pacgate `running` row versus DeerFlow `success` must expose DeerFlow's state, emit `source_mismatch`, and keep the source checkpoint identity. Add the reconciliation test in Task 2.
4. Cancellation must enter DeerFlow's native abort path; polling a row must not merely relabel the Pacgate status. Add the abort-event test in Task 4.
5. A repeated bridge/journal flush must not duplicate AG-UI events or artifact references. Add deterministic engine-event and receipt deduplication tests in Tasks 2 and 5.

---

## File Structure

- `pacgate-ai/migrations/012_deerflow_run_plane.sql`
  - Unique engine-run binding and indexes needed for engine lookup/reconciliation.
- `pacgate-ai/crates/pacgate-api/src/run_types.rs`
- `pacgate-ai/crates/pacgate-api/src/run_store.rs`
- `pacgate-ai/crates/pacgate-api/src/runs.rs`
- `pacgate-ai/crates/pacgate-api/src/lib.rs`
  - Engine registration, event-batch, source-state, cancellation observation, and lookup contracts.
- `deploy/client-bundle/patches/pacgate-run-plane.py`
  - Single Python boundary for authenticated registration, event publication, status reconciliation, cancellation polling, and artifact receipt sync.
- `deploy/client-bundle/patches/deer-flow-worker.py`
  - Minimal hooks into the existing RunManager/RunJournal lifecycle and `_publish_stream_item`; no copied engine behavior.
- `deploy/client-bundle/patches/pacgate-adapter-client.py`
  - Reuses the existing token refresh and matter-safe HTTP behavior required by the new client; avoid a second JWT implementation.
- `deploy/client-bundle/compose.prod.yaml`
- `deploy/client-bundle/compose.bundle.yaml`
- `deploy/client-bundle/.env.example`
  - Mount and mode configuration for `pacgate_run_plane.py`.
- `scripts/test-deerflow-run-plane-adapter.py`
  - Pure Python tests around source-ID construction, scope extraction, status mapping, cancellation, and event deduplication.
- `scripts/test-deerflow-run-plane-api.ps1`
  - Postgres-backed Pacgate adapter contract test.
- `scripts/test-adapter-mount-parity.ps1`
  - Extend existing package/mount parity to include the new adapter file.

### Task 1: Add engine-run binding and adapter API contracts

**Files:**
- Create: `pacgate-ai/migrations/012_deerflow_run_plane.sql`
- Modify: `pacgate-ai/crates/pacgate-tenant/src/lib.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/run_types.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/run_store.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/runs.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/lib.rs`
- Test: `scripts/test-deerflow-run-plane-api.ps1`

**Interfaces:**
- Consumes: Task 1-3 output from `Pacgate Durable Run Plane`.
- Produces:
  - `POST /api/runs/engine`
  - `GET /api/runs/by-engine/:engine/:engine_run_id`
  - `POST /api/runs/:id/engine-events`
  - `POST /api/runs/:id/engine-state`
  - `POST /api/runs/:id/engine-cancel-ack`

- [ ] **Step 1: Write the failing adapter API test**

Create `scripts/test-deerflow-run-plane-api.ps1`. Assert the source endpoint set exists and that registration returns:

```json
{
  "runId": "<server UUID>",
  "engine": "deerflow",
  "engineRunId": "deerflow-run-123",
  "authoritySource": "deerflow",
  "status": "running"
}
```

Assert a second registration with the same engine run returns the same public run and no duplicate events.

- [ ] **Step 2: Run the test and verify failure**

Run:

```powershell
pwsh -NoProfile -File scripts\test-deerflow-run-plane-api.ps1
```

Expected: FAIL because no engine adapter routes or unique binding exist.

- [ ] **Step 3: Add the unique engine binding**

Create `012_deerflow_run_plane.sql` with:

```sql
CREATE UNIQUE INDEX IF NOT EXISTS agent_runs_unique_engine_run
    ON agent_runs (engine, engine_run_id)
    WHERE engine_run_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_agent_runs_engine_lookup
    ON agent_runs (tenant_id, matter_id, engine, engine_run_id);
```

Apply it through the core migration path after migration 011; it must remain safe on an upgraded v0.3.17 database.

- [ ] **Step 4: Define adapter DTOs**

Add:

```rust
pub struct EngineRunRegistration {
    pub engine: AgentEngine,
    pub engine_run_id: String,
    pub thread_id: String,
    pub matter_id: MatterId,
    pub parent_run_id: Option<Uuid>,
    pub continuation_action_id: Option<String>,
    pub model_id: Option<String>,
    pub checkpoint_id: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

pub struct EngineEventBatch {
    pub events: Vec<EngineEventInput>,
}

pub struct EngineStateInput {
    pub status: String,
    pub checkpoint_id: Option<String>,
    pub lease_owner: Option<String>,
    pub receipt_id: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}
```

Reject unknown metadata keys that are not on the explicit allowlist.

- [ ] **Step 5: Implement engine registration and lookup**

`POST /api/runs/engine` uses the same `MatterPrincipal` scope and server-owned ID rules as Pacgate run creation. It stores `authority_source=deerflow` and a canonical registration event. Lookup by engine run ID is scoped by tenant/matter and returns `404` on a principal that is not allowed to read it.

- [ ] **Step 6: Run adapter API tests**

Run:

```powershell
pwsh -NoProfile -File scripts\test-deerflow-run-plane-api.ps1
```

Expected: PASS for registration recovery, unique binding, scoped lookup, and restart-safe replay.

- [ ] **Step 7: Commit**

```powershell
git add pacgate-ai/migrations/012_deerflow_run_plane.sql pacgate-ai/crates/pacgate-tenant/src/lib.rs pacgate-ai/crates/pacgate-api/src/run_types.rs pacgate-ai/crates/pacgate-api/src/run_store.rs pacgate-ai/crates/pacgate-api/src/runs.rs pacgate-ai/crates/pacgate-api/src/lib.rs scripts/test-deerflow-run-plane-api.ps1
git commit -m "feat(runs): add deerflow engine adapter api"
```

### Task 2: Reconcile DeerFlow source state without guessing

**Files:**
- Modify: `pacgate-ai/crates/pacgate-api/src/run_store.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/run_types.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/runs.rs`
- Test: `pacgate-ai/crates/pacgate-api/src/runs.rs`
- Test: `scripts/test-deerflow-run-plane-api.ps1`

**Interfaces:**
- Consumes: `EngineStateInput` and persisted `AgentRunRecord`.
- Produces: `EngineStateResponse { public_status, engine_status, checkpoint_id, mismatch_recorded }`.

- [ ] **Step 1: Write the source-mismatch tests**

Add `deerflow_terminal_status_wins_as_authority` and `stale_pacgate_state_records_source_mismatch`. Start with Pacgate `running` plus DeerFlow `success` and a checkpoint. Assert:

```rust
assert_eq!(response.public_status, RunStatus::Completed);
assert!(response.mismatch_recorded);
assert_eq!(stored.engine_checkpoint_id, Some(checkpoint_id));
assert_event_type("CUSTOM");
assert_event_name("source_mismatch");
```

Also assert the adapter never mutates a checkpoint value into DeerFlow.

- [ ] **Step 2: Run the tests and verify failure**

Run:

```powershell
cargo test -p pacgate-api deerflow_terminal_status_wins_as_authority
```

Expected: FAIL because engine authority is not represented.

- [ ] **Step 3: Add an explicit status mapping**

Map native DeerFlow statuses:

```text
pending -> queued
running -> running
success -> completed
error -> failed
interrupted -> cancelled
interrupted_unknown -> interrupted_unknown
```

If Pacgate cannot transition to the observed source state by its normal graph, append `CUSTOM(source_mismatch)` with both safe status observations and set the projected `engine_status`/public status from DeerFlow.

- [ ] **Step 4: Persist terminal receipt/checkpoint identity**

On terminal state, bind `engine_checkpoint_id`, `receipt_id`, safe error code/message, `finished_at`, and model ID in the same transaction as the state event. A repeated snapshot with the same values is a no-op returning the previous result.

- [ ] **Step 5: Run reconciliation tests**

Run:

```powershell
cargo test -p pacgate-api deerflow_
pwsh -NoProfile -File scripts\test-deerflow-run-plane-api.ps1
```

Expected: PASS for native-status mapping, source mismatch, source-authoritative projection, and idempotent terminal snapshots.

- [ ] **Step 6: Commit**

```powershell
git commit -am "feat(runs): reconcile deerflow authority"
```

### Task 3: Implement the Python adapter boundary

**Files:**
- Create: `deploy/client-bundle/patches/pacgate-run-plane.py`
- Modify: `deploy/client-bundle/patches/pacgate-adapter-client.py`
- Create: `scripts/test-deerflow-run-plane-adapter.py`
- Test: `scripts/test-deerflow-run-plane-adapter.py`

**Interfaces:**
- Consumes: the existing `PacgateAdapterClient` authentication path, one DeerFlow `RunRecord`, one explicit Pacgate matter ID, optional parent/action metadata, and `PACGATE_RUN_PLANE_*` environment.
- Produces: `PacgateRunPlaneAdapter.register_run`, `publish_events`, `sync_state`, `ack_cancel`, and `should_abort`.

- [ ] **Step 1: Write failing Python unit tests**

Add `test_register_uses_explicit_matter_scope`, `test_scope_guess_is_rejected`, `test_engine_event_id_is_stable`, and `test_repeated_event_is_not_replayed`. Use a fake HTTP client and a fake DeerFlow record.

- [ ] **Step 2: Run the tests and verify failure**

Run:

```powershell
python scripts\test-deerflow-run-plane-adapter.py
```

Expected: FAIL because the adapter module is absent.

- [ ] **Step 3: Add the adapter class**

Create the adapter with:

```python
class PacgateRunPlaneAdapter:
    @classmethod
    def from_context(cls, *, config: Mapping[str, Any], record: RunRecord) -> PacgateRunPlaneAdapter | None: ...

    async def register_run(self) -> PublicRunBinding: ...
    async def publish_events(self, events: Sequence[EngineEventInput]) -> int: ...
    async def sync_state(self, state: EngineStateInput) -> EngineStateResponse: ...
    async def should_abort(self) -> bool: ...
    async def ack_cancel(self, outcome: Literal["cancelled", "interrupted_unknown"]) -> None: ...
```

`from_context` reads only an explicit allowlisted `config.context.pacgate_run_plane` object:

```json
{
  "matterId": "...",
  "parentRunId": "... or null",
  "continuationActionId": "... or null"
}
```

If absent, return `None`. If present but malformed, raise before the graph starts. Never infer a scope from thread name, project name, or tenant defaults.

- [ ] **Step 4: Reuse adapter authentication**

Extend `pacgate-adapter-client.py` only with the generic authenticated JSON request primitive and 401 re-login support needed by the adapter. Do not create or cache a second Pacgate JWT.

- [ ] **Step 5: Add deterministic source locators**

Generate engine event IDs from DeerFlow-native identity available at the boundary:

```text
deerflow:{engine_run_id}:{checkpoint_id_or_none}:{journal_generation}:{ordinal}:{event_type}
```

Use source receipt IDs and artifact paths where DeerFlow already supplies them; generated ordinals are adapter identity only, not claims of a provider-native event ID.

- [ ] **Step 6: Run adapter unit tests**

Run:

```powershell
python scripts\test-deerflow-run-plane-adapter.py
```

Expected: PASS for explicit scope, deterministic IDs, repeated-event deduplication, and 401 refresh reuse.

- [ ] **Step 7: Commit**

```powershell
git add deploy/client-bundle/patches/pacgate-run-plane.py deploy/client-bundle/patches/pacgate-adapter-client.py scripts/test-deerflow-run-plane-adapter.py
git commit -m "feat(deerflow): add pacgate run-plane client"
```

### Task 4: Hook registration and native cancellation into the worker

**Files:**
- Modify: `deploy/client-bundle/patches/deer-flow-worker.py`
- Modify: `scripts/test-deerflow-run-plane-adapter.py`

**Interfaces:**
- Consumes: `PacgateRunPlaneAdapter.from_context`, the existing `RunRecord.abort_event`, and `run_manager.set_status`.
- Produces: registered source run before graph execution and a cancellation poller tied to DeerFlow's native abort path.

- [ ] **Step 1: Write failing lifecycle tests**

Add `test_required_mode_registration_failure_aborts_run`, `test_shadow_mode_registration_failure_records_gap`, and `test_cancelling_projection_sets_abort_event`. Use a fake record and adapter without running LangGraph.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
python scripts\test-deerflow-run-plane-adapter.py
```

Expected: FAIL because the worker has no registration or abort bridge.

- [ ] **Step 3: Register after RunJournal construction and before side effects**

Inside `run_agent`, create the adapter immediately after the explicit run context and `RunRecord` are available. In `shadow` mode:

- registration failure records a sanitized `evidence_gap` log/metric and leaves native DeerFlow behavior intact;
- the adapter may retry on the next lifecycle boundary.

In `required` mode, registration failure terminates the run before graph preflight or tool execution and publishes a safe terminal error.

- [ ] **Step 4: Poll Pacgate cancellation**

At worker start, schedule a bounded polling task. When `should_abort()` observes `cancelling`, set `record.abort_action="interrupt"` and `record.abort_event.set()` through the existing native cancel path. Await the normal DeerFlow finalization and rollback/receipt logic; do not call `run_manager.set_status` directly from the poller.

- [ ] **Step 5: Acknowledge cancellation**

After native finalization, call `ack_cancel("cancelled")` for an acknowledged interrupt, or `"interrupted_unknown"` when the worker cannot prove the source-side cancellation completed.

- [ ] **Step 6: Run lifecycle tests**

Run:

```powershell
python scripts\test-deerflow-run-plane-adapter.py
```

Expected: PASS for mode behavior, native abort signaling, and terminal acknowledgement.

- [ ] **Step 7: Commit**

```powershell
git commit -am "feat(deerflow): bridge run admission and cancellation"
```

### Task 5: Project stream, checkpoint, and artifact events

**Files:**
- Modify: `deploy/client-bundle/patches/deer-flow-worker.py`
- Modify: `deploy/client-bundle/patches/pacgate-run-plane.py`
- Modify: `scripts/test-deerflow-run-plane-adapter.py`
- Modify: `scripts/test-deerflow-run-plane-api.ps1`

**Interfaces:**
- Consumes: each normalized root stream item, existing `RunJournal` state, selected checkpoint IDs, and `delivery_content`.
- Produces: ordered AG-UI lifecycle/text/tool/state/custom/artifact events and an authoritative terminal source-state snapshot.

- [ ] **Step 1: Write failing projection tests**

Add:

- `test_values_frame_projects_state_snapshot`
- `test_messages_frame_projects_text_with_stable_message_id`
- `test_custom_openui_frame_preserves_existing_source`
- `test_artifact_receipt_is_projected_as_reference`
- `test_subgraph_frame_is_not_misrepresented_as_root_state`

Assert fenced OpenUI already in the assistant message is unchanged while AG-UI `CUSTOM(openui)` is projected once when DeerFlow emits one.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
python scripts\test-deerflow-run-plane-adapter.py
```

Expected: FAIL because no DeerFlow stream projector exists.

- [ ] **Step 3: Add the event projector**

In `pacgate-run-plane.py`, implement pure `project_deerflow_event(mode, payload, source_id) -> list[EngineEventInput]`. Map:

```text
metadata -> RUN_STARTED
values -> STATE_SNAPSHOT/STATE_DELTA
messages -> TEXT_MESSAGE_START/CONTENT/END or TOOL_CALL_START/ARGS/END when native identity is present
custom.openui -> CUSTOM(openui)
updates/checkpoint -> STEP_STARTED/STEP_FINISHED and checkpoint reference
terminal receipt -> CUSTOM(artifact) + RUN_FINISHED/RUN_ERROR
```

Never infer tool completion from a later message name; unresolved identity becomes an explicit `evidence_gap` event.

- [ ] **Step 4: Publish at the existing stream boundary**

Modify `_publish_stream_item` to call the projector for root frames. Preserve the original `bridge.publish` behavior first; projection failure in `shadow` mode is logged and retried at journal flush. In `required` mode, a failed side-effect event publication stops before the next engine side-effect boundary and ends as `interrupted_unknown`.

Subgraph frames keep their namespace; they are not flattened into the root state snapshot.

- [ ] **Step 5: Sync artifacts and terminal state**

After `journal.flush()` and delivery receipt persistence, send `CUSTOM(artifact)` references for `produced_output_paths` and terminal `EngineStateInput`. Use `<receipt_id>:<artifact-path-digest>` as `source_ref_id`, so redelivery is idempotent. The adapter stores references and receipt IDs only; it does not open or upload artifact bytes.

- [ ] **Step 6: Run projection and API tests**

Run:

```powershell
python scripts\test-deerflow-run-plane-adapter.py
pwsh -NoProfile -File scripts\test-deerflow-run-plane-api.ps1
```

Expected: PASS with deduplicated lifecycle/text/state/OpenUI/artifact events and native source status.

- [ ] **Step 7: Commit**

```powershell
git commit -am "feat(deerflow): project native runs into agui journal"
```

### Task 6: Reconcile evidence gaps and worker restarts

**Files:**
- Modify: `deploy/client-bundle/patches/pacgate-run-plane.py`
- Modify: `deploy/client-bundle/patches/deer-flow-worker.py`
- Modify: `pacgate-ai/crates/pacgate-api/src/runs.rs`
- Test: `scripts/test-deerflow-run-plane-adapter.py`
- Test: `scripts/test-deerflow-run-plane-api.ps1`

**Interfaces:**
- Consumes: ordered engine run/journal snapshot, the adapter's pending-outbox state, and Pacgate's last persisted engine sequence.
- Produces: idempotent backfill and explicit `CUSTOM(evidence_gap)` events for unobservable ranges.

- [ ] **Step 1: Write failing recovery tests**

Add `test_retry_reconciles_events_after_network_gap`, `test_unrecoverable_gap_is_marked_not_complete`, and `test_worker_restart_reuses_same_engine_run_binding`.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
python scripts\test-deerflow-run-plane-adapter.py
```

Expected: FAIL because the adapter has no recovery cursor or gap marker.

- [ ] **Step 3: Add the projection cursor**

Track a per-run adapter cursor in memory and query Pacgate's latest accepted engine IDs on retry. Re-send batches in source order. Never infer absence from an exhausted batch if the DeerFlow journal reports a larger generation.

- [ ] **Step 4: Add explicit evidence gaps**

If replay cannot recover a frame, publish:

```json
{
  "type": "CUSTOM",
  "name": "evidence_gap",
  "fromSourceEventId": "...",
  "toSourceEventId": "...",
  "reason": "projection_unavailable"
}
```

Do not synthesize a missing state, text, tool result, or terminal event.

- [ ] **Step 5: Run restart tests**

Run:

```powershell
python scripts\test-deerflow-run-plane-adapter.py
pwsh -NoProfile -File scripts\test-deerflow-run-plane-api.ps1
```

Expected: PASS; restart reuses the same public binding, recovered ranges are exact, and unknown ranges remain visibly incomplete.

- [ ] **Step 6: Commit**

```powershell
git commit -am "fix(deerflow): reconcile run-plane projection gaps"
```

### Task 7: Package and configure the optional adapter

**Files:**
- Modify: `deploy/client-bundle/compose.prod.yaml`
- Modify: `deploy/client-bundle/compose.bundle.yaml`
- Modify: `deploy/client-bundle/.env.example`
- Modify: `scripts/package-bundle.ps1`
- Modify: `scripts/test-adapter-mount-parity.ps1`

**Interfaces:**
- Consumes: `pacgate-run-plane.py` and `PACGATE_RUN_PLANE_*` configuration.
- Produces: an upgrade-safe bind mount and packaged asset with default `shadow` mode.

- [ ] **Step 1: Write failing package/mount tests**

Extend `scripts/test-adapter-mount-parity.ps1` to assert the adapter is:

```text
./patches/pacgate-run-plane.py:/app/adapters/pacgate_deerflow_adapter/run_plane.py:ro
```

in both compose files and present in the packaged bundle. Assert `.env.example` defines:

```text
PACGATE_RUN_PLANE_DEERFLOW_MODE=shadow
PACGATE_RUN_PLANE_CANCEL_POLL_MS=1000
```

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
pwsh -NoProfile -File scripts\test-adapter-mount-parity.ps1
```

Expected: FAIL on missing mount, mode, and package asset.

- [ ] **Step 3: Add the mount and environment**

Bind-mount only the tracked adapter source, preserving the existing runtime Python image. Pass `PACGATE_API_URL`, the existing Pacgate service credentials, mode, and cancel poll interval through compose. Do not mount a rendered secret file or local cache.

- [ ] **Step 4: Add package allowlisting**

Package `patches/pacgate-run-plane.py` with the tracked client-bundle allowlist. Keep test-only Python files and generated `.env` files outside the client bundle.

- [ ] **Step 5: Run package/mount checks**

Run:

```powershell
pwsh -NoProfile -File scripts\test-adapter-mount-parity.ps1
pwsh -NoProfile -File scripts\package-bundle.ps1 -WhatIf
```

Expected: PASS and the dry-run archive includes exactly one tracked run-plane adapter.

- [ ] **Step 6: Commit**

```powershell
git commit -am "feat(deerflow): package run-plane adapter"
```

### Task 8: Verify a complete DeerFlow-backed journey

**Files:**
- Create: `scripts/test-deerflow-run-plane-e2e.ps1`
- Test: `scripts/test-deerflow-run-plane-e2e.ps1`

**Interfaces:**
- Consumes: a deployed v0.3.17+ dev stack with a scope-providing DeerFlow request, the adapter mounted in shadow mode, and the Task 2 API.
- Produces: evidence for register, live stream projection, disconnect/replay, native cancel, continuation linkage, artifact references, and terminal authority.

- [ ] **Step 1: Write the E2E contract**

The script must:

1. create a dedicated matter;
2. submit a DeerFlow run with `context.pacgate_run_plane.matterId`;
3. resolve the public Pacgate run by DeerFlow engine run ID;
4. disconnect after `RUN_STARTED`, then replay by `Last-Event-ID`;
5. cancel a second run and verify DeerFlow's native run becomes interrupted;
6. submit an explicit continuation with `parentRunId`;
7. assert no duplicated event sequence;
8. assert an OpenUI custom event or fenced-card transcript remains available;
9. assert the current frontend still receives its normal DeerFlow stream.

- [ ] **Step 2: Run the test and verify the expected pre-implementation failure**

Run:

```powershell
pwsh -NoProfile -File scripts\test-deerflow-run-plane-e2e.ps1
```

Expected: FAIL at public engine-run lookup or missing scope propagation.

- [ ] **Step 3: Run the complete adapter suite**

Run:

```powershell
python scripts\test-deerflow-run-plane-adapter.py
pwsh -NoProfile -File scripts\test-deerflow-run-plane-api.ps1
pwsh -NoProfile -File scripts\test-adapter-mount-parity.ps1
pwsh -NoProfile -File scripts\test-deerflow-run-plane-e2e.ps1
```

Expected: PASS with source authority, reconnect replay, native cancellation, continuation linkage, and no frontend regression.

- [ ] **Step 4: Commit E2E coverage**

```powershell
git add scripts/test-deerflow-run-plane-e2e.ps1
git commit -m "test(deerflow): cover run-plane round trip"
```

## Exit Criteria

Do not mark this plan complete until all of the following hold:

1. DeerFlow remains the only checkpoint/run authority for DeerFlow runs.
2. A DeerFlow run with explicit matter scope resolves to exactly one public Pacgate run.
3. Missing or malformed matter scope fails before scope guessing or graph execution.
4. A reconnect replays the same event sequence without restarting the DeerFlow run.
5. Pacgate cancellation drives the native DeerFlow abort path and not a status-only fiction.
6. A source mismatch is visible and retains DeerFlow authority.
7. Artifact references point to DeerFlow/Pacgate authoritative stores; bytes are not duplicated.
8. The existing frontend, OpenUI fence rendering, and ordinary DeerFlow stream remain healthy in the default configuration.
