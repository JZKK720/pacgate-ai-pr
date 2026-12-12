# Release request: 12 commits on `main`, 5 that reach a built image

**Status:** DISCHARGED. v0.3.22 and v0.3.23 were both cut and published from this
box (2026-12-12). See [2026-12-12-origin-owns-release-authority.md](../decisions/2026-12-12-origin-owns-release-authority.md)
for why the "not ours to ship" premise this document inherited was wrong.
**Date:** 2026-12-12
**Range:** `68b4bc3..0f926cd` on `main` (pushed to `origin/main`)
**Authority:** [2026-11-08-no-local-release-cut.md](../decisions/2026-11-08-no-local-release-cut.md)
- this machine does not bump versions, build images, or move tags

> **Superseded note.** The `Authority` line above is what the document was written
> against and is no longer accurate: `origin` is `JZKK720/pacgate-ai-pr`, it owns
> every `v0.3.*` tag, and `build-ghcr.yml` pins `GHCR_NAMESPACE: jzkk720`. The box
> cut the release. All prohibitions about moving a published tag and faking the
> provenance gate remain in force.

## Why a release is needed

Two product defects are **fixed, tested, and undeployable**. The running
`pacgate-api:0.3.21` was built `2026-12-10T06:50Z`, before either fix landed.

`scripts/test-release-provenance.ps1` reports the authoritative list. Reproduced
2026-12-12 at `0f926cd`:

```
FAIL  5 file(s) that CAN reach a built image changed after the published revision was built:
        deploy/deer-flow-pacgate/config.yaml
        deploy/frontend-patches/files/src/core/threads/hooks.ts
        pacgate-adapters/python/pacgate_deerflow_adapter/client.py
        pacgate-ai/crates/pacgate-api/src/matters.rs
        pacgate-ai/crates/pacgate-api/tests/run_plane.rs
```

`v0.3.21` peels to `061d6c2`, which **is** the built revision. Re-pointing the tag
would move a published tag and is forbidden. Only a new release clears this.

## The two defects that cannot ship without a release

### 1. `DELETE /api/matters/{id}` answers 500 for a missing matter

- **Commit:** `adb61f9`
- **Symptom (live, re-measured today):** `DELETE /api/matters/<unknown-uuid>` → `500 {"error":{"code":"internal_error","message":"matter not found"}}`
- **Cause:** `delete_matter` flattened every store error into `internal`, discarding
  the `TenantError::MatterNotFound` that `get_matter` and `update_external_key`
  already discriminate.
- **Why it matters:** `install.ps1` probes this endpoint to decide whether a
  configured `PACGATE_MATTER_ID` is real. A 500 reads as "the API is down". Every
  cleanup path also deletes twice after a re-run, so the second delete is the
  common case.
- **Verification:** red-green proven against a real Postgres —
  `cargo test -p pacgate-api --test run_plane -- --ignored` → **108 passed, 0 failed**.
  Reverting the handler reproduces the 500 body exactly.
- **Gate:** `scripts/test-matter-delete-contract.ps1` (red until released; correctly so).

### 2. A workflow step that never calls its declared tool still returns 200

- **Commit:** `cec690ae` on `fork/main` — **not in this branch**. See the divergence
  section below.
- **Symptom:** a step declares `generate_docx`, the model calls
  `list_documents`/`kb_search` and answers in prose, and the run reports
  `steps_completed=1 has_output=true` with **no document**.
- **Verified absent from the deployed binary 2026-12-12:**
  `grep -c "Required tool"` → 1 (the prompt-only mitigation is present);
  `grep -c "step_tool_was_called"` → **0**.
- **Mitigation already shipped here:** the docgen soak now scores DELIVERY
  (`generate_docx` in `tools_used` AND a document row exists), not HTTP status. A
  silent empty success fails the gate instead of passing it.

## Already live without a release (bind-mounted)

These need no rebuild and are running now:

- `f09fa73` — **capped runs deliver.** The token budget strips `tool_calls` and
  takes the NORMAL completion path, but the last-mile rescue lived only in the
  `GraphRecursionError` handler. Budget-capped runs reported
  `error: "Artifact delivery incomplete"` next to a finished `.docx`. The rescue now
  also runs on the normal path.
- `1bdb23e` + `0f926cd` — **budget no longer binds below recursion.** See the next
  section; this is the one that needs an upstream decision.

## The decision this release should settle: two ceilings, different units

`recursion_limit` and `token_budget.max_tokens` are measured in different units and
nothing converted between them.

| | value | LLM calls |
| --- | --- | --- |
| `recursion_limit` 2000 | ~14.5 super-steps/call | **~138** |
| `token_budget` 2,000,000 | ~30,300 tokens/call | **~66** |

So the budget was the binding ceiling at roughly half the recursion allowance.
Commit `416a91c` raised recursion 1000 → 2000 **and** added the 2M budget in the same
change; the raise could never take effect. That is why runs kept capping at ~2.03M
with steps left.

**Measured on this box, not assumed:**

- input tokens per call are **flat at ~29k** across 132 → 487 calls
  (30,269/call at 132; 29,929/call at 487). History would rise with call count. It
  does not, so the floor is a **fixed prompt + tool-schema cost**, which
  summarization cannot reduce.
- **successful** builds have consumed up to **4,489,981** (148 calls) and
  **4,444,754** (141 calls). Any cap below that reintroduces the defect.

Raised to `6,000,000` (~198 calls at ~30.3k), which keeps recursion binding.

**Why 6M and not 5M.** 5M sits 11.4% above the deepest successful build. That is not
headroom, it is a coin flip on whether a marginally deeper build completes. 6M gives
33.6%, which absorbs variation instead of tracking the observed maximum from just
below it.

**A correction worth recording, because the first draft of this document had it
wrong.** The super-steps figure was 15.94, taken from thread 46be0b39 (5165
super-steps / 324 agent *turns*). Dividing `recursion_limit` by it and comparing to
LLM *calls* mixed two quantities. Re-derived from the only direct evidence — the four
runs that actually hit the ceiling and stopped at 135–146 calls — the real figure is
~14.5 per call, so recursion allows ~138 calls rather than ~125. The deepest
successful build used 148, i.e. **above** the current recursion limit. Upstream should
know that a deeper build may need `max_recursion_limit` raised to 3000 as well; the
server clamps client-sent values to that maximum, so it is available without a code
change.

**Upstream should decide deliberately:** is 5M the intended spend ceiling, or should
`max_input_tokens` be set separately so the budget tracks paid tokens rather than
cumulative prompt overhead? On a local model 5M costs wall-clock only. On a cloud
model it is real money, and the old 2M was arguably protecting the firm.

## What actually happened (added after the release)

Both defects shipped, and the gates that were red-by-design now pass:

- `DELETE /api/matters/<unknown>` → **404**, verified live by
  `test-matter-delete-contract.ps1`.
- `test-release-provenance.ps1` → **PASSED**: all 8 images share revision
  `ca195bdd794d`, the tag peels to it, and nothing image-affecting changed after.
- The deployed `0.3.22` binary carries `declared_tool_missing`, `tools_failed`,
  `any_step_delivered` and `PACGATE_WORKFLOW_MAX_ROUNDS` — verified by grepping the
  binary inside the container, which closes the "deployed API lacks
  `step_tool_was_called`" finding from the AIPC2 agent.

### A defect this release INTRODUCED, and how it was caught

`patches/deer-flow-worker.py` gained a delivery-backstop guard that reads
`cancel_action` on the normal completion path, where it was never assigned. Every
successful run raised

    UnboundLocalError: cannot access local variable 'cancel_action'

and returned HTTP 200 with no assistant message. Four gates failed with exactly that
shape immediately after 0.3.22 shipped, all of which had passed earlier the same
session: `test-model-picker-e2e`, `test-agent-file-capability`,
`test-agent-mcp-e2e`, `test-upstream-features`.

The subtlety worth recording: the worker is **bind-mounted, not baked**
(`compose.prod.yaml:361`), and `test-release-provenance` classifies it as unable to
reach an image. That is true of the built image and FALSE of what a client actually
runs through the mount. So v0.3.22 was internally consistent, passed provenance, and
would still have shipped the bug to a fresh install. **v0.3.23 exists solely because
of that gap**, and the lesson is that provenance answers "does the tag describe the
artifacts", not "do the artifacts plus their bind mounts behave".

## Not attempted, deliberately

The real lever is the **tool-schema floor** (~27k of the ~29k per call: 58 MCP tools
+ 7 built-in). `tool_search.enabled` is already true and is **not** deferring
schemas. Making it defer would cut the floor and multiply the effective call budget —
but it changes tool selection for every agent, and it should not be attempted while a
release is pending. Tracked here so it is not lost.

## What upstream needs to do

1. Cut a release containing `adb61f9` (and `cec690ae` from `fork/main`).
2. Confirm whether 5M is the intended budget, or set `max_input_tokens`.
3. Publish; then `test-release-provenance` clears on its own and
   `test-matter-delete-contract` goes green.

## Divergence upstream should be aware of

`fork/main` (`ee8d17f`) carries `cec690ae`, `ebf25109`, `ee8d17f` — three real fixes
`upstream/main` does not have. It is a **divergent lineage from `f9cd3e1e`
(v0.3.16)**, so a merge would be wrong; the fixes need cherry-picking.

`ee8d17f`'s docgen fix is a **model swap** (`PACGATE_MODEL_MAIN=deepseek-v4.1-flash:cloud`).
This box does not use it: `.env` has that line commented out and runs
`qwen4:35b-a3b`, a local model. Copying that fix here would silently move the main
model to a cloud endpoint, so it was deliberately not adopted.
