# Plan 042: carry resolved tool arguments across workflow steps

**Status:** IMPLEMENTED - live-measured on a dev-local pacgate-api image built from the branch (2026-12-28): `find_in_document` x27 -> x7, `no step looped on a single tool 20+ times` PASS, multistep contract 11 passed; doc-generation e2e 19 passed.
**Written against:** `main` @ `b2a10e3`
**Effort:** M (one crate, ~150 lines + tests)
**Risk of the fix:** LOW-MEDIUM — touches the step message builder that plans 038-041 already modified, so it will conflict textually with any rebase of those.

---

## Why this exists

A 3-step workflow (`贷款与银团协议审阅`: read_document -> find_in_document -> generate_docx)
called `find_in_document` **27 times in a single step**, reproducibly on every run.

Measured 2026-12-14 with `scripts/test-multistep-workflow.ps1`:

    [Find key clauses] tool=find_in_document used=find_in_document x27

The identical-call loop detector does NOT fire, because the arguments differ on each
call. So the step burns rounds, and on a longer chain it burns the recursion budget
instead of stopping.

### Root cause (two layers, both verified)

**Layer 1 — the step receives no tool results, only prose.**

`pacgate-ai/crates/pacgate-agent/src/workflow_executor.rs`:

```rust
let mut prior_context: Vec<String> = Vec::new();          // L245
// ...
let user_message = build_step_message(step, &prior_context, matter_id);  // L259
// ...
if let Some(ref content) = turn_result.content {
    prior_context.push(content.clone());                  // L328 — PROSE ONLY
}
```

`prior_context` is `Vec<String>`. Step 1's `list_documents` call resolved a real
`document_id`, but that identifier never reaches step 2. Step 2 is told:

    ## Required tool
    Call `find_in_document` to complete this step. ...

...and nothing else. To call `find_in_document` the model needs a `document_id`, so it
re-resolves it (via `list_documents`) before each probe. Each probe uses a different
query for "critical clauses", so every call's arguments differ — which is exactly the
signature the duplicate detector ignores.

**Layer 2 — the workflow definitions carry no prompting either.**

Every step in this deployment has `parameters = {}`. Verified via the API on
`00000000-0000-0000-0000-000000000a01` and `00000000-0000-0000-0000-000000001005`:
`has_params=False` on every step. So `extract_system_prompt` returns `None` and the
model gets no guidance on how many searches constitute "done".

Layer 3 is also available and currently unused: `StepResult` already carries
`tools_used`, `citations`, `tools_failed`, `content` (L27-70) — all discarded at L328.

## Scope

**In scope:** make a step's RESOLVED tool arguments available to the next step's message.

**Out of scope (do not do here):**
- Changing the workflow YAML schema or requiring authors to write prompts (that is a
  content fix for 200+ workflows; separate decision).
- Changing the loop detector's duplicate threshold.
- Anything in `pacgate-api` or the adapters.

## Approach

Capture the resolved arguments per step, and render them into the next step's message.

1. **Add a field to `StepResult` for resolved arguments.**
   `StepResult` derives `Deserialize`, so the field MUST carry `#[serde(default)]` or
   old checkpoints/fixtures fail to load. Use a name that says it is observed, not
   declared:

   ```rust
   /// Tool arguments the step ACTUALLY resolved, keyed by tool name, from the
   /// successful calls only. `None` when the step called nothing.
   #[serde(default)]
   pub resolved_args: Vec<serde_json::Value>,
   ```

2. **Populate it in the success arm** where `turn_result` is already in scope (the same
   place `tools_used` is set, ~L307). Take the arguments from the `ToolCall`s that
   succeeded: `turn_result.tool_calls_made` names the tools, but the ARGUMENTS live on
   the calls themselves. That means the arguments must be threaded out of
   `AgentTurnResult` — add `tool_calls_resolved: Vec<(String, serde_json::Value)>` there
   alongside the existing `tool_calls_made`, populated in the same loop that already
   records `tool_calls_failed`.

3. **Render them into the next step's message.** In `build_step_message`, after the
   "Required tool" block, add:

   ```rust
   ## Values already resolved by earlier steps
   - document_id: 7ba76aa8-...   (from "Read loan agreement" via read_document)
   ```

   Only include scalars that look like identifiers (uuid-shaped) or that appeared as
   the value of a known id-like key (`document_id`, `matter_id`, `thread_id`). Rendering
   arbitrary arguments risks pasting whole document bodies into the prompt.

4. **Say what to do when a search returns nothing.** Extend the "Required tool" block:

   ```
   Call `<tool>` to complete this step. Do not substitute a different tool, and do not
   stop after gathering context. If a search returns no matches, that IS the result -
   report it and finish. Do not re-run the same tool with reworded queries.
   ```

   This is the cheap half of the fix and is worth doing even if steps 1-3 slip, because
   it converts an unbounded retry loop into a bounded one.

## Done criteria

Run against the live stack:

```powershell
pwsh -File scripts/test-multistep-workflow.ps1
```

- `[PASS] no step looped on a single tool 20+ times` — was `find_in_document x27`.
- The log line for step 2 shows a bounded call count (expected 1-3, not 27).
- All existing assertions still pass (steps_total=3, delivered=True, docx exists).

Additionally:

```powershell
cd pacgate-ai; cargo test -p pacgate-agent -p pacgate-api
```

- All pass. Add ONE unit test: `build_step_message` with a `prior_context` containing a
  resolved `document_id` renders it under "Values already resolved by earlier steps",
  and a `content`-only context does NOT.

## Escape hatches

- If threading arguments out of `AgentTurnResult` turns out to require changing the
  provider response types, STOP and report - that is a much larger change and the
  `content`-only plus "if a search returns nothing" combination (step 4) should ship
  first as a standalone mitigation.
- If the conflict with plans 038-041 is non-trivial, land step 4 alone first: it is
  independent of everything else and reduces the loop on its own.

## Maintenance note

`build_step_message` is the single chokepoint for what a workflow step is told. Every
future "the model did the wrong thing in a workflow" defect will be examined here first.
Keep the message additive and keep the "Required tool" block's wording stable - plan 038
pins it, and `test-multistep-workflow.ps1` reads the behaviour, not the text.

When `checkpoint_channel_mode` changes to `delta`, nothing here is affected: this is
message construction, not persistence.
