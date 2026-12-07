# Pacgate Durable Run Plane Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace Pacgate's request-scoped AG-UI channel with a Postgres-backed, matter-scoped run and event plane that can execute AgentLoop work after disconnect, expose status, replay ordered events, cancel safely, continue immutably, and audit client actions.

**Architecture:** `pacgate-api` owns public run identity, leases, event journaling, and AG-UI serialization; `pacgate-agent` supplies identity-rich progress, cancellation boundaries, and dispatch-scope checks. A leased worker executes Pacgate runs, while all transports read the same persisted event sequence. DeerFlow and QM adapters consume the interfaces created here but are not implemented by this plan.

**Tech Stack:** Rust 2021, Tokio, Axum 0.7, SQLx/Postgres, AG-UI HTTP+SSE, Serde, UUID, SHA-256.

**Spec:** `docs/superpowers/specs/2026-12-07-ag-ui-background-run-plane-design.md`

## Global Constraints

- `PACGATE_AGUI_ENABLED=0` closes the public AG-UI stream route but does not disable internal run creation, leased execution, or event persistence.
- Every run and event operation is bound to one verified tenant, matter, principal, and actor.
- New public run IDs are server-owned; legacy `runId` values are treated only as `clientRunKey` values.
- Event replay is ordered by a per-run monotonic sequence used as the SSE `id:`.
- A continuation creates a new linked run; terminal parent runs remain immutable.
- Mutating tool calls are never blindly replayed after an unknown outcome.
- Cancellation is safe at model/tool round boundaries; phase 1 does not claim arbitrary provider interruption.
- Side-effect boundaries require the corresponding journal event to commit before work proceeds.
- Event rows contain replay-safe fields only; hidden reasoning and raw provider payloads are forbidden.
- DeerFlow remains an observed engine in this plan; this plan implements the Pacgate AgentLoop executor only.
- Preserve the existing chat and fenced-OpenUI transports.

## Review Focus

1. Two concurrent requests with the same `clientRunKey` must return the same run without executing twice, while the same key with a different tenant, matter, or principal must return `409` without exposing the existing row. Add a transaction-level test in Task 3.
2. A crash after a mutating `TOOL_CALL_START` but before `TOOL_CALL_END` must yield `interrupted_unknown`; it must not dispatch that operation again. Add the stale-lease recovery test in Task 6.
3. A database write failure before a model or tool side effect must stop execution; a lossy `try_send` replacement is not acceptable. Add the fail-closed event-sink test in Task 5.
4. A model-supplied document or matter ID from another matter must be rejected by dispatch even when admission succeeded. Add a cross-matter tool test in Task 4.
5. A caller that receives no events must still be unable to infer a run in another matter through status, replay, cancel, action, or idempotency endpoints. Add route-level scope tests in Tasks 3 and 8.

---

## File Structure

- `pacgate-ai/migrations/011_agent_run_plane.sql`
  - Run, ordered event, and artifact-reference schema plus the indexes and constraints that make leases, deduplication, and ordered replay safe.
- `pacgate-ai/crates/pacgate-tenant/src/lib.rs`
  - Applies the run-plane migration with the other core, non-pgvector schema.
- `pacgate-ai/crates/pacgate-core/src/lib.rs`
  - Adds the optional document-to-matter ownership lookup required for dispatch-time scope checks.
- `pacgate-ai/crates/pacgate-docx/src/store.rs`
  - Implements the document ownership lookup against Postgres.
- `pacgate-ai/crates/pacgate-agent/src/lib.rs`
  - Defines durable agent event identity, cancellation boundaries, immutable dispatch context, and a fallible asynchronous event-sink trait.
- `pacgate-ai/crates/pacgate-agent/Cargo.toml`
  - Adds the existing workspace SHA-256 dependency used for deterministic operation and payload digests.
- `pacgate-ai/crates/pacgate-api/src/run_types.rs`
  - Public and internal run DTOs, status transitions, event redaction classes, and idempotency/action inputs.
- `pacgate-ai/crates/pacgate-api/src/run_store.rs`
  - All run, event, lease, operation, continuation, and artifact SQL.
- `pacgate-ai/crates/pacgate-api/src/run_worker.rs`
  - Leased Pacgate AgentLoop executor and restart recovery.
- `pacgate-ai/crates/pacgate-api/src/runs.rs`
  - Authenticated JSON lifecycle and action handlers.
- `pacgate-ai/crates/pacgate-api/src/agui.rs`
  - Compatibility AG-UI admission plus SSE projection from persisted events.
- `pacgate-ai/crates/pacgate-api/src/state.rs`
- `pacgate-ai/crates/pacgate-api/src/main.rs`
- `pacgate-ai/crates/pacgate-api/src/lib.rs`
  - Wires the store, worker, and routes into the existing application.
- `pacgate-ai/crates/pacgate-api/tests/run_plane.rs`
  - Postgres-gated contract tests for migration, transaction, lease, replay, and scope invariants.
- `pacgate-ai/crates/pacgate-agent/src/lib.rs` tests
- `pacgate-ai/crates/pacgate-api/src/agui.rs` tests
  - Focused unit tests for event identity, mapping, SSE `id:`, and route exposure.

### Task 1: Add the durable run schema

**Files:**
- Create: `pacgate-ai/migrations/011_agent_run_plane.sql`
- Modify: `pacgate-ai/crates/pacgate-tenant/src/lib.rs`
- Create: `pacgate-ai/crates/pacgate-api/tests/run_plane.rs`
- Test: `pacgate-ai/crates/pacgate-api/tests/run_plane.rs`

**Interfaces:**
- Consumes: existing `tenants`, `matters`, `users`, and `documents` tables.
- Produces: `agent_runs`, `agent_run_events`, and `agent_run_artifacts` with constraints used by `RunStore` in Task 3.

- [ ] **Step 1: Write the failing schema contract test**

Add ignored Postgres tests named `migration_creates_run_plane_tables` and `event_sequence_and_engine_event_are_unique`. Assert that:

```rust
assert_eq!(run_statuses, ["queued", "running", "cancelling", "completed", "failed", "cancelled", "interrupted_unknown"]);
assert!(run_id_sequence_unique);
assert!(engine_event_id_unique_per_run);
```

Also assert one event cannot reference a different tenant or matter than its run.

- [ ] **Step 2: Run the schema tests and verify failure**

Run:

```powershell
cargo test -p pacgate-api --test run_plane migration_creates_run_plane_tables -- --ignored
```

Expected: FAIL because `011_agent_run_plane.sql` and the tables do not exist.

- [ ] **Step 3: Create migration 011**

Create `011_agent_run_plane.sql` with these exact persisted identities and state:

```text
agent_runs:
id UUID, tenant_id UUID, matter_id UUID, principal_kind TEXT,
principal_id TEXT, actor_user_id UUID NULL, thread_id TEXT,
parent_run_id UUID NULL, client_run_key TEXT NULL, engine TEXT,
engine_run_id TEXT NULL, engine_checkpoint_id TEXT NULL,
authority_source TEXT, status TEXT, engine_status TEXT NULL,
model_id TEXT NULL, input_event_id TEXT NULL, input_payload JSONB,
dispatch_context JSONB,
lease_owner TEXT NULL, lease_expires_at TIMESTAMPTZ NULL,
last_event_sequence BIGINT DEFAULT 0, error_code TEXT NULL,
error_message TEXT NULL, created_at/started_at/finished_at TIMESTAMPTZ,
updated_at TIMESTAMPTZ
```

Add tenant/matter foreign keys, `parent_run_id -> agent_runs(id)`, a check-constrained state set, and a partial uniqueness rule for non-null `client_run_key` scoped by `(tenant_id, matter_id, principal_id)`.

Create `agent_run_events` with `run_id`, `sequence`, `type`, `payload JSONB`, `created_at`, nullable `engine_event_id`, nullable `operation_id`, `event_source`, and `redaction_class`. Add primary uniqueness on `(run_id, sequence)` and conditional uniqueness on `(run_id, engine_event_id)`.

Create `agent_run_artifacts` as references with `run_id`, nullable `source_ref_id`, `document_id` or `artifact_uri`, `purpose`, `state`, and `lineage JSONB`; never copy artifact bytes into the table. Add conditional uniqueness on `(run_id, source_ref_id)` so repeated native receipt/artifact delivery is a no-op.

- [ ] **Step 4: Wire migration 011 into the core migrator**

Add migration 011 after migration 008 in `pacgate_tenant::run_migrations`. Keep it independent of pgvector and make the migration idempotent.

- [ ] **Step 5: Run the schema tests and verify success**

Run:

```powershell
cargo test -p pacgate-api --test run_plane migration_ -- --ignored
```

Expected: PASS against a migrated Postgres database; duplicate sequence and engine IDs are rejected.

- [ ] **Step 6: Commit**

```powershell
git add pacgate-ai/migrations/011_agent_run_plane.sql pacgate-ai/crates/pacgate-tenant/src/lib.rs pacgate-ai/crates/pacgate-api/tests/run_plane.rs
git commit -m "feat(runs): add durable run schema"
```

### Task 2: Define run identities and durable agent events

**Files:**
- Modify: `pacgate-ai/crates/pacgate-agent/src/lib.rs`
- Modify: `pacgate-ai/crates/pacgate-agent/Cargo.toml`
- Test: `pacgate-ai/crates/pacgate-agent/src/lib.rs`

**Interfaces:**
- Consumes: `ToolCall.id`, Pacgate public run ID, immutable matter ID, and the existing progress callback.
- Produces: `AgentRunContext`, `AgentEventEnvelope`, `AgentEventSink`, and `RunCancellation` for Task 5.

- [ ] **Step 1: Write failing identity and scope-context tests**

Add tests named `durable_events_keep_model_tool_identity` and `operation_id_is_stable_for_one_run_and_call`. Assert:

```rust
assert_eq!(event.tool_call_id, model_call.id);
assert_eq!(event.engine_event_id, format!("{}:{}", context.run_id, model_call.id));
assert_eq!(
    event.operation_id,
    context.operation_id("round-2", "edit_document", &model_call.arguments)
);
assert_eq!(event.round_id, "round-2");
assert_eq!(event.matter_id, context.matter_id);
```

- [ ] **Step 2: Run the agent tests and verify failure**

Run:

```powershell
cargo test -p pacgate-agent durable_events_keep_model_tool_identity
```

Expected: FAIL because current `AgentEvent` carries names and an ordinal only.

- [ ] **Step 3: Add the durable event and control contracts**

Add:

```rust
pub struct AgentRunContext {
    pub run_id: Uuid,
    pub matter_id: MatterId,
}

#[derive(Clone, Debug)]
pub struct AgentEventEnvelope {
    pub engine_event_id: String,
    pub matter_id: MatterId,
    pub round_id: String,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub operation_id: Option<String>,
    pub argument_digest: Option<String>,
    pub result_digest: Option<String>,
    pub kind: AgentEventKind,
}

#[async_trait]
pub trait AgentEventSink: Send + Sync {
    async fn append(&self, event: AgentEventEnvelope) -> Result<()>;
}

#[async_trait]
pub trait RunCancellation: Send + Sync {
    async fn stop_requested(&self) -> Result<bool>;
}
```

Preserve the existing `AgentEvent` and `run_with_router_and_progress` for ordinary chat streaming. Add a new durable entry:

```rust
pub async fn run_with_router_and_control(
    &self,
    router: &Arc<LlmRouter>,
    history: Vec<AgentMessage>,
    user_message: &str,
    persona_prompt: Option<&str>,
    context: &AgentRunContext,
    sink: &dyn AgentEventSink,
    cancellation: &dyn RunCancellation,
) -> Result<AgentTurnResult>
```

Persist `RoundStart`, `ToolArgs`, `ToolStart`, `ToolEnd`, and `RoundEnd` before the next side-effecting call. Check cancellation before each model round and before each tool dispatch. Do not call provider cancellation while a model/tool request is already in flight.

- [ ] **Step 4: Add stable operation and digest helpers**

Implement:

```rust
AgentRunContext::operation_id(
    round_id: &str,
    tool_name: &str,
    arguments: &serde_json::Value,
) -> String
```

as a deterministic run-scoped SHA-256 value. Use canonical JSON arguments and safe result payloads; include the round ID and tool name, but do not include a provider-generated tool call ID, timestamp, or connection-local ordinal.

- [ ] **Step 5: Run the agent event tests**

Run:

```powershell
cargo test -p pacgate-agent durable_events_keep_model_tool_identity
cargo test -p pacgate-agent operation_id_is_stable_for_one_run_and_call
```

Expected: PASS with stable source, operation, round, and tool identities.

- [ ] **Step 6: Commit**

```powershell
git commit -am "feat(agent): add durable run event contracts"
```

### Task 3: Implement the SQLx run store and lifecycle API

**Files:**
- Create: `pacgate-ai/crates/pacgate-api/src/run_types.rs`
- Create: `pacgate-ai/crates/pacgate-api/src/run_store.rs`
- Create: `pacgate-ai/crates/pacgate-api/src/runs.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/state.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/main.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/lib.rs`
- Modify: `pacgate-ai/crates/pacgate-api/tests/integration.rs`
- Test: `pacgate-ai/crates/pacgate-api/tests/run_plane.rs`

**Interfaces:**
- Consumes: Task 1 schema and `MatterPrincipal`.
- Produces:
  - `RunStore::create_or_recover(CreateRun) -> RunRecord`
  - `RunStore::get_scoped(run_id, principal, matter) -> RunRecord`
  - `RunStore::list_events(run_id, after_sequence) -> Vec<StoredRunEvent>`
  - `RunStore::request_cancel(run_id) -> RunRecord`
  - `POST /api/runs`, `GET /api/runs/:id`, `GET /api/runs/:id/events`, `POST /api/runs/:id/cancel`, and `POST /api/runs/:id/continue`.

- [ ] **Step 1: Write failing idempotency and scope tests**

Add `same_client_key_recovers_without_a_second_run`, `conflicting_client_key_returns_conflict_without_row_disclosure`, and `matter_b_cannot_read_cancel_or_continue_matter_a_run`. Assert HTTP `409` for the conflicting key and `404` for every cross-matter lookup.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
cargo test -p pacgate-api --test run_plane client_key -- --ignored
```

Expected: FAIL because `RunStore` and `/api/runs` do not exist.

- [ ] **Step 3: Define run types and transitions**

In `run_types.rs`, define serializable:

```rust
CreateRunInput { thread_id, client_run_key, engine, matter_id, model_id, input, forwarded_props }
CreateRunResponse { run_id, thread_id, status, events_url }
RunStatus
RunRecord
ContinueRunInput { thread_id, action_id, action_payload, client_run_key }
CancelRunResponse { run_id, status }
```

Define one transition function owned by the server. `queued -> running -> cancelling|completed|failed|interrupted_unknown|cancelled` is allowed; `cancelling -> cancelled|failed|interrupted_unknown`; terminal states cannot transition.

- [ ] **Step 4: Implement `RunStore`**

Use transactions for create-or-recover, append-with-sequence allocation, lease claim/release, status transitions, continuation insertion, and artifact references.

`append` must perform:

```rust
UPDATE agent_runs SET last_event_sequence = last_event_sequence + 1 ...
INSERT INTO agent_run_events (...) VALUES (...)
```

in one transaction, with an `ON CONFLICT (run_id, engine_event_id) DO NOTHING` path that returns the already persisted event. No event sequence is accepted from a caller.

- [ ] **Step 5: Add authenticated lifecycle handlers**

Wire `/api/runs` and `/api/runs/:id` handlers on the protected router. All handlers use `MatterPrincipal`, call `tenant()`, parse and verify matter scope before querying status, and deliberately return `404` for an existing run outside the principal's matter scope.

`POST /api/agui/run` will consume `RunStore::create_or_recover` in Task 7; this task leaves its protocol adapter unchanged except for compiling against the new state.

Create, continue, and cancel operations append idempotent `CUSTOM(audit_ref)` records with action, actor subject, safe run IDs, and no request body. These are persisted through the same transaction as the lifecycle mutation.

Construct `Arc<RunStore>` in `main.rs` and in each `AppState` literal under `tests/integration.rs`; this keeps the existing integration harness compiling before Task 6 starts the worker.

- [ ] **Step 6: Run lifecycle/store tests**

Run:

```powershell
cargo test -p pacgate-api --test run_plane run_ -- --ignored
```

Expected: PASS for recoverable idempotency, conflict privacy, scoped reads, terminal immutability, and append sequencing.

- [ ] **Step 7: Commit**

```powershell
git add pacgate-ai/crates/pacgate-api/src/run_types.rs pacgate-ai/crates/pacgate-api/src/run_store.rs pacgate-ai/crates/pacgate-api/src/runs.rs pacgate-ai/crates/pacgate-api/src/state.rs pacgate-ai/crates/pacgate-api/src/lib.rs pacgate-ai/crates/pacgate-api/tests/run_plane.rs
git commit -m "feat(runs): add scoped lifecycle store and routes"
```

### Task 4: Enforce immutable matter scope at tool dispatch

**Files:**
- Modify: `pacgate-ai/crates/pacgate-core/src/lib.rs`
- Modify: `pacgate-ai/crates/pacgate-docx/src/store.rs`
- Modify: `pacgate-ai/crates/pacgate-agent/src/lib.rs`
- Test: `pacgate-ai/crates/pacgate-agent/src/lib.rs`

**Interfaces:**
- Consumes: `AgentRunContext` from Task 2 and the Task 2 operation identity.
- Produces: `ToolDispatchContext`, `DocumentStore::matter_for_document`, and `ToolDispatcher::dispatch_in_run`.

- [ ] **Step 1: Write failing matter-scope tests**

Add tests named `explicit_other_matter_id_is_refused` and `document_from_other_matter_is_refused_before_store_read`. Assert the dispatcher returns `is_error=true`, contains `matter scope violation`, and that the backing store's read/edit counter stays at zero.

- [ ] **Step 2: Run the tests and verify failure**

Run:

```powershell
cargo test -p pacgate-agent matter_scope
```

Expected: FAIL because tool calls are currently dispatched without an immutable matter check.

- [ ] **Step 3: Add the ownership lookup**

Add this default-fail-closed method to `DocumentStore`:

```rust
async fn matter_for_document(&self, id: &DocumentId) -> Result<Option<MatterId>> {
    Ok(None)
}
```

Implement it in `FsDocumentStore` with a tenant-safe query. Test doubles that participate in scoped runs return their configured ownership; ordinary legacy tests may retain the default.

- [ ] **Step 4: Add `dispatch_in_run`**

Define:

```rust
pub struct ToolDispatchContext {
    pub run_id: Uuid,
    pub matter_id: MatterId,
    pub operation_id: String,
}

pub async fn dispatch_in_run(
    &self,
    call: &ToolCall,
    context: &ToolDispatchContext,
) -> ToolResult
```

Before dispatch, reject a tool argument containing a different `matter_id`. For `document_id` and each `document_ids` item, call `matter_for_document` and refuse absent/mismatched ownership. Do not relax scope checks for read-only tool calls.

Add `is_mutating_tool(name: &str) -> bool`; classify `generate_docx`, `edit_document`, and `replicate_document` as mutating. Task 6 uses this classification to decide whether an uncertain recovered operation may be retried.

- [ ] **Step 5: Use the scoped dispatcher in the durable run method**

Change only `run_with_router_and_control` from Task 2 to call `dispatch_in_run`. Keep legacy chat calls on `dispatch` so this task does not alter existing chat behavior.

- [ ] **Step 6: Run matter-scope tests**

Run:

```powershell
cargo test -p pacgate-agent matter_scope
cargo test -p pacgate-docx matter_for_document
```

Expected: PASS and both forbidden operations report zero dispatches.

- [ ] **Step 7: Commit**

```powershell
git commit -am "fix(agent): enforce run matter scope at dispatch"
```

### Task 5: Persist AgentLoop events fail-closed

**Files:**
- Modify: `pacgate-ai/crates/pacgate-agent/src/lib.rs`
- Create: `pacgate-ai/crates/pacgate-api/src/run_events.rs`
- Modify: `pacgate-ai/crates/pacgate-api/Cargo.toml`
- Test: `pacgate-ai/crates/pacgate-api/src/run_events.rs`

**Interfaces:**
- Consumes: Task 2 `AgentEventSink` and Task 3 `RunStore::append`.
- Produces: `RunEventSink` implementing `AgentEventSink` and normalized `RunEventDraft` mapping.

- [ ] **Step 1: Write failing event-sink and mapping tests**

Add tests named `append_failure_stops_before_tool_dispatch`, `tool_events_share_stable_id`, and `internal_payload_never_becomes_replayable`. Use a failing sink and a deterministic tool dispatcher. Assert the tool counter is zero when the sink rejects `TOOL_CALL_START`.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
cargo test -p pacgate-api append_failure_stops_before_tool_dispatch
```

Expected: FAIL because no durable sink is wired through AgentLoop.

- [ ] **Step 3: Implement AG-UI event mapping**

Create `run_events.rs` with:

```rust
pub struct RunEventDraft {
    pub run_id: Uuid,
    pub kind: String,
    pub payload: serde_json::Value,
    pub engine_event_id: Option<String>,
    pub operation_id: Option<String>,
    pub event_source: RunEventSource,
    pub redaction_class: RunEventRedaction,
}

pub struct RunEventSink {
    pub run_id: Uuid,
    pub store: Arc<RunStore>,
}
```

Map round/tool/final AgentLoop events to the existing AG-UI names plus stable `toolCallId`, `stepName`, `operationId`, and redacted digests. `RunEventSink::append` returns an error on a failed DB write; `run_with_router_and_control` propagates it before dispatch.

Emit `TOOL_CALL_ARGS` with a classified replay-safe argument payload or, for sensitive calls, an argument digest and explicit `arguments_redacted: true`. `STEP_FINISHED` is emitted from the durable `RoundEnd` event.

- [ ] **Step 4: Persist text and terminal output**

The Pacgate worker may coalesce assistant text, but `TEXT_MESSAGE_CONTENT` must be persisted before a terminal `RUN_FINISHED` row. Terminal `RUN_ERROR` messages contain a sanitized error code and operator-safe message, not a stack trace or provider request.

- [ ] **Step 5: Run the event sink tests**

Run:

```powershell
cargo test -p pacgate-api event_sink
cargo test -p pacgate-agent append_failure
```

Expected: PASS; a failed `TOOL_CALL_START` write prevents the side effect and replay never exposes `internal` payloads.

- [ ] **Step 6: Commit**

```powershell
git add pacgate-ai/crates/pacgate-api/src/run_events.rs pacgate-ai/crates/pacgate-agent/src/lib.rs pacgate-ai/crates/pacgate-api/Cargo.toml
git commit -m "feat(runs): persist agent events fail closed"
```

### Task 6: Add the leased Pacgate worker and restart recovery

**Files:**
- Create: `pacgate-ai/crates/pacgate-api/src/run_worker.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/main.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/state.rs`
- Test: `pacgate-ai/crates/pacgate-api/tests/run_plane.rs`

**Interfaces:**
- Consumes: `RunStore`, `AgentLoop`, `RunEventSink`, and `RunCancellation`.
- Produces: `RunWorker::run()` plus leased `queued/running` execution and recovery decisions.

- [ ] **Step 1: Write failing lease and restart tests**

Add:

- `expired_run_is_claimed_by_only_one_worker`
- `mutating_call_without_end_event_becomes_interrupted_unknown`
- `committed_mutating_call_is_not_replayed`
- `cancel_requested_before_next_round_marks_cancelled`

Use a test executor that can stop immediately after persisting `TOOL_CALL_START`.

- [ ] **Step 2: Run the recovery tests and verify failure**

Run:

```powershell
cargo test -p pacgate-api --test run_plane expired_run -- --ignored
```

Expected: FAIL because no lease claimer exists.

- [ ] **Step 3: Implement lease ownership**

`RunStore::claim_next(worker_id, lease_ttl)` uses `FOR UPDATE SKIP LOCKED` and claims one row whose status is `queued`, or whose `running`/`cancelling` lease expired. `heartbeat` renews only when `lease_owner` still matches. A mismatched owner stops the worker rather than writing terminal state.

- [ ] **Step 4: Implement `RunWorker::run`**

Construct a `RunEventSink` for the claimed run, deserialize the persisted canonical input, perform `router_for_tenant`, and invoke `AgentLoop::run_with_router_and_control`.

Cancellation is polled from the row by `RunStoreCancellation`. Before any mutating tool dispatch, query `RunStore::committed_operation_result(run_id, operation_id)`. If an end event exists, reuse its replay-safe committed result; if the lease was recovered after a start with no end, mark `interrupted_unknown` and stop. A read-only or pure model call with no committed side effect may be retried.

- [ ] **Step 5: Start the worker with the API process**

Spawn one bounded worker loop from `main.rs` after state construction. The loop reads `PACGATE_RUN_WORKER_POLL_MS` with a documented default and never depends on an active SSE receiver.

- [ ] **Step 6: Run worker recovery tests**

Run:

```powershell
cargo test -p pacgate-api --test run_plane lease -- --ignored
cargo test -p pacgate-api --test run_plane interrupted_unknown -- --ignored
```

Expected: PASS for one-owner claiming, heartbeat fencing, committed-operation reuse, unknown-outcome refusal, and boundary-safe cancellation.

- [ ] **Step 7: Commit**

```powershell
git add pacgate-ai/crates/pacgate-api/src/run_worker.rs pacgate-ai/crates/pacgate-api/src/main.rs pacgate-ai/crates/pacgate-api/src/state.rs pacgate-ai/crates/pacgate-api/tests/run_plane.rs
git commit -m "feat(runs): execute pacgate runs on leased workers"
```

### Task 7: Serve AG-UI from the persisted journal

**Files:**
- Modify: `pacgate-ai/crates/pacgate-api/src/agui.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/run_store.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/run_types.rs`
- Test: `pacgate-ai/crates/pacgate-api/src/agui.rs`
- Test: `pacgate-ai/crates/pacgate-api/tests/run_plane.rs`

**Interfaces:**
- Consumes: `RunStore::create_or_recover` and `RunStore::list_events`.
- Produces: `POST /api/agui/run`, `GET /api/runs/:id/events`, SSE `id:` values, and `Last-Event-ID` replay.

- [ ] **Step 1: Replace the non-resumption test with failing replay tests**

Delete the assertion that forbids `Last-Event-ID`. Add `sse_event_uses_persisted_sequence_as_id`, `replay_starts_after_last_event_id`, `reconnect_does_not_restart_run`, and `disabled_agui_does_not_disable_worker`.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
cargo test -p pacgate-api agui_replay
```

Expected: FAIL because SSE events currently have no `id:` and no journal reader.

- [ ] **Step 3: Convert AG-UI admission to create-or-recover**

Make `RunAgentInput.run_id` optional and reinterpret a supplied value as `client_run_key`. Resolve `forwardedProps.matterId` before create. `POST /api/agui/run` creates a `queued` Pacgate run, appends initial `RUN_STARTED`/state/OpenUI events through `RunEventSink`, and immediately streams the persisted journal.

- [ ] **Step 4: Add journal streaming**

Implement a polling/broadcast stream that first fetches rows after the `Last-Event-ID` header, emits `Event::id(sequence).event(kind).data(payload)`, and continues for active runs. The SSE task never owns or cancels execution. Keep-alives contain no event sequence.

`GET /api/runs/:id/events` is the replay endpoint. It accepts `Last-Event-ID` and the optional exact `after` query for non-browser clients. A live stream ends only at a terminal event or client disconnect.

The replay client supplies `X-Pacgate-Replay-Id`. Before reading the replay range, the handler appends one idempotent `CUSTOM(audit_ref)` event for that replay session; retries carrying the same header return the same sequence.

- [ ] **Step 5: Verify disconnect and replay**

Run:

```powershell
cargo test -p pacgate-api agui_replay
cargo test -p pacgate-api --test run_plane reconnect -- --ignored
```

Expected: PASS; dropping the receiver leaves the run running, and reconnect returns the exact missing sequence once.

- [ ] **Step 6: Commit**

```powershell
git commit -am "feat(agui): stream durable replayable events"
```

### Task 8: Audit navigation and harden public run surfaces

**Files:**
- Modify: `pacgate-ai/crates/pacgate-api/src/runs.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/run_events.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/error.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/lib.rs`
- Modify: `pacgate-ai/crates/pacgate-api/Cargo.toml`
- Test: `pacgate-ai/crates/pacgate-api/src/runs.rs`

**Interfaces:**
- Consumes: a client-generated `action_id`, source run ID, destination URL, and verified principal.
- Produces: idempotent `POST /api/runs/:id/actions/open-url` returning an opaque audit reference; the endpoint never navigates or asks the model to act.

- [ ] **Step 1: Write failing URL/action tests**

Add `open_url_records_only_safe_origin_path_and_digest`, `unsafe_open_url_is_rejected`, `open_url_action_id_is_idempotent`, and `cross_matter_action_returns_not_found`.

Assert the event contains:

```json
{
  "type": "CUSTOM",
  "name": "openui_action",
  "actionId": "...",
  "actor": "...",
  "actionType": "open_url",
  "origin": "https://example.test",
  "path": "/matter/123",
  "urlDigest": "sha256:..."
}
```

Assert no query, fragment, or full URL is persisted.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
cargo test -p pacgate-api open_url_action
```

Expected: FAIL because the action route does not exist.

- [ ] **Step 3: Implement URL validation and audited persistence**

Accept only absolute `http`/`https` URLs. The frontend must resolve an allowed same-site absolute path against `window.location.origin` before calling this endpoint. Reject protocol-relative, `javascript:`, `data:`, credential-bearing, and malformed URLs. Persist a SHA-256 digest of the exact validated URL and store only origin/path plus the opaque `action_id`.

- [ ] **Step 4: Make action recording idempotent and fail closed**

Use `action_id` as `engine_event_id` with source `client`. On database failure return `503`; clients must not navigate because no audit event was persisted. An identical retry returns the prior audit reference; a reused ID with another URL or action type returns `409`.

- [ ] **Step 5: Add route-wide `no-store` and private-caching headers**

Run/event/status responses must remain non-cacheable. Do not expose an existing run ID in a 403; scoped misses are `404`.

- [ ] **Step 6: Run focused and full API checks**

Run:

```powershell
cargo test -p pacgate-api open_url_action
cargo test -p pacgate-agent
cargo test -p pacgate-api --lib
cargo check -p pacgate-api
```

Expected: PASS with no AG-UI/AgentLoop type regressions and no new compiler warnings.

- [ ] **Step 7: Commit**

```powershell
git commit -am "feat(runs): audit client open-url actions"
```

### Task 9: Apply run-event retention without erasing authority

**Files:**
- Modify: `pacgate-ai/crates/pacgate-api/src/run_store.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/run_worker.rs`
- Modify: `pacgate-ai/crates/pacgate-api/src/state.rs`
- Test: `pacgate-ai/crates/pacgate-api/tests/run_plane.rs`

**Interfaces:**
- Consumes: terminal run age, `last_event_sequence`, artifact references, and a configured retention horizon.
- Produces: `RunStore::prune_terminal_events(before) -> RetentionResult`.

- [ ] **Step 1: Write failing retention tests**

Add `active_run_events_are_never_pruned`, `terminal_events_older_than_30_days_are_pruned`, and `retention_preserves_status_and_artifact_references`.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
cargo test -p pacgate-api --test run_plane retention -- --ignored
```

Expected: FAIL because no retention operation exists.

- [ ] **Step 3: Implement bounded terminal pruning**

Add:

```rust
pub struct RetentionResult {
    pub runs_examined: u64,
    pub events_deleted: u64,
}
```

Delete events only for terminal runs whose `finished_at` is older than `PACGATE_RUN_EVENT_RETENTION_DAYS`, default `30`. Preserve the `agent_runs` terminal row, `last_event_sequence`, and all artifact references. Keep the terminal event until the retention window expires.

- [ ] **Step 4: Schedule one bounded retention pass**

The Pacgate worker invokes one pass per process day with a fixed batch limit. Never prune from an HTTP request path, and log counts plus duration without run input or event payloads.

- [ ] **Step 5: Run retention and full core checks**

Run:

```powershell
cargo test -p pacgate-api --test run_plane retention -- --ignored
cargo test -p pacgate-agent
cargo test -p pacgate-api --lib
cargo check -p pacgate-api
```

Expected: PASS; active runs are untouched, terminal authority remains queryable, and replay-only rows age out after 30 days.

- [ ] **Step 6: Commit**

```powershell
git commit -am "feat(runs): retain bounded event history"
```

## Exit Criteria

Do not mark this plan complete until all of the following pass:

1. `POST /api/runs` returns a server-owned run and the first event is durable before HTTP completion.
2. `/api/runs/:id/events` replays after `Last-Event-ID` without duplicates.
3. A browser/client disconnect does not cancel Pacgate work.
4. A process restart either resumes a recoverable lease or marks uncertain mutating work `interrupted_unknown`.
5. `TOOL_CALL_START/END` IDs, `operation_id`, and digest fields are stable on replay.
6. A model-generated cross-matter ID never reaches the document/workflow store.
7. The OpenUI `CUSTOM` event survives replay.
8. `PACGATE_AGUI_ENABLED=0` produces 404 on AG-UI stream entry while lifecycle workers continue.
9. Existing `/api/chat` and ordinary DeerFlow/OpenUI flows pass their targeted regression suites.
