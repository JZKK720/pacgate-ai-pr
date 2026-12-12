# Plan 040: Make `max_rounds_reached` visible to the caller of a workflow step

> **Executor instructions**: Follow this plan step by step and verify each step.
> Stop and report on any STOP condition. When done, update `plans/README.md`.
>
> **Drift check (run first)**:
> `git diff --stat 480154d..HEAD -- pacgate-ai/crates/pacgate-api/src/workflows.rs pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs scripts/test-document-generation-e2e.ps1`
>
> **Depends on**: none. Overlaps filenames with plan 038 — if 038 has already landed,
> rebase onto it and keep both fields.

## Status

- **Priority**: P2
- **Effort**: S
- **Risk**: LOW
- **Depends on**: none (compatible with 038)
- **Category**: bug
- **Planned at**: commit `480154d`, 2026-12-12

## Why this matters

When a per-step round cap fires, the agent still returns content — a fallback message
or the last thing the model said. `max_rounds_reached` is `true`, but the **run is
still recorded as success** at the HTTP layer: `has_output` is true because content
exists. So a truncated build is indistinguishable from a complete one except by
reading a boolean the caller may not check.

The docgen gate already asserts the boolean is *present*
(`every step reports whether it hit the tool-round cap`). Presence is not the same as
being consulted. This plan makes the cap a first-class outcome the caller must handle,
so "we stopped early" cannot be silently reported as "we finished".

## Current state

- `pacgate-ai/crates/pacgate-api/src/workflows.rs` — maps `StepResult` to the HTTP
  response. Fields at lines 193 (`tools_used`), 202 (`max_rounds_reached`), mapped at
  303-304.
- `pacgate-ai/crates/pacgate-agent/src/lib.rs:1595-1615` — the cap exit path. It
  deliberately returns partial content rather than an error (comment at 1580-1582):

```rust
let closing = match closing {
    Some(text) if !text.trim().is_empty() => Some(text),
    _ => last_model_text
        .filter(|t| !t.trim().is_empty())
        .or_else(|| Some(self.fallback_message(&tool_calls_made, consecutive_failed_rounds))),
};

tracing::warn!(
    max_rounds = self.max_rounds,
    tools = tool_calls_made.len(),
    answered = closing.is_some(),
    "agent loop stopped before a natural close; returning the turn produced so far"
);
let result = AgentTurnResult {
    content: closing,
    tool_calls_made,
    max_rounds_reached: true,
    ..
};
```

That behaviour is **correct and must not change** — a partial answer beats an error.
The gap is downstream: nothing distinguishes "finished" from "stopped early".

Repo convention for surfacing a degraded-but-successful outcome: the run-level
`stop_reason` field (`token_capped`, `loop_capped`, `recursion_capped`) is set rather
than the status being failed. See `deploy/client-bundle/patches/deer-flow-worker.py`
around line 2157 for the vocabulary. Match that shape rather than inventing one.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Compile | `cargo check --workspace` (in `pacgate-ai/`) | exit 0 |
| Crate tests | `cargo test -p pacgate-api` | all pass |
| Live gate | `pwsh -NoProfile -File scripts/test-document-generation-e2e.ps1` | `19 passed, 0 failed` |

## Scope

**In scope**:
- `pacgate-ai/crates/pacgate-api/src/workflows.rs`

**Out of scope**:
- `pacgate-agent/src/lib.rs` — the cap exit path is correct; do not make it error.
- The frontend. A new optional response field is additive; do not add UI for it.
- `scripts/test-document-generation-e2e.ps1` — the existing assertion already covers
  presence. Only touch it if a done criterion below explicitly says so.

## Steps

### Step 1: Add a run-level summary field

**Corrected 2026-12-12 after execution.** The original plan said "alongside
`steps_completed` / `has_output`" — those are **not** fields on this struct. Verified:
`ExecuteWorkflowResponse` is exactly `workflow_name`, `steps`, `final_content`.

In the response body struct in `workflows.rs`, after `final_content`, add:

```rust
/// True when at least one step stopped at its tool-round cap.
///
/// A capped step still returns content, so the HTTP status stays 200 - but the
/// content is a fallback message, not a finished artifact. Exposing it as a
/// run-level flag means a caller does not have to walk every step to notice.
pub round_capped: bool,
```

Populate it from the existing per-step booleans:
`round_capped: result.steps.iter().any(|s| s.max_rounds_reached)`.

`ExecuteWorkflowResponse` derives only `Serialize` (see `workflows.rs:179`), so no
`#[serde(default)]` is needed here — this struct is never deserialized.

**Verify**: `cargo check --workspace` → exit 0.

### Step 2: Log it at the response boundary

**Corrected 2026-12-12 after execution.** The original plan said to extend "the
existing `info!`" summarising the response. There is **none** in the handler — the
only `tracing::info!` is an unrelated DD-domain injection log. Add a new
response-boundary line:

```rust
let body = ExecuteWorkflowResponse { … };
tracing::info!(
    workflow_id = %workflow_id.as_str(),
    steps = body.steps.len(),
    has_output = body.final_content.is_some(),
    round_capped = %body.round_capped,
    "workflow execution finished"
);
Ok(Json(body))
```

**Verify**: `cargo check --workspace` → exit 0.

### Step 3: Tests — SKIP, there is no test module

**Corrected 2026-12-12 after execution.** The original plan said "there is an existing
`#[cfg(test)]` module — find it". Verified: `workflows.rs` has **zero** occurrences of
`cfg(test)`, `#[test]` or `#[tokio::test]`. Adding one means inventing a harness and a
fixture for a handler that takes `State<AppState>`, which is a larger change than this
plan.

Do not add tests here. `round_capped` is a pure derivation from a field that already
has its own tests in `pacgate-agent`, and step 4 covers the wiring end to end. Record
"no test module existed" in your report. If you later add an integration test, it
belongs in `pacgate-ai/crates/pacgate-api/tests/`, not in this file.

### Step 4: Confirm the live response is unchanged for the passing path

**Verify**: `pwsh -NoProfile -File scripts/test-document-generation-e2e.ps1` →
`19 passed, 0 failed`.

The docgen template needs 3 rounds, so `round_capped` must be `false` there. If it is
`true`, the cap is firing on a simple workflow and you have found a different defect —
STOP and report.

## Test plan

- 2 unit tests in `workflows.rs` for the boolean mapping (pure data).
- The live docgen gate confirms the additive field did not break the response contract.

## Done criteria

- [ ] `cargo check --workspace` exits 0
- [ ] `cargo test -p pacgate-api` exits 0 (no new tests: this file has no test module)
- [ ] `grep -c "round_capped" pacgate-ai/crates/pacgate-api/src/workflows.rs` ≥ 3
- [ ] `git status` shows only `workflows.rs`
- [ ] `plans/README.md` updated

## STOP conditions

- The response struct is serialised into a shared TypeScript type in the frontend
  repo that CI typechecks — if a build failure appears outside this repo, report it
  rather than editing another repo.
- `round_capped` comes back `true` on the docgen gate (see step 4).
- You find an existing field that already means this — then this plan is redundant;
  report which field and stop.

## Maintenance notes

- Additive optional field; old clients ignore it. If the frontend later wants to warn
  the user, this is the field to read.
- A reviewer should confirm the flag is derived, not set independently — one source of
  truth (`max_rounds_reached`) prevents the two drifting.
- Deferred: surfacing `round_capped` in the UI. Deliberately out of scope.
