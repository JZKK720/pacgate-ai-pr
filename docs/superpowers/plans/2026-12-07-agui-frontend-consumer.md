# AG-UI Frontend Consumer Implementation Plan

> **Status: SUPERSEDED — do not execute.** (2026-12-08)
>
> Decision: AG-UI is a Pacgate backend run-plane contract only. Pacgate does not
> grow a browser-side AG-UI consumer, and OpenUI remains the only presentation
> grammar in the DeerFlow chat surface. The DeerFlow stream stays primary; the
> run plane is consumed by `pacgate-api`, the DeerFlow adapter, and future
> server-to-server clients.
>
> Tasks 1-7 below are retained for reference only. Any revival requires an
> explicit product decision that a second browser transport is wanted, recorded
> as a new spec superseding
> `2026-12-07-ag-ui-background-run-plane-design.md`, not as an edit to this file.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an optional Pacgate run-plane client to the existing DeerFlow frontend so background runs can be inspected, replayed after reconnect, shown honestly, and continued/audited through OpenUI without replacing the working DeerFlow stream or moving OpenUI into AG-UI.

**Architecture:** The Next.js server proxy forwards authenticated JSON and SSE to Pacgate; a small TypeScript AG-UI parser/projection layer owns replay identity; `useThreadStream` opts into `off`, `shadow`, or `visible-recovery` behavior behind an environment flag. Existing DeerFlow messages remain primary. OpenUI stays the presentation grammar, while its actions either audit navigation or create linked real turns.

**Tech Stack:** Next.js route handlers, React hooks, TypeScript, `fetch` streaming with `AbortController`, existing TanStack Query and LangGraph stream, OpenUI `@openuidev/react-lang`, Rstest/Testing Library, Playwright.

**Spec:** `docs/superpowers/specs/2026-12-07-ag-ui-background-run-plane-design.md`

## Global Constraints

- Default browser behavior stays on the existing DeerFlow transport.
- AG-UI is a protocol/data source; React, OpenUI, and the model picker do not own run state.
- The user sees no duplicate assistant, tool, or OpenUI item when the same event arrives through replay and the existing stream.
- SSE replay uses server event sequence IDs and `Last-Event-ID`; a browser-generated ordinal is never authoritative.
- `open_url` performs navigation only after an idempotent authenticated audit write succeeds.
- A conversational OpenUI action creates a real new DeerFlow turn carrying the parent public run and action identity.
- A cross-thread or missing OpenUI surface refuses the action rather than guessing another mounted stream.
- A failed/missing run mapping is shown as a recoverable error or omitted in shadow mode; it is never treated as a completed run.
- No token, full destination query string, fragment, hidden provider payload, or raw run input is stored in browser diagnostics.
- Keep the existing OpenUI fenced path and visual components intact.

## Review Focus

1. A reconnect or duplicated fetch chunk must not append the same event/message twice. Add sequence and message-ID tests in Task 3.
2. A proxy buffer must not turn an SSE response into one body that arrives at terminal only. Add the streaming route test in Task 1.
3. An `open_url` click with a failed audit request must not call `window.open`. Add the action integration test in Task 4.
4. A card from an older assistant turn must target the run that produced that card, not the latest active thread run. Add the per-message surface test in Task 4.
5. A `shadow` transport failure must not blank or destabilize the existing DeerFlow conversation. Add the hook test in Task 5.

## Frontend Product Contract

- Purpose: let a legal user see whether work is still running, recover the missed output after reconnect, cancel safely, and continue an OpenUI action without re-running the old turn.
- Audience: lawyers and client users operating on long research/document journeys, where message continuity and auditability matter more than animation.
- Tone: dense, quiet, editorial, operational.
- Primary action: resume or inspect the active run; the normal chat composer remains the primary conversation action.
- Hierarchy: first terminal/blocked state, then reconnect progress, then the recovered assistant/OpenUI result, with secondary run ID and timing metadata.
- Memorable detail: one compact run-status rail attached to the conversation flow, not a dashboard card grid or decorative AI panel.
- Constraints: existing DeerFlow components/tokens, 320/768/1024/1440 px, keyboard-visible focus, reduced motion, no new visual dependency.
- State evidence required: loading/reconnect, empty/no-run, error/mapping failure, partial/evidence-gap, success/terminal, and permission/not-authorized.

---

## File Structure

- `deploy/frontend-patches/files/src/app/api/pacgate/[...path]/route.ts`
  - Authenticated streaming JSON/SSE proxy with POST support.
- `deploy/frontend-patches/files/src/app/api/pacgate-run-plane/config/route.ts`
  - Authenticated, secret-free server endpoint that exposes rollout mode without relying on build-time `NEXT_PUBLIC_*` substitution.
- `deploy/frontend-patches/files/src/core/agui/types.ts`
  - Public AG-UI/run-plane types, no UI imports.
- `deploy/frontend-patches/files/src/core/agui/sse.ts`
  - Streaming parser and abort/reconnect primitives.
- `deploy/frontend-patches/files/src/core/agui/projection.ts`
  - Deterministic replay projection with event/message/OpenUI deduplication.
- `deploy/frontend-patches/files/src/core/agui/client.ts`
  - Engine-run lookup, status, replay, cancel, continuation, and audited-action calls.
- `deploy/frontend-patches/files/src/core/agui/use-run-plane.ts`
  - Opt-in hook for `off`, `shadow`, and `visible-recovery` behavior.
- `deploy/frontend-patches/files/src/core/openui/card-actions.ts`
- `deploy/frontend-patches/files/src/core/threads/hooks.ts`
- `deploy/frontend-patches/files/src/components/workspace/openui/surface.tsx`
- `deploy/frontend-patches/files/src/components/workspace/messages/message-list.tsx`
  - Origin-run context for OpenUI actions and linked continuations.
- `deploy/frontend-patches/files/src/components/workspace/run-plane/run-status.tsx`
  - Compact, accessible recovery/status UI using existing tokens.
- `deploy/frontend-patches/files/tests/unit/core/agui/`
- `deploy/frontend-patches/files/tests/unit/core/openui/`
- `deploy/frontend-patches/files/tests/unit/app/api/pacgate/`
- `deploy/frontend-patches/files/tests/e2e/pacgate-run-plane.spec.ts`
  - Contract, permission, replay, action, and rendered-state validation.
- `deploy/frontend-patches/files/.env.example`
- `deploy/client-bundle/.env.example`
  - Feature-gate documentation; the default remains off until parity is measured.

### Task 1: Make the authenticated Pacgate proxy stream-safe

**Files:**
- Modify: `deploy/frontend-patches/files/src/app/api/pacgate/[...path]/route.ts`
- Create: `deploy/frontend-patches/files/tests/unit/app/api/pacgate/route.test.ts`
- Test: `deploy/frontend-patches/files/tests/unit/app/api/pacgate/route.test.ts`

**Interfaces:**
- Consumes: any authenticated request under `/api/pacgate/*`, including `Last-Event-ID`, `Accept`, and an optional JSON body.
- Produces: a response that preserves streaming bytes/status/headers and supports `GET`, `POST`, and `DELETE`.

- [ ] **Step 1: Write the failing proxy tests**

Add `forwards_post_body_and_bearer`, `streams_event_bytes_without_array_buffer`, and `unauthenticated_request_never_calls_upstream`.

For streaming, provide an upstream `ReadableStream` that yields two chunks behind manually controlled promises. Assert the first proxy chunk resolves before the second promise is released.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/app/api/pacgate/route.test.ts
```

Expected: FAIL because the route buffers `response.arrayBuffer()` and exposes only `GET`.

- [ ] **Step 3: Refactor the shared proxy function**

Forward the original method, request body, `Accept`, `Last-Event-ID`, and safe headers. Remove `host`, `connection`, `content-length`, `cookie`, and service-token spoofing before setting the server-owned bearer. Return `response.body` directly; do not consume it for SSE or JSON.

- [ ] **Step 4: Add POST and DELETE handlers**

Export `POST` and `DELETE` with the same session check as `GET`. Keep the session-cookie authentication boundary ahead of the deployment-wide service token.

- [ ] **Step 5: Run route tests**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/app/api/pacgate/route.test.ts
```

Expected: PASS; the first SSE chunk is observable before upstream completion and unauthenticated requests never leave the server route.

- [ ] **Step 6: Commit**

```powershell
git add deploy/frontend-patches/files/src/app/api/pacgate/[...path]/route.ts deploy/frontend-patches/files/tests/unit/app/api/pacgate/route.test.ts
git commit -m "fix(frontend): stream pacgate proxy responses"
```

### Task 2: Add the AG-UI client and event types

**Files:**
- Create: `deploy/frontend-patches/files/src/app/api/pacgate-run-plane/config/route.ts`
- Create: `deploy/frontend-patches/files/src/core/agui/types.ts`
- Create: `deploy/frontend-patches/files/src/core/agui/sse.ts`
- Create: `deploy/frontend-patches/files/src/core/agui/client.ts`
- Create: `deploy/frontend-patches/files/tests/unit/core/agui/client.test.ts`
- Create: `deploy/frontend-patches/files/tests/unit/core/agui/sse.test.ts`
- Create: `deploy/frontend-patches/files/tests/unit/app/api/pacgate-run-plane/config.test.ts`

**Interfaces:**
- Consumes: authenticated `/api/pacgate/runs` responses and SSE chunks.
- Produces: `parseSseChunk`, `connectRunEvents`, `getRunPlaneConfig`, `resolveEngineRun`, `cancelRun`, `continueRun`, and `auditOpenUrl`.

- [ ] **Step 1: Write failing SSE parser and client tests**

Test CRLF, multi-line `data:`, comment heartbeats, `id: 41`, an `event:` field, and chunk boundaries that split UTF-8 and SSE delimiters. Assert `Last-Event-ID: 41` and a stable replay audit ID are sent on reconnect and `connectRunEvents` yields the exact parsed event once. Add `config_normalizes_invalid_mode_to_off_and_disables_actions` for the server-only route.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/core/agui
pnpm --dir deploy\frontend-patches\files test tests/unit/app/api/pacgate-run-plane/config.test.ts
```

Expected: FAIL because the AG-UI client modules do not exist.

- [ ] **Step 3: Define protocol types**

Define `AgUiEventType`, `AgUiEnvelope`, `RunSummary`, `RunLookup`, and `OpenUrlAuditResult`. `sequence` must be parsed from the SSE frame ID; browser code may not accept an event sequence from JSON alone when SSE provides no `id`.

- [ ] **Step 4: Implement incremental SSE parsing**

`parseSseChunk` accepts a `TextDecoder` stream state, returns complete `SseFrame[]`, and retains a partial tail. Ignore comments. Reject a data frame without `id` for run replay rather than assigning an approximate order.

- [ ] **Step 5: Implement the run client**

Add:

```ts
resolveEngineRun(engine: AgentEngine, engineRunId: string, signal?: AbortSignal)
getRunPlaneConfig(signal?: AbortSignal)
connectRunEvents(runId: string, { afterSequence, replayAuditId, signal, onEvent })
cancelRun(runId: string)
continueRun(runId: string, input: ContinueRunInput)
auditOpenUrl(runId: string, input: OpenUrlActionInput)
```

The config route reads only server environment and returns normalized `mode` and `actionsEnabled`; it never reads or forwards a bearer. Every mutating call sends `Idempotency-Key`. `connectRunEvents` sends `X-Pacgate-Replay-Id` together with `Last-Event-ID`. Every failure preserves HTTP status and safe error code.

- [ ] **Step 6: Run client/parser tests**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/core/agui
pnpm --dir deploy\frontend-patches\files test tests/unit/app/api/pacgate-run-plane/config.test.ts
```

Expected: PASS with exact sequence replay, partial chunk handling, abort support, and idempotent mutation headers.

- [ ] **Step 7: Commit**

```powershell
git add deploy/frontend-patches/files/src/core/agui deploy/frontend-patches/files/src/app/api/pacgate-run-plane/config/route.ts deploy/frontend-patches/files/tests/unit/core/agui deploy/frontend-patches/files/tests/unit/app/api/pacgate-run-plane/config.test.ts
git commit -m "feat(frontend): add agui replay client"
```

### Task 3: Build deterministic replay projection

**Files:**
- Create: `deploy/frontend-patches/files/src/core/agui/projection.ts`
- Create: `deploy/frontend-patches/files/tests/unit/core/agui/projection.test.ts`
- Test: `deploy/frontend-patches/files/tests/unit/core/agui/projection.test.ts`

**Interfaces:**
- Consumes: `AgUiEnvelope` events in any reconnect/replay interleaving.
- Produces: `AgUiProjection` with `lastSequence`, status, stable text messages, tool states, OpenUI segments, artifact references, and evidence-gap notices.

- [ ] **Step 1: Write failing projection tests**

Add:

- `replayed_event_id_is_ignored_as_duplicate`
- `text_delta_preserves_message_and_run_identity`
- `openui_custom_survives_reconnect`
- `evidence_gap_marks_projection_partial`
- `terminal_event_closes_only_the_matching_run`

Assert repeated sequence `12` never changes the projection twice.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/core/agui/projection.test.ts
```

Expected: FAIL because the projector is absent.

- [ ] **Step 3: Implement the projection reducer**

`reduceAgUiEvent(state, envelope) -> AgUiProjection` ignores `sequence <= lastSequence`, refuses mismatched run IDs, and writes through stable `messageId`, `toolCallId`, action ID, and artifact keys. Hidden/internal events are omitted from the visible shape.

- [ ] **Step 4: Preserve partiality**

`CUSTOM(evidence_gap)` and `CUSTOM(source_mismatch)` do not become success. They set `completeness = "partial"` with a safe visible reason while retaining all later replayable events.

- [ ] **Step 5: Run projection tests**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/core/agui/projection.test.ts
```

Expected: PASS with sequence ordering, dedupe, partial-state, OpenUI, and terminal-run identity guarantees.

- [ ] **Step 6: Commit**

```powershell
git add deploy/frontend-patches/files/src/core/agui/projection.ts deploy/frontend-patches/files/tests/unit/core/agui/projection.test.ts
git commit -m "feat(frontend): project replayable agui state"
```

### Task 4: Scope OpenUI actions to their originating run

**Files:**
- Modify: `deploy/frontend-patches/files/src/core/openui/card-actions.ts`
- Modify: `deploy/frontend-patches/files/src/core/threads/hooks.ts`
- Modify: `deploy/frontend-patches/files/src/components/workspace/openui/surface.tsx`
- Modify: `deploy/frontend-patches/files/src/components/workspace/openui/openui-view.tsx`
- Modify: `deploy/frontend-patches/files/src/components/workspace/messages/message-list.tsx`
- Create: `deploy/frontend-patches/files/tests/unit/core/openui/run-context.test.ts`
- Modify: `deploy/frontend-patches/files/tests/unit/components/workspace/openui-fence.dom.test.tsx`

**Interfaces:**
- Consumes: each assistant message's DeerFlow run ID and the Task 2 run client.
- Produces: `OpenUiSurfaceContext = { threadKey, engineRunId }` and action handlers that know the exact source run.

- [ ] **Step 1: Write failing origin-run and audit tests**

Add:

- `card_in_old_message_resolves_its_own_engine_run`
- `open_url_waits_for_audit_before_navigation`
- `audit_failure_never_navigates`
- `continue_action_sends_parent_public_run`
- `missing_origin_run_returns_unavailable`

Mock `resolveEngineRun` and `window.open`; assert call order.

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/core/openui tests/unit/components/workspace/openui-fence.dom.test.tsx
```

Expected: FAIL because the current surface carries only a thread key and `open_url` navigates directly.

- [ ] **Step 3: Change the surface context**

Replace the bare string context with:

```ts
export type OpenUiSurface = {
  threadKey: string;
  engineRunId: string | null;
};
```

In `message-list.tsx`, provide the assistant message's run via `getMessageRunId(message)` around each `MarkdownContent` call. Keep a null message for cards not bound to a known run.

- [ ] **Step 4: Audit `open_url`**

When the server config endpoint reports `actionsEnabled: true`, resolve the public run, resolve an allowed relative path against `window.location.origin`, call `auditOpenUrl` with the absolute `http(s)` URL, and call `window.open` only after a `201`/idempotent success. The URL remains browser-only; it is never sent to `sendMessage` or the model.

When the feature is disabled, retain the current direct behavior for rollout compatibility. When enabled and audit/mapping is unavailable, return `unavailable` and do not navigate.

- [ ] **Step 5: Create linked conversational continuations**

For non-navigation actions, resolve the public run, then call the existing `sendMessage` with:

```ts
extraContext: {
  pacgate_run_plane: {
    parentRunId: publicRunId,
    matterId,
    continuationActionId: actionId,
  },
}
```

Keep the existing `additional_kwargs.openui_action` so the model and transcript continue to see the user's exact click.

- [ ] **Step 6: Run OpenUI action tests**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/core/openui tests/unit/components/workspace/openui-fence.dom.test.tsx
```

Expected: PASS for originating-run selection, audit-before-navigation, no-navigation failure, and linked continuation metadata.

- [ ] **Step 7: Commit**

```powershell
git add deploy/frontend-patches/files/src/core/openui/card-actions.ts deploy/frontend-patches/files/src/core/threads/hooks.ts deploy/frontend-patches/files/src/components/workspace/openui deploy/frontend-patches/files/src/components/workspace/messages/message-list.tsx deploy/frontend-patches/files/tests/unit/core/openui/run-context.test.ts deploy/frontend-patches/files/tests/unit/components/workspace/openui-fence.dom.test.tsx
git commit -m "feat(frontend): audit and continue openui actions"
```

### Task 5: Add opt-in shadow/recovery run lifecycle

**Files:**
- Create: `deploy/frontend-patches/files/src/core/agui/use-run-plane.ts`
- Modify: `deploy/frontend-patches/files/src/core/threads/hooks.ts`
- Create: `deploy/frontend-patches/files/src/components/workspace/run-plane/run-status.tsx`
- Modify: `deploy/frontend-patches/files/src/components/workspace/messages/message-list.tsx`
- Create: `deploy/frontend-patches/files/tests/unit/core/agui/use-run-plane.test.tsx`
- Create: `deploy/frontend-patches/files/tests/unit/components/workspace/run-plane/run-status.test.tsx`

**Interfaces:**
- Consumes: current thread/engine run ID, feature mode, Task 2 client, and Task 3 reducer.
- Produces: `{ mode, projection, isRecovering, error, retry, cancel }` for the thread while leaving `mergedMessages` unchanged in shadow mode.

- [ ] **Step 1: Write failing hook and state tests**

Add:

- `shadow_mode_never_changes_visible_deerflow_messages`
- `visible_recovery_reconnects_from_last_sequence`
- `network_failure_keeps_existing_thread_and_exposes_retry`
- `cancel_is_disabled_after_terminal_state`
- `permission_failure_explains_scope_without_refetch_loop`

- [ ] **Step 2: Run and verify failure**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/core/agui/use-run-plane.test.tsx tests/unit/components/workspace/run-plane
```

Expected: FAIL because no run-plane hook or status component exists.

- [ ] **Step 3: Implement the three modes**

The Task 2 config route reads server environment and returns only:

```json
{
  "mode": "off",
  "actionsEnabled": false
}
```

`getRunPlaneConfig()` from Task 2 calls that route and accepts only:

```text
off
shadow
visible-recovery
```

`off` makes no request. `shadow` subscribes/reduces and records only debug-safe metrics. `visible-recovery` can render the recovered projection during a local stream error/disconnect or explicit retry, but never overwrites canonical DeerFlow history.

- [ ] **Step 4: Integrate reconnect state into `useThreadStream`**

Start the subscription after DeerFlow reports a run ID, close it at thread/run change, and persist the in-memory `lastSequence` for reconnect. Return the run-plane state separately from `thread.messages`.

- [ ] **Step 5: Build the compact status UI**

Create `RunStatus` with existing text/button/icon primitives. It must show:

- running with elapsed state and safe cancel;
- reconnecting with last sequence;
- partial with `evidence_gap`/`source_mismatch` text and retry;
- failed/interrupted-unknown with explicit next action;
- completed with a quiet confirmation and no decorative panel.

Use `role="status"` for passive state and a labelled alert only for actionable error. Support keyboard operation and reduced motion without layout shift.

- [ ] **Step 6: Render only the recovered projection**

When `visible-recovery` is active, render recovered assistant/OpenUI content through the existing `MarkdownContent` and `OpenUiView` components inside a narrowly labelled "Recovered from Pacgate run" segment. Gate every item by public run ID plus message/tool ID, and remove the fallback segment as soon as the canonical DeerFlow thread contains the same identity. Never append recovered objects to `thread.messages`.

- [ ] **Step 7: Run hook/component tests**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test tests/unit/core/agui/use-run-plane.test.tsx tests/unit/components/workspace/run-plane
```

Expected: PASS; shadow failure leaves the existing thread unchanged and every visible state has a safe next action.

- [ ] **Step 8: Commit**

```powershell
git add deploy/frontend-patches/files/src/core/agui/use-run-plane.ts deploy/frontend-patches/files/src/core/threads/hooks.ts deploy/frontend-patches/files/src/components/workspace/run-plane deploy/frontend-patches/files/src/components/workspace/messages/message-list.tsx deploy/frontend-patches/files/tests/unit/core/agui/use-run-plane.test.tsx deploy/frontend-patches/files/tests/unit/components/workspace/run-plane
git commit -m "feat(frontend): observe background agui runs"
```

### Task 6: Document rollout gates and configuration

**Files:**
- Modify: `deploy/frontend-patches/files/.env.example`
- Modify: `deploy/client-bundle/.env.example`
- Modify: `deploy/client-bundle/compose.bundle.yaml`
- Modify: `deploy/client-bundle/compose.prod.yaml`
- Modify: `deploy/client-bundle/README-client.md`
- Modify: `deploy/AIPC-DEPLOYMENT-HANDBOOK.md`
- Modify: `deploy/AIPC-DEPLOYMENT-HANDBOOK-ZH.md`
- Test: `deploy/frontend-patches/files/tests/unit/app/api/pacgate-run-plane/config.test.ts`

**Interfaces:**
- Consumes: Tasks 2-5 feature modes and audited action gate.
- Produces: documented default-off deployment and an operator checklist for shadow/visible rollout.

- [ ] **Step 1: Add a failing configuration test**

In the existing deployment/config regression suite, assert both compose files pass:

```text
PACGATE_AGUI_RUN_PLANE_MODE=${PACGATE_AGUI_RUN_PLANE_MODE:-off}
PACGATE_RUN_ACTIONS_ENABLED=${PACGATE_RUN_ACTIONS_ENABLED:-0}
```

to `deer-flow-frontend`, that `/api/pacgate-run-plane/config` exposes only normalized `mode` and `actionsEnabled`, and that `.env.example` explains the values. Assert unrecognized mode values normalize to `off` and values other than `1`/`true`/`yes` keep actions disabled.

- [ ] **Step 2: Run and verify failure**

Run the smallest existing compose environment test for frontend variables.

Expected: FAIL because the run-plane flags are absent.

- [ ] **Step 3: Add default-off flags**

Wire the two server-only flags into production and bundle compose, with no inline secret. Default `off` and `0` preserve v0.3.17 browser behavior. Do not depend on a `NEXT_PUBLIC_*` value to change an already-built frontend image.

- [ ] **Step 4: Document staged enablement**

Document:

1. `shadow` validates replay without changing visible chat;
2. `visible-recovery` appears only after the DeerFlow adapter parity test passes;
3. audited run actions remain disabled until the `open_url` and linked-continuation tests pass;
4. ordinary DeerFlow stream remains the rollback path.

Keep English and Chinese instructions structurally parallel.

- [ ] **Step 5: Run config/document tests**

Run:

```powershell
pwsh -NoProfile -File scripts\test-compose-healthchecks.ps1
pwsh -NoProfile -File scripts\test-adapter-mount-parity.ps1
```

Expected: PASS and the flags are documented in both languages.

- [ ] **Step 6: Commit**

```powershell
git commit -am "docs(frontend): gate agui run-plane rollout"
```

### Task 7: Prove browser reconnect, actions, accessibility, and rollout rollback

**Files:**
- Create: `deploy/frontend-patches/files/tests/e2e/pacgate-run-plane.spec.ts`
- Create: `deploy/frontend-patches/files/tests/e2e/artifacts/pacgate-run-plane-evidence.json`
- Test: `deploy/frontend-patches/files/tests/e2e/pacgate-run-plane.spec.ts`

**Interfaces:**
- Consumes: a running stack with the DeerFlow adapter in `shadow`, the frontend feature in `visible-recovery`, and a fixture matter/run.
- Produces: browser-level proof at target viewports plus an evidence record checked by the frontend design-direction checker.

- [ ] **Step 1: Write the failing browser flow**

The Playwright flow must:

1. start a scope-bound DeerFlow run;
2. wait for `RUN_STARTED`;
3. interrupt the AG-UI fetch without stopping DeerFlow;
4. reopen/reconnect and assert only the missing message arrives once;
5. render a `source_mismatch` or `evidence_gap` fixture as partial;
6. click `open_url`, withhold the audit response, and assert no navigation occurred;
7. release audit success and assert one navigation;
8. click a conversational action and assert the request carries the originating parent run;
9. set the feature back to `off` and verify the normal DeerFlow stream has no visual regression.

- [ ] **Step 2: Run and verify pre-implementation failure**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files test:e2e pacgate-run-plane.spec.ts
```

Expected: FAIL because no replay UI or audited action path exists.

- [ ] **Step 3: Capture rendered states at target viewports**

Capture the status rail at 320 px, 768 px, 1024 px, and 1440 px for:

- running/reconnecting;
- no mapped run;
- partial/evidence gap;
- actionable permission or audit failure;
- terminal success;
- interrupted-unknown.

Keep screenshots under the test artifact directory and verify no text overflows or focus target moves unexpectedly.

- [ ] **Step 4: Run accessibility checks**

Use the project's existing Playwright/testing stack to tab through reconnect, retry, cancel, and action controls; assert accessible names, visible focus, and reduced-motion behavior. Do not add an accessibility package solely for this plan.

- [ ] **Step 5: Write and validate evidence**

Write `pacgate-run-plane-evidence.json` with the six content-state results, target viewports, accessibility observation, responsive observation, and screenshot paths. Validate it:

```powershell
node C:\Users\1\.agents\skills\frontend-design-direction\scripts\check-evidence.js deploy\frontend-patches\files\tests\e2e\artifacts\pacgate-run-plane-evidence.json
```

- [ ] **Step 6: Run final frontend validation**

Run:

```powershell
pnpm --dir deploy\frontend-patches\files check
pnpm --dir deploy\frontend-patches\files test
pnpm --dir deploy\frontend-patches\files test:e2e pacgate-run-plane.spec.ts
```

Expected: PASS with no duplicate messages, audited navigation, safe linked continuation, and no default-mode regression.

- [ ] **Step 7: Commit**

```powershell
git add deploy/frontend-patches/files/tests/e2e
git commit -m "test(frontend): verify agui background run recovery"
```

## Exit Criteria

Do not mark this plan complete until all of the following hold:

1. The Pacgate proxy streams SSE before terminal completion.
2. Reconnect with a stored sequence replays exact missing events.
3. Existing DeerFlow messages are unchanged in default/off and shadow modes.
4. OpenUI fences still render in main and sidecar threads.
5. `open_url` cannot navigate before audit persistence succeeds.
6. Conversational actions create real linked turns with the originating run identity.
7. Partial, error, permission, reconnecting, terminal, and interrupted-unknown states have visible safe next actions.
8. Keyboard, responsive, reduced-motion, and rendered-evidence checks pass at 320/768/1024/1440 px.
9. Turning the feature off immediately restores the existing browser path.
