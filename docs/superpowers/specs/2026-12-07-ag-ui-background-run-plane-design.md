# AG-UI background run plane for Pacgate

## Intent

Adopt AG-UI as Pacgate's backend event and control contract without making it a
frontend framework or replacing OpenUI. The first durable boundary is a
matter-scoped run plane in `pacgate-api` that can execute, persist, inspect,
cancel, replay, and continue agent runs behind an AG-UI transport.

This is needed because the current `/api/agui/run` route is a correct protocol
trial, not yet a background system. It creates an in-memory channel, spawns a
Tokio task, and streams events until the request ends. There is no durable run
record, event sequence, status lookup, replay, or reconnect contract. AG-UI can
support Pacgate's longer-lived workflows only when the execution lifecycle is
owned by the backend rather than by one SSE response.

## Recommendation

Build a durable **run/event plane** at the Pacgate API boundary and expose AG-UI
as one view over that plane.

Keep three separate concerns:

1. **Execution engines**
   - Pacgate `AgentLoop`
   - DeerFlow/LangGraph
   - QM's agent runtime
2. **Pacgate run plane**
   - Matter-scoped run identity
   - Durable state and event journal
   - Cancel, continue, inspect, and replay
3. **Presentation and wire protocols**
   - AG-UI event envelope and SSE replay
   - OpenUI declarative UI payloads
   - Existing DeerFlow frontend transport during migration

The selected architecture is:

```text
browser / SDK / QM / automation
        |
        v
Pacgate Run Gateway
  POST /runs
  GET /runs/:id
  GET /runs/:id/events
  POST /runs/:id/cancel
  POST /runs/:id/continue
        |
        v
Run Coordinator + durable event sink
        |
        +--> Pacgate AgentLoop adapter
        |
        +--> DeerFlow checkpoint/run adapter
        |
        `--> QM adapter
        |
        v
Postgres run store
  agent_runs
  agent_run_events
  agent_run_artifacts
        |
        v
AG-UI event stream
  lifecycle + state + tools + text + OpenUI CUSTOM
```

## Resolved architectural calls

These calls close the material ambiguities found during the first builder
review.

### Engine state is authoritative; Pacgate is the index

For `engine=deerflow`, DeerFlow remains authoritative for execution status,
checkpoint identity, lease ownership, and terminal outcome. Pacgate owns the
cross-engine run record and public event journal, but it must not mutate
DeerFlow state by guessing from a stale journal row. A mismatch is a durable
`source_mismatch` finding with explicit adapter repair; it is not silently
reconciled by overwriting either side.

For `engine=pacgate`, `agent_runs` is authoritative because the Pacgate worker
has no stronger native run store today.

### Continue creates a linked run

A continuation is a new Pacgate run ID linked to:

- `parent_run_id`
- the same `thread_id`
- the source engine's continuation/checkpoint ID
- the triggering OpenUI/AG-UI action ID

The prior run remains terminal and immutable. This preserves replay ordering,
idempotency, and cancellation semantics. It also matches the frontend's existing
pattern: an OpenUI action creates a real new turn rather than mutating an old
message.

### Side effects are not generically retryable

The run plane does not claim exactly-once execution for arbitrary tools. A
Pacgate worker may safely retry transport-only reads and model calls when they
carry no committed side effect. A tool call that can create, edit, delete,
publish, or send is committed through a deterministic `operation_id`.

On a worker restart:

- a tool with the same operation ID and a persisted committed result is not
  replayed;
- a tool whose result is unknown is marked `interrupted_unknown` and requires an
  explicit continue decision;
- a new worker never blindly repeats an unproved mutating call.

### Cancellation is boundary-safe in phase 1

Phase 1 cancellation means:

- persist `cancelling`;
- stop before the next model/tool round;
- cancel a DeerFlow stream through its native abort path;
- wait for a tool or model call already in flight to reach a safe boundary.

AgentLoop gains a cancellation token checked between rounds and around tool
dispatch. It does not claim to interrupt an arbitrary provider/tool call
mid-flight until that provider exposes a safe interrupt contract.

### Event persistence fails closed at side-effect boundaries

The durable journal is not an optional observer.

- `RUN_*`, `STEP_*`, `TOOL_CALL_*`, artifact, authorization, and terminal events
  must be committed before the next side-effecting operation proceeds.
- Text-delta events may be coalesced into bounded batches, but a persistence gap
  is recorded as `evidence_gap`; it never reads as complete.
- If the journal is unavailable at a side-effect boundary, execution stops and
  the run becomes `failed` or `interrupted_unknown`.

This removes the current lossy `try_send` behavior from the durable path.

### Event identity comes from the engine adapter

The phase-1 AgentLoop progress callback must be expanded to carry:

- `tool_call_id`
- engine/source event ID
- operation ID
- argument and result digests
- round ID

Names plus per-attempt ordinals are not durable identifiers. DeerFlow adapters
use the native run/receipt IDs already available in the worker and checkpoint
layers. The server generates IDs only when the engine has no source identity.

### Matter scope is enforced at dispatch

Admission-time `MatterPrincipal` validation is necessary but insufficient. The
run's matter ID becomes an immutable dispatch context. A model-generated matter,
document, or artifact ID is rejected unless it belongs to that context; the
model cannot switch matters by placing a different ID in a tool argument.

### OpenUI navigation is audited but not continued

`open_url` remains a browser-only action and is not sent to the model. It is
still a durable audit event:

1. The frontend validates the http(s) or same-site URL.
2. It submits an idempotent client-action record to the originating run.
3. Pacgate authenticates the caller and appends a `CUSTOM(openui_action)` event
   containing the action ID, actor, type, safe origin, path, and URL digest.
   Query values and fragment contents are omitted from the journal.
4. Navigation starts only after the audit write succeeds.

This is an audited client action, not a new agent run. Conversational actions
such as `continue_conversation` create a linked continuation run through the
run-plane continue endpoint.

### Run IDs are server-owned

New clients receive a server-created `runId`. A compatibility caller may supply
an idempotency key, but a conflicting key returning a different tenant, matter,
or principal is a `409` and never exposes the existing run. A later client
version can pass `clientRunKey` explicitly; this replaces treating a caller
string as a trusted primary key.

## Goals

- Let work continue after the initiating browser disconnects.
- Reconnect to the same run and replay every missed event in order.
- Give Pacgate one durable contract for status, cancellation, continuation, and
  terminal outcome.
- Normalize events from Pacgate AgentLoop, DeerFlow, and later QM without
  replacing each engine's native checkpoint mechanism.
- Preserve matter, tenant, principal, audit, and data-level enforcement.
- Carry OpenUI inside AG-UI `CUSTOM` events while keeping the existing fenced
  OpenUI path working during migration.
- Make actions from OpenUI cards start auditable continuations rather than
  becoming frontend-only state.
- Keep AG-UI available to SDK and integration clients even when it is not the
  primary DeerFlow browser transport.

## Non-goals

- Rewriting DeerFlow or LangGraph to use Pacgate's `AgentLoop`.
- Making React, OpenUI, or a model picker own run state.
- Removing DeerFlow's native checkpoints, leases, or run worker.
- Making AG-UI the only browser transport in the first implementation.
- Turning every internal log line into a client event.
- Sending unsanitized chain-of-thought or hidden reasoning through the protocol.
- Exposing all QM or DeerFlow internal structures as public API contracts.

## Anti-goals

- Treating an SSE socket as the source of truth for a run.
- Starting a long task from one HTTP request and losing recoverability when the
  response connection closes.
- Letting the frontend invent run IDs, status, or tool completion.
- Replacing OpenUI with a second card DSL.
- Adding a duplicate checkpoint database beside the existing DeerFlow
  checkpoint store.
- Allowing a replay endpoint to return data outside the caller's matter scope.

## Current-state evidence

### AG-UI trial endpoint

`pacgate-ai/crates/pacgate-api/src/agui.rs` currently:

- requires `threadId`, `runId`, and a matter ID,
- uses the shared `MatterPrincipal`,
- spawns a Tokio task,
- sends events through an in-memory channel,
- emits `RUN_STARTED`, `STATE_SNAPSHOT`, `CUSTOM(openui)`,
  `TOOL_CALL_START/END`, `TEXT_MESSAGE_*`, and a terminal event,
- adds `no-store` and `x-accel-buffering: no`,
- explicitly does not support stream resumption.

The channel is only a transport buffer. Progress sends are dropped if a receiver
is closed, so the current endpoint does not define what "background execution"
means after disconnect.

### Pacgate agent events

`pacgate-ai/crates/pacgate-agent/src/lib.rs` already has a progress boundary:

- `ToolStart`
- `ToolEnd`
- `RoundStart`
- terminal `Final`

This is the smallest useful adapter seam for AG-UI. The event callback is
intentionally synchronous and non-blocking. The durable event sink must consume
these signals after normalization, not add I/O to the callback.

### DeerFlow run lifecycle

`deploy/client-bundle/patches/deer-flow-worker.py` already handles:

- durable run/checkpoint identity,
- run ownership and leases,
- cancellation and terminal error frames,
- artifact finalization,
- checkpoint rollback/continuation,
- long-running worker behavior.

The Pacgate run plane should reference and observe this state. It must not create
a second independent DeerFlow execution engine.

### OpenUI rendering and actions

The current frontend:

- extracts fenced OpenUI from assistant markdown,
- renders cards in the main and sidecar threads,
- maps button actions to the owning thread,
- converts card actions into a real user turn with `openui_action` metadata,
- handles `open_url` in the browser without sending it to the model.

Relevant files are:

- `deploy/frontend-patches/files/src/core/streamdown/openui-fence.ts`
- `deploy/frontend-patches/files/src/core/openui/card-actions.ts`
- `deploy/frontend-patches/files/src/core/threads/hooks.ts`

OpenUI is already a presentation contract. AG-UI should transport its source and
state changes, not absorb the renderer or action grammar.

### Runtime validation already performed

The live bundle has already demonstrated:

- a valid AG-UI SSE lifecycle from `RUN_STARTED` to `RUN_FINISHED`,
- a `CUSTOM` event named `openui`,
- a matter-derived `root = Card(...)` OpenUI payload,
- no `RUN_ERROR`,
- restoration of `PACGATE_AGUI_ENABLED=0` after the probe.

This proves the adapter/event mapping. It does not prove durability, replay,
restart recovery, or cancellation.

## Approaches considered

### 1. Keep the current one-shot AG-UI adapter

The lowest-cost option. Leave `/api/agui/run` disabled by default, use it only
for short integrations, and continue all product UI through DeerFlow.

Advantages:

- no schema or worker changes,
- small attack surface,
- existing event mapping already passes.

Costs:

- not a background-run capability,
- no replay or resume,
- no durable status,
- run semantics differ from DeerFlow's native lifecycle.

Decision: reject as the whole solution. Keep it as the compatibility shell
until option 2 is ready.

### 2. Durable Pacgate run plane with AG-UI adapter - selected

Add a matter-scoped run record and ordered event journal. Both Pacgate
`AgentLoop` and DeerFlow publish normalized run events into that plane. AG-UI
reads from the journal; existing clients can continue using their current
transport during migration.

Advantages:

- supports real background work,
- survives browser disconnect,
- gives one contract for cancel/status/replay,
- preserves native engine checkpoints,
- makes OpenUI, tool, state, and text events correlate to one run,
- can be adopted incrementally.

Costs:

- requires Postgres schema and worker ownership,
- requires clear deduplication and replay rules,
- needs adapters for each engine rather than one universal event mapper,
- introduces event-retention and storage decisions.

Decision: select. It matches Pacgate's current boundaries and solves the actual
gap without rewriting the frontend or DeerFlow.

### 3. Make AG-UI the DeerFlow frontend's sole transport now

Replace DeerFlow's current stream/client model with AG-UI end to end.

Advantages:

- one browser protocol in the long term,
- less future adapter duplication.

Costs:

- forces frontend and DeerFlow migration before durable runs exist,
- mixes protocol rollout with UI behavior changes,
- risks regressions in checkpoints, artifacts, sidecars, card actions, and
  document workflows,
- provides little value until option 2's run plane exists.

Decision: defer. Revisit after the run plane and DeerFlow adapter are proven.

## Selected runtime boundary

The Pacgate API owns the public run lifecycle. Execution remains delegated:

- Pacgate `AgentLoop` runs inside a Pacgate-owned background worker.
- DeerFlow continues to own its LangGraph worker and checkpoints.
- QM may integrate later through the same adapter contract.

AG-UI never becomes an engine. It becomes the canonical external envelope over
engine-native execution.

## Proposed data model

### `agent_runs`

Required fields:

- `id` - UUID, public run ID
- `tenant_id`
- `matter_id`
- `principal_id` or `service_subject`
- `thread_id`
- `parent_run_id` - nullable for linked continuations
- `client_run_key` - nullable compatibility idempotency key
- `engine` - `pacgate`, `deerflow`, or later `qm`
- `engine_run_id`
- `engine_checkpoint_id`
- `authority_source` - `pacgate` or `deerflow`
- `status` - `queued`, `running`, `cancelling`, `completed`, `failed`,
  `cancelled`, or `interrupted_unknown`
- `model_id`
- `input_event_id` / idempotency key
- `lease_owner`
- `lease_expires_at`
- `created_at`, `started_at`, `finished_at`
- `last_event_sequence`
- `error_code` and sanitized `error_message`

Required behavior:

- One `client_run_key` may create only one active run.
- A public `runId` is server-owned. A compatibility client-supplied ID is an
  idempotency key, not a trusted primary key.
- A run is always bound to exactly one tenant and matter.
- A caller may read only runs allowed by the shared `MatterPrincipal`.
- Status is persisted independently of event delivery.
- A DeerFlow run's source state wins when the adapter compares engine and
  Pacgate records; Pacgate records a mismatch instead of mutating DeerFlow by
  inference.

### `agent_run_events`

Required fields:

- `run_id`
- `sequence` - monotonic per run
- `type` - normalized AG-UI type
- `payload` - JSONB event body
- `created_at`
- `engine_event_id` - optional de-duplication key
- `operation_id` - required for mutating tool boundaries
- `event_source` - `engine`, `run_plane`, or `client`
- `redaction_class` - `safe`, `sanitized`, or `internal`

Invariants:

- `(run_id, sequence)` is unique.
- Events become visible in order.
- An engine adapter may retry; duplicate `engine_event_id` values do not create a
  second event.
- Only replay-safe fields are persisted. Hidden reasoning and raw provider
  payloads never enter this table.

### `agent_run_artifacts`

Store references, not duplicate blobs:

- `run_id`
- `document_id`, `artifact_uri`, or virtual path
- `purpose`
- `state` and lineage reference

The existing matter/document stores remain authoritative for artifact bytes.

## AG-UI event contract

The Pacgate event envelope keeps standard AG-UI names and adds stable replay
identity through SSE `id:`:

- `RUN_STARTED`
- `STEP_STARTED` / `STEP_FINISHED`
- `STATE_SNAPSHOT` / `STATE_DELTA`
- `TOOL_CALL_START` / `TOOL_CALL_ARGS` / `TOOL_CALL_END`
- `TEXT_MESSAGE_START` / `TEXT_MESSAGE_CONTENT` /
  `TEXT_MESSAGE_END`
- `CUSTOM`
- `RUN_FINISHED`
- `RUN_ERROR`

Pacgate-specific `CUSTOM` names:

- `openui` - `{ source, threadId, matterId }`
- `run_status` - status snapshots outside the standard lifecycle
- `artifact` - matter-scoped artifact references
- `audit_ref` - opaque audit correlation ID when a client needs one

The event store sequence becomes the SSE `id:` field. `Last-Event-ID` replays
from the next event without rerunning the agent.

## OpenUI placement

OpenUI remains the presentation layer:

- The backend may emit a structured `CUSTOM(openui)` payload from canonical state.
- The model may still emit fenced OpenUI for compatibility during migration.
- The frontend may convert either form into the same `OpenUiSegment`.
- Card actions are sent as run continuations with the prior run ID, thread ID,
  action type, form state, and idempotency key.

For phase 1, keep the existing fence renderer unchanged and add structured
`CUSTOM(openui)` only for clients that already speak AG-UI.

## First implementation slice

Implement the smallest useful boundary in this order:

1. Add `agent_runs` and `agent_run_events`.
2. Change `/api/agui/run` to:
   - validate matter scope,
   - create or recover a run by a server-issued ID plus optional client key,
   - enqueue work,
   - stream persisted events.
3. Add:
   - `GET /api/runs/:id`
   - `GET /api/runs/:id/events`
   - `POST /api/runs/:id/cancel`
   - `POST /api/runs/:id/actions/open-url`
4. Add a leased run worker for Pacgate `AgentLoop`.
5. Expand and write `AgentEvent` records to the journal as normalized AG-UI
   events, including durable tool and operation IDs.
6. Persist the current matter snapshot and OpenUI `CUSTOM` payload.
7. Add `Last-Event-ID` replay.
8. Persist validated `open_url` actions and block navigation if that audit write
   fails.
9. Verify browser disconnect, worker restart, cancel, idempotent replay, and
   action audit.

This slice provides real background behavior without changing DeerFlow or the
frontend's normal chat transport.

## DeerFlow adoption

After phase 1 passes, add a DeerFlow adapter:

- Map DeerFlow thread/run IDs to `agent_runs`.
- Read the existing checkpoint/event journal rather than duplicate it.
- Publish selected semantic events into `agent_run_events`.
- Treat DeerFlow's checkpoint as authoritative execution state.
- Let the frontend opt in to run-plane replay as an alternate data source.
- Preserve the current streaming endpoint until parity is measured.

Do not force DeerFlow to generate AG-UI events internally. Adapt at its worker
boundary.

## QM adoption

QM can use the same run plane for:

- Pacgate-backed tool runs,
- OpenViking recall operations,
- background review/decision tasks.

QM should not be blocked on the first phase. Its current custom model picker and
co-working surface are independent from this run lifecycle.

## Security and privacy

- Authenticate before creating a run.
- Bind every run to tenant, matter, and principal.
- A service token may act only on its allowed matter IDs.
- Never replay events to a different tenant.
- Persist only sanitized, client-visible event payloads.
- Tool arguments/results must be classified before journal insertion.
- The immutable matter ID is injected into tool dispatch and rechecked on every
  mutating tool call; model-supplied IDs cannot widen the run's scope.
- OpenViking and Pacgate artifact references remain opaque to clients that do
  not already hold matter access.
- Emit audit records for create, continue, cancel, replay, and terminal state.

## Cancellation and restart semantics

Cancellation:

- persist `cancelling`,
- signal the engine-native cancel mechanism,
- wait for engine acknowledgement or the next safe boundary,
- persist `cancelled`, `failed`, or `interrupted_unknown` with reason.

Restart:

- queued/running Pacgate jobs are leased from the database,
- expired leases are recoverable,
- DeerFlow jobs reference the surviving engine run/checkpoint,
- a duplicate worker cannot publish from the same engine event twice.

Disconnect:

- the run continues,
- no event is discarded,
- reconnect starts from `Last-Event-ID`.

## Retention

Start conservatively:

- active and recent run events: 30 days,
- completed terminal status: retained with audit policy,
- raw events beyond retention may be pruned if terminal state and artifact
  references remain,
- no automatic export from the run store to a model or analytics service.

Retention is a policy field, not a protocol field.

## Verification criteria

The design is complete when all of the following hold:

1. A browser disconnects after the first event; the run still completes.
2. Reconnect with `Last-Event-ID` returns the exact missing sequence with no
   duplicates.
3. A process restart resumes or safely fails a leased Pacgate run.
4. Cancel changes both durable status and engine behavior.
5. OpenUI `CUSTOM` events survive replay.
6. Tool and text events use stable IDs across replay.
7. A service token for matter A cannot read run events for matter B, and a model
   generated ID for matter B cannot cross the immutable dispatch context.
8. DeerFlow checkpoint state and Pacgate event state disagree in a controlled
   test; the adapter reports the DeerFlow-authoritative state, records a
   `source_mismatch`, and does not overwrite either side by guesswork.
9. The current DeerFlow fenced-card path remains fully functional.
10. `PACGATE_AGUI_ENABLED=0` keeps external AG-UI access closed while internal
    run events continue to persist.

## Rollout plan boundary

Phase 1:

- Pacgate AgentLoop only,
- Postgres run/event store,
- existing `/api/agui/run` compatibility,
- replay/cancel/status,
- OpenUI `CUSTOM` persistence.

Phase 2:

- DeerFlow adapter,
- optional frontend subscription,
- card-action continuation ID.

Phase 3:

- QM and external SDK consumers,
- retention/policy controls,
- optional public route or enterprise gateway.

## Calls made by this design

- AG-UI is a backend protocol and exposure gate, not a frontend state library.
- OpenUI remains the presentation language.
- Pacgate Postgres is the durable public run/event index.
- DeerFlow remains authoritative for DeerFlow checkpoints.
- A continuation is a new run linked to an immutable parent.
- Side-effecting tools are not generically retried after an uncertain result.
- Replay uses monotonically increasing SSE IDs.
- The first implementation targets Pacgate AgentLoop before DeerFlow.
- The default frontend transport remains unchanged until parity is proven.

## Approval needed

Approve the recommended direction - a durable backend AG-UI run plane with
OpenUI as its presentation payload - before converting this design into an
implementation plan.
