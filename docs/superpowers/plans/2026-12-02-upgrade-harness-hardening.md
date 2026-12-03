# Upgrade Harness Hardening Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make existing-client upgrades apply historical lineage/entity data once, keep CJK migration startup idempotent, and block releases with the relevant Rust and database-upgrade tests.

**Architecture:** Keep the existing raw-SQL startup model. Migration 009 becomes expression-aware, migration 010 gains one marker-protected backfill, and a scratch-Postgres gate proves both behaviors. The local aggregate runner and release workflow then execute the workspace and migration tests while retaining explicit skip accounting.

**Tech Stack:** PowerShell 7/5.1, Docker, PostgreSQL 16 + pgvector, Rust/Cargo, GitHub Actions YAML.

**Spec:** `docs/superpowers/specs/2026-12-02-upgrade-harness-hardening-design.md`

## Global Constraints

- Existing client data is never used as a test fixture.
- Database upgrade tests use an isolated Docker PostgreSQL container and remove only that named container.
- All data migration writes are idempotent and atomic.
- Existing runtime behavior remains unchanged except that repeated startups stop rebuilding the CJK index and historical lineage becomes visible.
- Windows PowerShell 5.1-compatible scripts must remain readable and executable.
- Do not change release version pins or build a new image in this implementation.

## Review Focus

- Repeated startup on an already-migrated database must not replace `content_tsv`; Task 2 pins the physical column attribute number across two migration runs.
- Old multi-version families without existing lineage must receive adjacent supersession edges; Task 1 seeds `version=1` and `version=2` before migration 010 and expects exactly one edge.
- Re-running the backfill after new code writes an edge must not duplicate rows; Task 1 executes migration 010 twice and expects the same counts.
- A sanitized chunk with a valid redaction token must be linked, while non-token text must not create links; Task 1 seeds one token-bearing chunk and expects exactly one link.
- A runner without Docker must report `CANNOT CHECK`, not a pass; Task 1 asserts the gate exits 2 before container creation when Docker is unavailable.

---

### Task 1: Add the failing scratch-database upgrade test

**Files:**
- Create: `scripts/test-upgrade-migrations.ps1`
- Modify: `scripts/run-all-checks.ps1`

**Interfaces:**
- Consumes: `pacgate-ai/migrations/001_initial_schema.sql`, `002_rag_schema.sql`, `005_sanitization_state.sql`, `009_cjk_fulltext.sql`, `010_document_lineage.sql`
- Produces: exit 0 for correct one-time/idempotent migration behavior, exit 1 for a real migration defect, exit 2 when Docker cannot execute the check

- [x] **Step 1: Write the failing migration test**

Create `scripts/test-upgrade-migrations.ps1` with these behavioral assertions:

```powershell
# Fixture: one tenant, user, matter, two document versions, and one sanitized chunk
# containing [PERSON_0123456789ABCDEF].

Assert-Equal 1 $lineageCount "historical versions receive one supersession edge"
Assert-Equal 1 $entityLinkCount "sanitized placeholder tokens receive one entity link"
Assert-Equal $contentTsvAttributeBefore $contentTsvAttributeAfter "migration 009 keeps the generated column on rerun"
Assert-Equal $lineageCount $lineageCountAfterRerun "migration 010 does not duplicate lineage"
Assert-Equal $entityLinkCount $entityLinkCountAfterRerun "migration 010 does not duplicate entity links"
```

The script starts a uniquely named `pgvector/pgvector:pg16` container, applies migrations through `docker exec -i ... psql`, and removes only that named container in `finally`.

- [x] **Step 2: Register the test as a normal gate**

Add `scripts/test-upgrade-migrations.ps1` to `$gates` in `scripts/run-all-checks.ps1` immediately after `test-update-end-to-end.ps1`, with a comment explaining that installer rehearsal does not exercise populated-schema migration.

- [x] **Step 3: Run the new test to verify it fails for the measured reason**

Run:

```powershell
pwsh -NoProfile -File scripts\test-upgrade-migrations.ps1
```

Expected: exit 1; migration 009 changes the `content_tsv` attribute number and migration 010 leaves lineage/entity-link counts at 0.

### Task 2: Make migrations idempotent and backfill historical data

**Files:**
- Modify: `pacgate-ai/migrations/009_cjk_fulltext.sql`
- Modify: `pacgate-ai/migrations/010_document_lineage.sql`

**Interfaces:**
- Consumes: the pre-010 `documents`, `kb_chunks`, and CJK generated-column schema
- Produces: stable `content_tsv` on rerun, adjacent document lineage, chunk/token entity links, and marker row `010-lineage-entity-backfill-v1`

- [x] **Step 1: Make migration 009 expression-aware**

Wrap the `DROP COLUMN`/`ADD COLUMN` pair in a PostgreSQL `DO` block. It must replace the column only when its generated expression is absent or is not the expected CJK expression. Keep `CREATE INDEX IF NOT EXISTS`.

- [x] **Step 2: Add marker-protected data backfill to migration 010**

Create `pacgate_data_migrations(name text primary key, applied_at timestamptz not null default now())`.

Inside one `DO` transaction block:

1. Skip when `010-lineage-entity-backfill-v1` exists.
2. Insert adjacent lineage rows with `LEAD(id) OVER (PARTITION BY tenant_id, matter_id, name ORDER BY version, created_at, id)`.
3. Insert distinct chunk/token rows from `regexp_matches(content, '\[[A-Z]+_[0-9A-F]{16}\]', 'g')` where `sanitization_state = 'sanitized'`.
4. Insert the marker only after both DML statements succeed.

- [x] **Step 3: Run the migration test to verify it passes**

Run:

```powershell
pwsh -NoProfile -File scripts\test-upgrade-migrations.ps1
```

Expected: 5 passed, 0 failed, exit 0.

- [x] **Step 4: Rehearse the migration against the populated fixture again**

Run the migration gate a second time from a fresh container, then assert inside the
throwaway database:

```sql
SELECT count(*) FROM document_lineage;
SELECT count(*) FROM entity_links;
```

Expected: the synthetic reference rows receive exactly one lineage edge and one
entity link; rerunning migration 010 leaves both counts unchanged.

### Task 3: Broaden Rust tests and make suite accounting exact

**Files:**
- Modify: `scripts/test-rust-workspace.ps1`
- Modify: `scripts/run-all-checks.ps1`
- Modify: `README.md:223`

**Interfaces:**
- Consumes: the Rust workspace under `pacgate-ai/Cargo.toml`
- Produces: `cargo test --workspace --all-targets` evidence and exact registered/pass/skip/failure totals

- [x] **Step 1: Add workspace-test coverage**

Change `scripts/test-rust-workspace.ps1` to resolve Cargo cross-platform, prefer the configured `cargo` command, and run:

```powershell
cargo test --workspace --all-targets
```

Keep `cargo clippy -p pacgate-redact --all-targets -- -D warnings` as the existing warning ratchet.

- [x] **Step 2: Add exact suite counters**

In `scripts/run-all-checks.ps1`, count pass, skip, fail, and missing separately for registered gates, live gates, and measured scripts. Emit one summary block:

```text
RESULT: registered=<n> passed=<n> skipped=<n> missing=<n> failed=<n>
```

Keep the legacy `ALL ... GATES PASSED` line only when skipped and missing are both zero.

- [x] **Step 3: Run focused verification**

Run:

```powershell
pwsh -NoProfile -File scripts\test-rust-workspace.ps1
pwsh -NoProfile -File scripts\run-all-checks.ps1 -SkipOcrPull
```

Expected: workspace tests pass; aggregate exit 0; summary separately names every skip.

### Task 4: Gate release builds on migration and Rust verification

**Files:**
- Modify: `.github/workflows/build-ghcr.yml`

**Interfaces:**
- Consumes: Task 1's migration gate and Task 3's cross-platform Rust gate
- Produces: a `verification` job that the `build-and-push` job depends on

- [x] **Step 1: Add release verification job**

Add a `verification` job on `ubuntu-latest` before `build-and-push`. Install stable Rust, then run:

```yaml
pwsh ./scripts/test-upgrade-migrations.ps1
pwsh ./scripts/test-rust-workspace.ps1
```

- [x] **Step 2: Make image builds depend on verification**

Change `build-and-push.needs` so it cannot start unless both `credential-guard` and `verification` succeed.

- [x] **Step 3: Validate the workflow**

Run:

```powershell
pwsh -NoProfile -File scripts\check-workflow-validity.ps1
pwsh -NoProfile -File scripts\test-workflow-validity-mutations.ps1
pwsh -NoProfile -File scripts\test-workflow-mutations.ps1
```

Expected: 0 failures in all three gates.

### Task 5: Correct the upgrade evidence and run final validation

**Files:**
- Modify: `deploy/RUNBOOK-AIPC-0.3.9-UPGRADE.md`
- Modify: `docs/superpowers/specs/2026-12-01-identity-and-store-release-design.md`
- Modify: `README.md`

- [x] **Step 1: Update the runbook**

Document that 0.3.9's migration 010 creates tables but did not backfill pre-existing rows, and that the hardening change adds an idempotent backfill. Do not tell a client operator to manually run SQL.

- [x] **Step 2: Correct the design history**

In the 2026-12-01 identity design, replace “nothing implemented yet” with the exact implemented state and name the remaining upgrade backfill as the gap. Preserve the decision not to enable graph retrieval by default.

- [x] **Step 3: Re-run targeted validation**

Run:

```powershell
pwsh -NoProfile -File scripts\test-upgrade-migrations.ps1
pwsh -NoProfile -File scripts\test-rust-workspace.ps1
pwsh -NoProfile -File scripts\test-stack-version-coherence.ps1
pwsh -NoProfile -File scripts\test-kb-retrieval-quality.ps1
```

Expected: migration and workspace tests exit 0; the running stack stays version-coherent; retrieval remains at or above its recorded baseline with exact exclusions reported.

- [x] **Step 4: Re-run the full aggregate suite**

Run:

```powershell
pwsh -NoProfile -File scripts\run-all-checks.ps1 -SkipOcrPull
```

Expected: exit 0 and an exact pass/skip/failure summary. No version tag or GHCR image is created.

- [x] **Step 5: Review the final diff**

Run a read-only code review against the complete diff. Resolve every correctness finding before marking the work complete.
