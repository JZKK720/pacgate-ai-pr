# Upgrade harness hardening for existing AIPCs

Status: approved for execution by the requested verification-first scope, 2026-12-02.

## Intent

Make an existing-client upgrade truthful: the schema reaches new behavior without
rewriting data on every restart, historical documents receive the same lineage and
entity-link treatment as newly uploaded documents, and the release workflow runs
the tests that currently execute only by hand.

## What is measured today

The 0.3.9 aggregate runner exits 0: 72 registered gates, 30 live-stack gates, and
the live legal journey pass. The result still misses four upgrade properties:

1. Migration 009 drops and recreates `kb_chunks.content_tsv` every API start.
2. Migration 010 creates `document_lineage` and `entity_links`, but backfills
   neither. The reference database has 38 versioned document families, only 2
   lineage edges, 38 sanitized chunks carrying 94 placeholder-token occurrences,
   and 0 entity links. 36 versioned families and 93 distinct chunk/token pairs
   therefore remain unmaterialized.
3. `test-rust-workspace.ps1` runs only `pacgate-redact`; the API, RAG, and DOCX
   tests that own the migration and retrieval behavior do not run in the aggregate
   suite or release workflow.
4. The aggregate runner can print `ALL ... GATES PASSED` while one or more gates
   exited 2 and were skipped, and CI verifies image publication without running
   the relevant Rust or upgrade-migration tests.

## Goals

- Apply migration 009's generated-column rewrite once, not on every startup.
- Backfill document supersession and entity links for pre-migration client data in
  one idempotent, all-or-nothing data-migration step.
- Prove the upgrade path against a populated scratch PostgreSQL database with
  versioned documents and sanitized chunks.
- Run the Rust workspace tests in the aggregate gate and release workflow.
- Report registered, passed, skipped, and failed gates separately.
- Keep the 0.3.9 artifacts and version pins unchanged until the hardening work has
  passed all validation.

## Non-goals

- Building an AG-UI UI consumer. No client path currently consumes `/api/agui/run`.
- Enabling `PACGATE_GRAPH_RETRIEVAL` by default. The backfill will make it ready,
  but it remains opt-in until a measured retrieval-quality gain exists.
- OpenUI, Univer, scoped service-token rollout, or OpenViking account-store
  conversion.
- A new version tag or image rebuild as part of the initial implementation.

## Constraints

- Existing client data is never used as a test fixture.
- Database upgrade tests use an isolated Docker PostgreSQL container and remove
  only that named container.
- All data migration writes are idempotent and atomic.
- Existing runtime behavior remains unchanged except that repeated startups stop
  rebuilding the CJK index and historical lineage becomes visible.
- Windows PowerShell 5.1-compatible scripts must remain readable and executable.

## Approaches considered

### 1. Targeted upgrade hardening - selected

Fix the measured migration and harness gaps, add a scratch-database test, then
broaden the existing release verification. This has the smallest blast radius and
closes the upgrade defect with evidence before changing product defaults.

### 2. Enable the new retrieval lane and AG-UI endpoint by default

This would make dormant features appear active, but there is no client consumer
for AG-UI and no quality measurement showing the entity-link path improves normal
queries. It would enlarge the release risk while the migration is still unproven.

### 3. Rebuild all upgrade behavior around a new migration framework

A generalized migration ledger could replace the current raw-SQL startup model,
but the repository does not need a framework to solve the two measured cases.
That approach would be a broad refactor rather than the smallest reliable fix.

## Design

### Migration 009

Replace the unconditional column drop with a `DO` block that inspects the stored
expression for `content_tsv`. It rewrites the generated column only when the
column is absent or still uses the old expression. The GIN index remains
idempotent through `CREATE INDEX IF NOT EXISTS`.

### Migration 010

Add a small `pacgate_data_migrations` marker table and one marker-protected
transactional `DO` block:

1. Build one supersession edge between every adjacent version in a
   `(tenant_id, matter_id, name)` family, ordered by `version`, `created_at`, and
   `id`.
2. Extract every `[A-Z]+_[0-9A-F]{16}` placeholder from sanitized chunks and
   insert one entity link per chunk/token pair.
3. Record the marker only after both writes succeed.

The marker keeps startup from rescanning the full corpus, while the PostgreSQL
`DO` transaction keeps a failed backfill retryable. `ON CONFLICT DO NOTHING`
preserves the rows written by the normal upload and sanitization paths.

### Upgrade migration test

Add `scripts/test-upgrade-migrations.ps1`. Against a throwaway
`pgvector/pgvector:pg16` container it will:

1. Apply the pre-010 schema.
2. Insert two versions of one document and a sanitized chunk carrying the same
   placeholder shape used by the Rust redactor.
3. Record the `content_tsv` physical attribute number after migration 009.
4. Apply migration 009 again and assert that the attribute number did not change.
5. Apply migration 010 and assert one lineage edge and one entity link exist.
6. Apply migration 010 again and assert the counts remain unchanged.

The test will fail on the current migration files for both named production
changes: migration 009 rewrites the column on the second run, and migration 010
does not backfill existing rows.

### Verification wiring

- Expand `test-rust-workspace.ps1` from `pacgate-redact` to
  `cargo test --workspace --all-targets`; retain the focused clippy ratchet for
  `pacgate-redact`.
- Register the migration test in `run-all-checks.ps1`.
- Change the aggregate final summary to report exact pass, skip, and failure
  counts. It may use the legacy `ALL ... GATES PASSED` wording only when nothing
  was skipped.
- Add a release-workflow verification job that runs the workspace tests and
  scratch migration test before either GHCR build starts.

### Documentation

Update the 0.3.9 upgrade runbook and the identity/retrieval design note to separate
three states: code present, migration applied, and feature enabled. Preserve the
no-data-loss and client-snapshot rules.

## Testing strategy

- **Primary infrastructure tier:** real PostgreSQL + pgvector in an isolated
  Docker container.
- **Primary unit/integration tier:** full Rust workspace tests.
- **Primary release tier:** the release workflow executes migration and workspace
  verification before image builds.
- **Primary live-stack tier:** the existing 30 live gates after the code change.
- **Fallback:** if a runner lacks Docker, the migration gate exits 2 with an
  explicit cannot-check reason; this does not pass as evidence.
- **Known non-UI gap:** this cycle does not validate an AG-UI consumer because
  none exists and none is being built.

## Acceptance criteria

1. The new migration gate fails before the migration changes and passes after.
2. Re-running migration 009 does not replace the generated column.
3. Existing versioned documents and sanitized placeholder chunks are backfilled
   idempotently.
4. `cargo test --workspace --all-targets` passes.
5. The aggregate runner exits 0 with exact pass/skip/failure accounting.
6. The release workflow blocks image builds on migration or Rust failures.
7. The live 0.3.9 stack remains healthy; no existing client data is modified
   during validation.
