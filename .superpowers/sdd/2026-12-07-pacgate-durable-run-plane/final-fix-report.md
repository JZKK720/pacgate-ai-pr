# Final review fix wave

## Scope and result

- Worktree: `C:\Users\1\github-pr\pacgate-ai-pr-model-roster`
- Branch: `fix/qm-live-provider-sync`
- Base reviewed: `a4340cd`
- Result: all seven findings fixed and the full verification contract passes.
- The existing OfficeCLI batch behavior at `f009ba6` remained green.

## Findings fixed

1. Mutating dispatch now atomically claims a content-derived `operation_id`
   inside the per-run dispatch fence. A second identical call receives an
   ordinary tool error and cannot invoke the document store again. START and
   END recovery is paired by both `operation_id` and `toolCallId`.
2. `ToolEnd.resultDigest` hashes the actual safe `ToolResult.content`.
   Raw result content remains in memory for the model conversation only.
3. Successful `generate_docx`, `edit_document`, and `replicate_document`
   completions write artifact-reference rows and replay-safe `CUSTOM(artifact)`
   events in the same owned dispatch transaction as ToolEnd.
4. `agent_runs.cancel_requested_at` commits independently of the mutating
   fence. Running work remains leased; current END/artifact completion can
   commit; the worker observes cancellation at its next boundary.
5. Migration 011 now uses `pacgate_core_migrations` and one exact marker to
   guard destructive DDL and repair backfills. Additive DDL remains
   idempotent and no RAG/pgvector table is required.
6. Worker retention drains up to 64 bounded 100-run batches within a 10-second
   catch-up deadline, stopping on zero/partial work or budget exhaustion.
7. AG-UI SSE ends on scoped `NotFound` and stored `InvalidData`; database and
   transient failures retain bounded retry behavior.

## TDD evidence

All failures below were observed before the corresponding implementation.

### 1. Real result digest

```powershell
cargo test -p pacgate-agent durable_tool_end_digests_track_distinct_result_content --locked
```

RED:

```text
test tests::durable_tool_end_digests_track_distinct_result_content ... FAILED
assertion `left != right` failed: successful results with distinct content must not share a digest
left: "4062edaf750fb8074e7e83e0c9028c94e32468a8b6f1614774328ef045150f93"
right: "4062edaf750fb8074e7e83e0c9028c94e32468a8b6f1614774328ef045150f93"
test result: FAILED. 0 passed; 1 failed
```

GREEN:

```text
test tests::durable_tool_end_digests_track_distinct_result_content ... ok
test result: ok. 1 passed; 0 failed
```

### 2. Mutating operation deduplication and artifacts

```powershell
cargo test -p pacgate-api --test run_plane duplicate_mutating_calls_in_one_provider_response_dispatch_once --locked -- --ignored --test-threads=1
cargo test -p pacgate-api --test run_plane worker_commits_generated_and_edited_artifacts_before_retention --locked -- --ignored --test-threads=1
```

RED:

```text
identical mutating calls from one provider response share one operation
left: 2
right: 1

left: []
right: [(edited document, "edited", "completed"), (generated document, "generated", "completed")]
```

GREEN:

```text
duplicate_mutating_calls_in_one_provider_response_dispatch_once ... ok
worker_commits_generated_and_edited_artifacts_before_retention ... ok
```

The artifact test now also covers replication and verifies three references
survive event retention.

### 3. Durable cancellation during a blocked mutating tool

```powershell
cargo test -p pacgate-api --test run_plane blocked_mutating_dispatch_persists_cancel_without_waiting --locked -- --ignored --test-threads=1
```

RED:

```text
cancellation must commit without waiting for the external operation: Elapsed(())
```

GREEN:

```text
blocked_mutating_dispatch_persists_cancel_without_waiting ... ok
```

The response returned `cancelling`; `cancel_requested_at` was readable while
the backing mutating call was still blocked.

### 4. Migration 011 one-time guard

```powershell
cargo test -p pacgate-api --test run_plane migration_011_guards_destructive_repair_on_startup_rerun --locked -- --ignored --test-threads=1
```

RED:

```text
relation "pacgate_core_migrations" does not exist
```

GREEN:

```text
migration_011_guards_destructive_repair_on_startup_rerun ... ok
fresh_core_schema_migrates_without_rag_tables_or_pgvector_dependency ... ok
```

The focused `migration_` suite passed all six migration/backfill tests, and the
fresh-schema test hid pgvector from `search_path` and created no RAG tables.

### 5. Retention catch-up

```powershell
cargo test -p pacgate-api --test run_plane worker_retention_cycle_catches_up_past_one_batch --locked -- --ignored --test-threads=1
```

RED:

```text
one worker retention cycle must drain a bounded multi-batch backlog: Elapsed(())
```

GREEN:

```text
worker_retention_cycle_catches_up_past_one_batch ... ok
```

The complete `retention_` subset passed 11 tests, including the existing hard
batch cap and pruning-authority checks.

### 6. Permanent SSE failures

```powershell
cargo test -p pacgate-api --test run_plane sse_ends_when_run_disappears_after_admission --locked -- --ignored --test-threads=1
cargo test -p pacgate-api --test run_plane sse_ends_on_corrupt_terminal_event_data --locked -- --ignored --test-threads=1
```

RED:

```text
missing scoped run must permanently end the SSE stream: Elapsed(())
invalid stored data must permanently end the SSE stream: Elapsed(())
```

GREEN:

```text
sse_ends_when_run_disappears_after_admission ... ok
sse_ends_on_corrupt_terminal_event_data ... ok
```

The complete `sse_` subset passed all three tests.

## Required verification

```text
cargo test -p pacgate-agent --locked
  20 passed; 0 failed; doc-tests 0

cargo test -p pacgate-api --lib --locked
  175 passed; 0 failed

cargo test -p pacgate-api --test run_plane --locked -- --ignored --test-threads=1
  85 passed; 0 failed; 0 ignored; 1 filtered

cargo check -p pacgate-api --all-targets --locked
  finished successfully

git diff --check
  clean

pwsh -NoProfile -File scripts\test-prompt-officecli-selectors.ps1
  RESULT: 10 passed, 0 failed

pwsh -NoProfile -File scripts\test-officecli-mcp.ps1 -Image ghcr.io/jzkk720/deer-flow-pacgate:0.3.17
  RESULT: 16 passed, 0 failed
```

## Commits

- `1a360497587eaf659d31deb712a37ab622738383`
  - `fix(runs): complete durable final review wave`
  - Contains the seven fixes, migration, and focused tests.
- The final report is committed in a separate report-only commit after the
  functional commit so it can cite the verified functional commit hash.

## Files

- `pacgate-ai/crates/pacgate-agent/src/lib.rs`
- `pacgate-ai/crates/pacgate-api/src/agui.rs`
- `pacgate-ai/crates/pacgate-api/src/run_events.rs`
- `pacgate-ai/crates/pacgate-api/src/run_store.rs`
- `pacgate-ai/crates/pacgate-api/src/run_types.rs`
- `pacgate-ai/crates/pacgate-api/src/run_worker.rs`
- `pacgate-ai/crates/pacgate-api/tests/run_plane.rs`
- `pacgate-ai/migrations/011_agent_run_plane.sql`
- `.superpowers/sdd/2026-12-07-pacgate-durable-run-plane/final-fix-report.md`

No Cargo or lockfile update was required.

## Self-review

- Mutating START, side effect, ToolEnd, artifact rows, and artifact events are
  serialized by the existing advisory fence; completion writes are
  transactional.
- A process loss between START and END remains recoverable as
  `interrupted_unknown` and no mutating operation is blindly replayed.
- Operation dedup is run-scoped and content-derived; source tool-call identity
  remains available on each ToolEnd and recovery check.
- Tenant, matter, principal, actor, and document-scope checks remain unchanged
  and all integration scope tests stayed green.
- Journal payloads contain only IDs, digests, safe labels, and safe lineage.
  Raw tool results and document content are not persisted.
- Cancellation intent is internal to run storage and can coexist with the
  existing lease; it does not claim arbitrary provider/tool interruption.
- Retention remains worker-only and preserves terminal authority plus artifact
  references. It cannot run from HTTP.
- SSE still waits through database/transient errors, but now ends for permanent
  deleted/corrupt scoped data while preserving pruned-terminal completion.

## Concerns

- Retention intentionally has a finite 64-batch/10-second cycle budget.
  Unusually large backlogs above that cap remain for the next worker cycle
  rather than holding the worker indefinitely.
- Cancellation is boundary-safe by design; an in-flight provider or external
  tool is allowed to return, and the worker evaluates committed END/artifact
  evidence before terminalizing.
- No other concerns found. The shared untracked
  `deploy/frontend-patches/files/node_modules/` directory was not touched.

## Follow-up: recovered cancellation with an abandoned mutation

The early recovery branch in `RunWorker::execute_claimed` now routes every
durable cancellation request through `finalize_cancellation`. That branch
checks unresolved mutating START events and preserves `InterruptedUnknown`
when no matching ToolEnd/operation result exists. Runs with no mutating START
still terminalize as `Cancelled`.

Focused TDD command:

```powershell
cargo test -p pacgate-api --test run_plane recovered_cancellation_ --locked -- --ignored --test-threads=1
```

RED:

```text
recovered_cancellation_after_abandoned_mutation_is_interrupted_unknown ... FAILED
left: Cancelled
right: InterruptedUnknown
recovered_cancellation_without_mutation_is_cancelled ... ok
test result: FAILED. 1 passed; 1 failed
```

GREEN:

```text
recovered_cancellation_after_abandoned_mutation_is_interrupted_unknown ... ok
recovered_cancellation_without_mutation_is_cancelled ... ok
test result: ok. 2 passed; 0 failed
```

The abandoned-worker test cancels while the backing mutating tool is blocked,
aborts the original worker before ToolEnd, expires its lease, lets a replacement
claim, and verifies one START, zero ENDs, one total mutation attempt, and no
executor redispatch before `InterruptedUnknown` terminalization.

Follow-up verification:

```text
cargo test -p pacgate-api --test run_plane --locked -- --ignored --test-threads=1
  87 passed; 0 failed; 0 ignored; 1 filtered

cargo test -p pacgate-agent --locked
  20 passed; 0 failed; doc-tests 0

cargo test -p pacgate-api --lib --locked
  175 passed; 0 failed

cargo check -p pacgate-api --all-targets --locked
  finished successfully
```
