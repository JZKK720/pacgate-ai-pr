# Plan 038: Enforce that a workflow step called the tool it declares

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**:
> `git diff --stat 480154d..HEAD -- pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs pacgate-ai/crates/pacgate-api/src/workflows.rs`
> If either file changed since this plan was written, compare the
> "Current state" excerpts against the live code before proceeding; on a
> mismatch, treat it as a STOP condition.

## Status

- **Priority**: P1
- **Effort**: M
- **Risk**: MED
- **Depends on**: none
- **Category**: bug
- **Planned at**: commit `480154d`, 2026-12-12

## Why this matters

A workflow step declares the tool it exists to run (`step.tool`, e.g.
`generate_docx`). Today the executor **never checks that the tool was called**. It
copies `step.tool` into the result, records whatever tools the model actually used,
and reports `has_output = final_content.is_some()` — which is true for a model that
answered in prose instead of producing the artifact.

Measured consequence: the `项目概况表编制` step declares `generate_docx`, the model
called `list_documents` and `kb_search`, and the run returned **HTTP 200 with no
document**. That is a silent empty success: the caller has no way to distinguish it
from a real result, and the only assertion available was "the file exists", which
fails later and further away from the cause.

A partial mitigation already shipped (the `## Required tool` prompt block, see
Current state) and it works on the current model — the docgen gate now delivers 8 of
8. But a prompt is a probability, not a guarantee: a model swap, a longer context, or
a tool-schema change can reintroduce the prose answer with no signal. This plan adds
the guarantee.

## Current state

Files involved:

- `pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs` — runs each step and
  builds `StepResult`. 286 lines.
- `pacgate-ai/crates/pacgate-api/src/workflows.rs` — maps `StepResult` onto the HTTP
  response (`tools_used`, `max_rounds_reached`).

The executor loop, `workflow_executor.rs:165-215` (abridged to the load-bearing
lines):

```rust
for (i, step) in workflow.steps.iter().enumerate() {
    ...
    let turn_result = self
        .agent
        .run_with_router(router, vec![], &user_message, combined_prompt.as_deref(), matter_id)
        .await?;

    let step_result = StepResult {
        step_name: step.name.clone(),
        tool: step.tool.clone(),
        content: turn_result.content.clone(),
        citations: turn_result.citations.clone(),
        tools_used: turn_result.tool_calls_made.clone(),
        max_rounds_reached: turn_result.max_rounds_reached,
    };
    ...
    results.push(step_result);
}

let final_content = results.iter().rev().find_map(|r| r.content.clone());

info!(
    workflow = %workflow.name,
    steps_completed = results.len(),
    has_output = final_content.is_some(),   // <-- accepts prose as "output"
    "workflow execution complete"
);
```

`StepResult` is defined at `workflow_executor.rs:25-40`; `tools_used: Vec<String>` at
line 31. The prompt mitigation already present, `workflow_executor.rs:76-92`:

```rust
if !step.tool.trim().is_empty() {
    msg.push_str(&format!(
        "## Required tool\n\nCall `{}` to complete this step. Do not substitute a \
         different tool, and do not stop after gathering context.\n\n",
        step.tool
    ));
}
```

`tools_used` contains the **wire names** the model called (e.g. `generate_docx`,
`list_documents`). `run_with_router` returns
`AgentTurnResult { content, citations, tool_calls_made, max_rounds_reached }`; do not
change that type.

Repo conventions that apply:

- Errors use `PacgateError` and propagate with `?`. The executor already returns
  `Result<WorkflowResult, pacgate_core::PacgateError>`.
- Logging uses `tracing::{info, warn}` with structured fields — match the existing
  `info!(workflow = %…, steps_completed = …)` shape two lines below the change.
- Tests live in `#[cfg(test)] mod tests` at the bottom of the same file and are named
  as sentences (`fn step_message_names_the_declared_tool()`). Match that.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Compile workspace | `cargo check --workspace` (run inside `pacgate-ai/`) | exit 0 |
| Unit tests (this crate) | `cargo test -p pacgate-agent` | all pass |
| Live docgen gate | `pwsh -NoProfile -File scripts/test-document-generation-e2e.ps1 -FailureRateRuns 3` | `every one of 3 consecutive runs DELIVERED a document` |

## Scope

**In scope**:
- `pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs`

**Out of scope**:
- `pacgate-ai/crates/pacgate-api/src/workflows.rs` — the response shape already
  carries `tools_used` and `max_rounds_reached`; adding a new field would ripple into
  frontend types. Do not change it.
- `deploy/client-bundle/deer-flow-skills/deliverable-docx/SKILL.md` — do not edit
  prompts. This plan is about the guarantee, not the guidance.
- The `## Required tool` prompt block — leave it exactly as-is. It is the cheap
  mitigation; this plan adds the backstop, it does not replace the nudge.
- Any change to `AgentTurnResult` or `AgentLoop::run_with_router`.

## Git workflow

- Branch: `advisor/038-step-tool-check`
- Commit style: conventional commits, matching `git log` (e.g.
  `fix(agent): a workflow step must call the tool it declares`).
- Do NOT push or open a PR unless the operator instructed it.

## Steps

### Step 1: Make the failure observable, not fatal (first change, smallest blast radius)

In `workflow_executor.rs`, add a field to `StepResult` recording that the declared tool
was not called:

```rust
/// True when the step declared a tool and the turn did not call it.
///
/// A step that declares `generate_docx` and answers in prose is a SILENT
/// EMPTY SUCCESS: the route returns 200 and no artifact exists. Recording it
/// makes that state visible to a caller without changing the status code,
/// because some workflows legitimately answer in prose for some steps.
///
/// `#[serde(default)]` is REQUIRED, not stylistic: `StepResult` derives
/// `Deserialize` (line 25), and a checkpoint or fixture written before this
/// field existed would otherwise fail to deserialize.
#[serde(default)]
pub declared_tool_missing: bool,
```

Populate it in the loop, immediately after `turn_result` is available:

```rust
let declared_tool_missing = !step.tool.trim().is_empty()
    && !turn_result.tool_calls_made.iter().any(|t| t == &step.tool);
if declared_tool_missing {
    tracing::warn!(
        step = i,
        name = %step.name,
        declared = %step.tool,
        used = ?turn_result.tool_calls_made,
        "step declared a tool and never called it; the answer is prose, not an artifact"
    );
}
```

Add `declared_tool_missing` to the `StepResult { … }` literal.

**Verify**: `cargo check --workspace` → exit 0.

### Step 2: Make `has_output` honest

`has_output` currently means "some step produced text". Change it so a workflow whose
every step missed its declared tool is not reported as having output:

```rust
let any_declared_missing = results.iter().any(|r| r.declared_tool_missing);
let final_content = results
    .iter()
    .rev()
    .find_map(|r| if r.declared_tool_missing { None } else { r.content.clone() });

info!(
    workflow = %workflow.name,
    steps_completed = results.len(),
    has_output = final_content.is_some(),
    declared_tool_missing = any_declared_missing,
    "workflow execution complete"
);
```

Rationale for the filter: the prose from a step that skipped its tool is the *thing
that was mistaken for a result*. Preferring a later step's real output, and skipping
the prose, makes `final_content` mean what callers already assume.

**Verify**: `cargo check --workspace` → exit 0.

### Step 3: Unit tests

Add to the existing `#[cfg(test)] mod tests` at the bottom of the file. Use a
`StepResult` literal directly — do not construct an `AgentLoop`, which needs a router
and dispatcher:

1. `fn a_step_that_skipped_its_declared_tool_is_flagged()` — `tools_used:
   vec!["list_documents".into()]`, `tool: "generate_docx"`, `declared_tool_missing:
   true`; assert the flag survives into the returned struct.
2. `fn a_step_that_called_its_declared_tool_is_not_flagged()` — `tools_used` contains
   `generate_docx`.
3. `fn an_empty_declared_tool_is_never_flagged()` — `tool: ""` with any `tools_used`;
   a step that declares nothing is not missing anything.

These are pure-data tests. If you find yourself needing a live model, stop — you have
gone out of scope.

**Verify**: `cargo test -p pacgate-agent` → all pass, including 3 new tests.

### Step 4: Prove the live path still delivers

**Verify**:
`pwsh -NoProfile -File scripts/test-document-generation-e2e.ps1 -FailureRateRuns 3`
→ `every one of 3 consecutive runs DELIVERED a document`, `20 passed, 0 failed`.

This step is not optional. The change alters which content becomes `final_content`,
and the gate asserts a real `.docx` on disk with CJK text intact.

**Important**: this edit is to a Rust crate, so the live stack keeps running the OLD
binary until an image is built. If the gate fails after your change, verify against
your build, not the released image:
`cargo test -p pacgate-agent` plus the unit tests are your evidence in that case.
Do NOT attempt to rebuild or redeploy — that is out of scope and forbidden by
`docs/superpowers/decisions/2026-11-08-no-local-release-cut.md`.

## Test plan

- 3 unit tests in `workflow_executor.rs` (pure data, no live model).
- The live docgen gate as an integration check, acknowledging it exercises the
  released image unless the executor has a local build.
- Structural pattern to follow: the existing
  `fn step_message_names_the_declared_tool()` in the same file.

## Done criteria

ALL must hold:

- [ ] `cargo check --workspace` (in `pacgate-ai/`) exits 0
- [ ] `cargo test -p pacgate-agent` exits 0 with 3 new tests
- [ ] `grep -c "declared_tool_missing" pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs` ≥ 4
- [ ] The new field carries `#[serde(default)]` (`grep -B2 "declared_tool_missing: bool" …` shows it)
- [ ] `git status` shows only `workflow_executor.rs` modified
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back if:

- `StepResult` no longer has a `tools_used: Vec<String>` field (the codebase drifted).
- Adding the field requires touching `pacgate-api/src/workflows.rs` — that means the
  response type is coupled in a way this plan did not anticipate; report rather than
  spreading the change.
- `cargo test -p pacgate-agent` fails for a reason unrelated to your three new tests
  (pre-existing failure) — report it, do not "fix" it in this plan.
- You conclude the right answer is to return an **error** instead of a flag. That is a
  deliberate product decision with a blast radius this plan avoids; report the
  tradeoff instead of implementing it.

## Maintenance notes

- If a workflow ever legitimately declares a tool and expects prose (an advisory
  step), `declared_tool_missing` will be true and `final_content` will skip its text.
  That is why step 2 filters rather than errors. If such a step appears, the fix is an
  explicit `optional_tool: true` in the workflow YAML — a separate plan.
- A reviewer should check that the filter in step 2 cannot drop the ONLY output when
  every step is prose. Note it currently leaves `final_content = None` in that case,
  which is the honest answer and is what `has_output = false` reports.
- Deferred deliberately: making the route return non-200 on a missing declared tool.
  That changes the contract every existing workflow client depends on.
