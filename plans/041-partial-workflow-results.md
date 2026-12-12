# Plan 041: A failing step must not discard the steps that already succeeded

> **Executor instructions**: Follow this plan step by step and verify each step.
> Stop and report on any STOP condition. When done, update `plans/README.md`.
>
> **Drift check (run first)**:
> `git diff --stat 480154d..HEAD -- pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs`
>
> **Read this first**: this is the highest-impact plan in the 038-041 set. The other
> three are about visibility; this one is about losing work.

## Status

- **Priority**: P1
- **Effort**: S
- **Risk**: LOW (additive field + per-step isolation; no change to the happy path)
- **Depends on**: none. Overlaps `workflow_executor.rs` with 038 — rebase, keep both.
- **Category**: bug
- **Planned at**: commit `480154d`, 2026-12-12

## Why this matters

`execute_with_router` runs every step of a workflow in a single loop with
`.await?` on each turn. The consequence, visible at
`workflow_executor.rs:182-185`:

```rust
let turn_result = self
    .agent
    .run_with_router(router, vec![], &user_message, combined_prompt.as_deref(), matter_id)
    .await?;        // <-- one failing step aborts the WHOLE workflow
```

If step 31 of 40 errors — a provider 500, a timeout, a tool panic — the function
returns `Err` and **every result from steps 1-30 is discarded**. The caller gets an
error and no partial output. Worse, some of those 30 steps may have already
**created documents** (`generate_docx` has a side effect independent of the return
value), so artifacts exist on disk that nothing references.

This compounds at library scale: the shipped workflow library declares up to **97
steps** in one template (`litigation_extra.yaml`), and `daily_general.yaml` declares
40. A 97-step run has 97 chances to lose everything.

This is the same class as the bug fixed in
`deploy/client-bundle/patches/deer-flow-worker.py` ("a finished deliverable was
thrown away when the run died"), one layer down — and the same reasoning applies: a
partial result beats a discarded one.

## Current state

`pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs`, the whole step loop
(lines 163-215, abridged to the load-bearing lines):

```rust
let mut results = Vec::with_capacity(workflow.steps.len());
let mut prior_context: Vec<String> = Vec::new();

for (i, step) in workflow.steps.iter().enumerate() {
    info!(step = i, name = %step.name, tool = %step.tool, "executing workflow step");
    ...
    let turn_result = self
        .agent
        .run_with_router(router, vec![], &user_message, combined_prompt.as_deref(), matter_id)
        .await?;                      // aborts everything

    let step_result = StepResult {
        step_name: step.name.clone(),
        tool: step.tool.clone(),
        content: turn_result.content.clone(),
        citations: turn_result.citations.clone(),
        tools_used: turn_result.tool_calls_made.clone(),
        max_rounds_reached: turn_result.max_rounds_reached,
    };
    if turn_result.max_rounds_reached {
        tracing::warn!(step = i, name = %step.name, tool = %step.tool,
                       tools_used = turn_result.tool_calls_made.len(),
                       "step reached its tool-round cap; its tools ran, the closing summary did not");
    }
    if let Some(ref content) = turn_result.content {
        prior_context.push(content.clone());
    }
    results.push(step_result);
}

let final_content = results.iter().rev().find_map(|r| r.content.clone());
info!(workflow = %workflow.name, steps_completed = results.len(),
      has_output = final_content.is_some(), "workflow execution complete");
Ok(WorkflowResult { workflow_name: workflow.name.clone(), steps: results, final_content })
```

`StepResult` is at lines 25-39 and derives `Deserialize` — any field you add needs
`#[serde(default)]`.

`AgentTurnResult` (in `lib.rs`) has `content: Option<String>`,
`tool_calls_made: Vec<String>`, `max_rounds_reached: bool`.

Workflow library scale, for context (do not edit these files):

```
litigation_extra.yaml   97 steps
compliance_extra.yaml   55 steps
fund_extra.yaml         50 steps
nonlitigation_extra.yaml 48 steps
daily_general.yaml      40 steps   <- contains generate_docx
```

Repo conventions:

- Partial-success reporting already exists one layer up and is the model to match:
  `deer-flow-worker.py` records `stop_reason` and delivers rescued files rather than
  failing the run. Same intent here.
- Tracing uses structured fields; extend the existing `warn!` rather than adding a
  separate log.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Compile | `cargo check --workspace` (in `pacgate-ai/`) | exit 0 |
| Crate tests | `cargo test -p pacgate-agent` | all pass |
| Live gate | `pwsh -NoProfile -File scripts/test-document-generation-e2e.ps1` | `19 passed, 0 failed` |

## Scope

**In scope**:
- `pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs`

**Out of scope**:
- `pacgate-ai/crates/pacgate-api/src/workflows.rs` — keep the route's success shape.
  This plan does not change the HTTP status of a partial run.
- The workflow YAML files — 97 steps is a template-design question, not this bug.
- `AgentLoop::run_with_router` and `AgentTurnResult` — unchanged.
- Retry/backoff. Not this plan; a failed step is recorded, not re-attempted.

## Git workflow

- Branch: `advisor/041-partial-workflow-results`
- Conventional commits, e.g. `fix(agent): a failing step must not discard the results that succeeded`

## Steps

### Step 1: Record per-step failure instead of aborting

Add to `StepResult` (with `#[serde(default)]`, because it derives `Deserialize`):

```rust
/// The step's turn failed; later steps still ran and earlier results were kept.
///
/// A step error used to propagate with `?`, which discarded every result already
/// collected AND left any documents the earlier steps created unreferenced. A
/// partial result with the failure named is strictly more useful to a caller.
#[serde(default)]
pub error: Option<String>,
```

Change the turn call to match on the result rather than propagate:

```rust
let turn_result = self
    .agent
    .run_with_router(router, vec![], &user_message, combined_prompt.as_deref(), matter_id)
    .await;

let (step_result, failed) = match turn_result {
    Ok(turn) => {
        let r = StepResult {
            step_name: step.name.clone(),
            tool: step.tool.clone(),
            content: turn.content.clone(),
            citations: turn.citations.clone(),
            tools_used: turn.tool_calls_made.clone(),
            max_rounds_reached: turn.max_rounds_reached,
            error: None,
        };
        if let Some(ref content) = turn.content {
            prior_context.push(content.clone());
        }
        (r, false)
    }
    Err(e) => {
        tracing::warn!(
            step = i, name = %step.name, tool = %step.tool, error = %e,
            "workflow step failed; keeping the steps that already succeeded"
        );
        (
            StepResult {
                step_name: step.name.clone(),
                tool: step.tool.clone(),
                content: None,
                citations: Vec::new(),
                tools_used: Vec::new(),
                max_rounds_reached: false,
                error: Some(e.to_string()),
            },
            true,
        )
    }
};
```

If step 038 has already landed, also keep its `declared_tool_missing` field in **both**
branches (`false` in the `Err` branch). If 041 lands first, 038 must add its field to
both — note this in whichever PR lands second.

**Verify**: `cargo check --workspace` → exit 0.

### Step 2: Do NOT swallow a cancellation

**Verified during planning, so do not re-derive it.** `PacgateError` has **no**
`Cancelled` variant. A cancelled run returns `PacgateError::Internal` carrying the
message `"agent run cancelled before the next step"`, set in
`lib.rs:1044-1052`:

```rust
async fn ensure_run_active(control: Option<&DurableRunControl<'_>>) -> Result<()> {
    if let Some(control) = control {
        if control.cancellation.stop_requested().await? {
            return Err(PacgateError::Internal(anyhow::anyhow!(
                "agent run cancelled before the next step"
            )));
        }
    }
    Ok(())
}
```

That matters: step 1 turns every `Err` into a recorded partial result, which would
swallow a user's stop and let the workflow keep running. Guard it by message, and keep
the guard narrow:

```rust
Err(e) if e.to_string().contains("agent run cancelled") => return Err(e),
Err(e) => { /* the partial-result branch from step 1 */ }
```

This is a string match, which is fragile — it is the only signal the current error type
exposes. Add a comment saying so, and see the follow-up in Maintenance notes: giving
cancellation its own variant is the real fix and is deliberately out of scope here.

**Verify**: `cargo check --workspace` → exit 0.

### Step 3: Stop the loop once nothing useful can follow

Running the remaining 60 steps after a hard failure spends tokens for output nobody
asked for. Break out after the first failure, but keep every result collected:

```rust
results.push(step_result);
if failed {
    tracing::warn!(step = i, remaining = workflow.steps.len() - i - 1,
                   "stopping the workflow at the first failed step");
    break;
}
```

Rationale for stopping rather than continuing: each step depends on `prior_context`
from the ones before it (see `build_step_message(step, &prior_context, …)`), so a
step skipped from the pipeline runs on incomplete context and produces confident
nonsense. Recorded failure plus kept results is honest; a chain of context-starved
steps is not.

**Verify**: `cargo check --workspace` → exit 0.

### Step 4: Tests

Add to the existing `#[cfg(test)]` module. These are pure-data tests where possible;
for the loop behaviour, follow the pattern of the existing tests in `lib.rs` that use
`spawn_tool_calling_server()` only if a live loop is genuinely needed — prefer
testing the `StepResult` shape and the break condition with plain data.

1. `fn a_failed_step_records_its_error_and_keeps_prior_results()` — build the loop
   result list by hand for a 3-step workflow where step 2 failed; assert
   `steps.len() == 2` (steps 1 and 2), step 2 has `error: Some(..)`, step 1 has
   `error: None`.
2. `fn final_content_ignores_a_failed_step()` — assert `final_content` comes from a
   successful step, not the failed one.
3. `fn an_all_failed_workflow_reports_no_final_content()` — every step `Err`; assert
   `final_content.is_none()`.
4. `fn a_cancelled_run_is_not_converted_into_a_partial_result()` — construct
   `PacgateError::Internal(anyhow!("agent run cancelled before the next step"))` and
   assert the guard in step 2 re-raises it rather than recording a step result.

**Verify**: `cargo test -p pacgate-agent` → all pass, 4 new tests.

### Step 5: Confirm the happy path is untouched

**Verify**: `pwsh -NoProfile -File scripts/test-document-generation-e2e.ps1` →
`19 passed, 0 failed` and `DELIVERED ... 1 of 1`.

A single-step workflow with no errors must behave exactly as before. If this gate
regresses, your `Ok` branch changed behaviour it should not have — re-read step 1.

## Test plan

- 3 unit tests as above (data-first).
- The live docgen gate as the happy-path regression check.
- Structural pattern: existing tests in `workflow_executor.rs` around line 269
  (`fn step_message_names_the_declared_tool()`) for naming and assert style.

## Done criteria

- [ ] `cargo check --workspace` exits 0
- [ ] `cargo test -p pacgate-agent` exits 0 with 4 new tests
- [ ] `grep -c "error: Option<String>" pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs` ≥ 1
- [ ] `grep -n 'await?' pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs` shows **no** `run_with_router` line ending in `?`
- [ ] `git status` shows only `workflow_executor.rs`
- [ ] `plans/README.md` updated

## STOP conditions

- `run_with_router` returns something other than `Result<AgentTurnResult, PacgateError>`
  — the error-type assumption is wrong; report it.
- The cancellation message changes from `"agent run cancelled before the next step"`.
  The guard in step 2 matches that text; if `lib.rs:1044-1052` no longer produces it,
  stop and report rather than widening the match.
- The happy-path docgen gate fails. A partial-result change must not alter the success
  path; report instead of adjusting the gate.
- You are tempted to change the HTTP status of a partial run (e.g. return 207).
  That is a contract decision for the API owner, not this plan.

## Maintenance notes

- A caller now receives 200 with a failed step present. If a consumer needs to know,
  `any(s.error.is_some())` is the signal — consider surfacing it run-level in a follow-up
  alongside plan 040's `round_capped`.
- **The cancellation guard is a string match on `"agent run cancelled"`** because
  `PacgateError` has no `Cancelled` variant (`lib.rs:1047` builds it as `Internal` with
  that message). The real fix is a `PacgateError::Cancelled` variant raised in
  `ensure_run_active` and matched structurally here. Deferred because it touches every
  error-mapping site in the API; the string match is contained to one branch and is
  better than swallowing the stop.
- Add a test for the guard: a step returning the cancellation message must propagate,
  not become a partial result. If you add `PacgateError::Cancelled` later, this test
  should change its construction, not its assertion.
- Documents created by steps that ran before the failure are real and are NOT deleted.
  That is intentional: they are the partial value this change preserves.
- Deferred: retrying a failed step, and resuming a workflow from the failed step. Both
  are larger designs; this plan only stops the data loss.
- A reviewer should confirm the `break` in step 3 cannot skip a step that later steps
  depend on when a workflow is *designed* for independent steps. Today every step reads
  `prior_context`, so the assumption holds — revisit if that changes.
