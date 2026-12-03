# Runbook: AIPC 0.3.9 upgrade (from v0.2.x / pre-0.3.x state)

**Status:** EXECUTED 2026-12-02. Verified end to end on the reference machine; see
**Gates** below for the exact evidence.
**Commit:** upgrade landed as a fast-forward from `17a498e` -> `79de1b7` (293 commits)
plus the follow-up gap-fix commit `87ae2a0`. Tag `v0.3.9` = `283d4696db73c710a56e109d20663bf2cdbd7e61`.
**Scope:** the pacgate stack (pacgate-api, deer-flow(+frontend), pacgate-mcp, ocr-service,
openviking) and the qm co-working stack, in one pass.

> **Post-release source note.** The published v0.3.9 images do not contain the
> later migration hardening in the source tree. In particular, v0.3.9 migration
> 009 rebuilds `content_tsv` on each API migration pass, and migration 010 creates
> lineage/entity tables without backfilling documents and chunks that predate it.
> A populated-database rehearsal now tests both repairs, but they remain
> unreleased until a future image/tag explicitly includes them.

> **Why this document exists.** The 0.3.9 upgrade was planned in chat and executed live;
> no `AIPC-0.3.9-UPGRADE-RUNBOOK.md` existed anywhere (working tree, `origin/main`, tag
> `v0.3.9`, or any branch). This runbook records what was actually done, what broke,
> and what was required to make the gates green — so the next AIPC does not rediscover it.

---

## Before you touch anything: snapshot

Take the full snapshot BEFORE the pull. Nothing in this upgrade is destructive by design,
but `install.ps1 -Update` recreates containers and re-renders config, and the qm migration
below rewrites database state.

Snapshot into a sibling directory (not inside the repo):

```powershell
$snap = "D:\users\joeyzh\github-pr\pacgate-ai-pr-backups\pre-0.3.9-$(Get-Date -Format yyyyMMdd-HHmmss)"
New-Item -ItemType Directory -Force -Path $snap | Out-Null
```

Capture at minimum:

1. `git status`, `git log -1`, `git diff` (or `git diff > patch`)
2. `docker ps -a`, `docker volume ls`
3. Resolved compose config: `docker compose -f compose.prod.yaml config` (this expands
   env vars, so store it like a secret)
4. The PostgreSQL database: `pg_dump -Fc pacgate > $snap\pacgate.dump`
5. `data/`, `openviking/`, `deploy/client-bundle/.env`, `.deer-flow-credentials`,
   `deploy/client-bundle/qm-pacgate/.env` (and `deploy/qm-pacgate/.env` if used)
6. A file manifest (count+path+hash) so silent loss is detectable afterwards
7. Record pre-upgrade row counts (matters, documents, document_spans, kb_chunks, users,
   audit_log) — the post-upgrade comparison is the point of the snapshot.

**If any snapshot step fails, stop.** Do not pull, do not run the installer.

Reference snapshot from the executed upgrade:
`D:\users\joeyzh\github-pr\pacgate-ai-pr-backups\pre-0.3.9-20261202-171031`
(Pacgate counts: matters 27 (+1 created by the installer), documents 85, spans 10,251,
extractions 84, kb_chunks 1,098, users 4, tenants 1, audit 2,786 → 2,794).

---

## The upgrade

```powershell
cd <repo>
git pull --ff-only origin main
.\install.ps1 -Update
```

`-Update` fast-forwards the repo, pulls the 0.3.9 images, re-renders the bind-mounted
config, recreates containers, and re-stages the qm runtime directory.

**Do not run** `git clean`, `git reset --hard`, `docker compose down -v`,
`docker volume rm`, `docker system prune`, or delete any `data\`, `openviking/`, or
`qm*` directory. The upgrade does not need any of them, and they are the only ways to
losing the pre-upgrade state.

### Expected after a clean run

- `/version` returns `0.3.9`.
- All stack containers healthy; qm is `core` + `pg` only.
- `install.ps1 -Update` exit code 0.

---

## What actually broke, and the fix

### 1. OpenViking reported healthy but memory never landed (extraction silently empty)

**Symptom:** `openviking` healthy, `/health` 200, MCP `remember` accepted the write, but no
memories appeared and recall returned nothing.

**Root cause:** the live `openviking/ov.conf` was stale relative to the deployment
template. The template had moved to the Postgres-backed account store and the `json`
extraction output protocol, but the running file kept the pre-JSON configuration
(`extraction_output_format: python`). Extraction therefore produced nothing usable and
reported it as success. Compounding this, `ov.conf` is only read at container start, and
the file was never updated in place.

**Fix (committed):** `install.ps1` now merges template-owned keys into the existing
`ov.conf` on every run — preserving `server.root_api_key` and any unknown runtime keys —
and backs up the file before changing it. Restart happens only when the effective config
changed. `ov.conf` must end up with:

- `server.account_store.provider: postgres`
- `memory.extraction_output_format: json`
- `vlm.max_tokens: 8192` (the earlier attempt at 16384 was NOT the fix; do not raise it)

**Verification:** legal-journey lane 10 (OpenViking write → find via MCP) went from SKIP
to PASS; `scripts/test-openviking-roundtrip.ps1` is green; `pytest` gates unaffected.

### 2. The OpenViking service key was stale/unknown after the account-store cutover

**Symptom:** deer-flow's OpenViking MCP calls returned 401/403 while the root key still
authenticated for admin paths.

**Fix (committed):** `install.ps1` now re-validates the stored `OPENVIKING_SERVICE_KEY`
against `/mcp` (401/403 → re-issue; any other non-200 is left alone) and writes a rotated
key back to the QM runtime `.env` when one is re-issued. Account/user are `default` /
`pacgate-service`. See `scripts/ov-issue-service-key.ps1`.

### 3. qm was far behind the pin (0.1.4-era DB and node_modules) despite the 0.1.20 compose pin

**Symptom:** `compose.qm.yaml` and `node_modules/@yc-software/qm/manifest.json` said 0.1.20,
but the installed package and database were 0.1.4; `qm check` failed and the new topology
refused to start against the old schema.

**Fix:** migrated the live qm database through the published intermediate images
(0.1.15 → 0.1.17 → 0.1.19 → 0.1.20). Each step was applied with the matching image's
migration and verified before moving on; `template1` collation was refreshed to satisfy
the newer migrator. A first 0.1.20 attempt partially applied migrations and left the DB
unusable — it was restored from the clean dump taken before the attempt, and the partial
database was preserved separately as `qm_partial_020` (kept, never deleted).
`npm ci` was re-run in both `deploy/qm-pacgate/` and `deploy/client-bundle/qm-pacgate/` so
the tracked and staged CLIs match the pin.

**Verification:** `scripts/audit-qm-bootstrap.ps1` → 36/36; `/readyz` 200; restart count 0;
front door on 8182 returns 401 (auth gate working).

### 4. Stale portal-era guidance everywhere (ports 8181/8183/Mailpit)

The 0.1.18 collapse merged portal/web-ui/admin/auth into `core` on **8182**. Handbooks,
runbooks, `.env.example`, `preflight-install.ps1`, and `setup-qm.ps1` still described the
five-container topology. Operator docs and installer defaults were updated; genuinely
historical documents (dated audits, `plan-*.md`) were left as history rather than rewritten.

### 5. Compose recreated more than the operator asked for

`up -d --force-recreate <svc>` also recreates that service's `depends_on` closure. Every
operator-facing recreate command now passes `--no-deps`, and
`scripts/test-compose-recreate-deps.ps1` fails the build if one regresses.

---

## Gates run after the upgrade (all green)

| Gate | Result |
|---|---|
| `/version` | `0.3.9` (rev `283d4696…`) |
| `scripts/test-legal-journey.ps1` | 20/20, OpenViking recall lane PASS |
| `scripts/test-install-render.ps1` | 32/32 |
| `scripts/audit-qm-bootstrap.ps1` | 36/36 |
| `scripts/test-openviking-roundtrip.ps1` | PASS |
| `scripts/test-stack-version-coherence.ps1` | 18/18 |
| `scripts/test-compose-recreate-deps.ps1` | 0 offenders |
| `scripts/audit-aipc-update-coverage.ps1` | 14/14 |
| `scripts/test-stale-literal-guard.ps1` | passes |
| `scripts/smoke-full-stack.ps1` | 27 pass, 0 fail, 1 expected skip |
| document generation e2e | 19/19 |

Data integrity vs snapshot: documents 85, spans 10,251, kb_chunks 1,098, users 4,
tenants 1, matter `800f02fb…` intact; deer-flow threads/runs intact; `data/` manifest intact.

---

## Known issues left open (deliberately not "fixed")

1. **`PACGATE_JWT_SECRET` and `PACGATE_SANITIZER_KEY` are placeholders in
   `deploy/client-bundle/.env`** (both the literal `change-me-to-a-random-hex-string`,
   which is also published in `.env.example` and `deploy/DEPLOYMENT-GUIDE.md`).
   They are live in the running `pacgate-api`. `PACGATE_JWT_SECRET` is also used as
   `BETTER_AUTH_SECRET`. Rotating either is an operator decision with real cost:
   - `PACGATE_JWT_SECRET` invalidates every live session and every token minted from it.
   - `PACGATE_SANITIZER_KEY` breaks cross-document correlation of pseudonymised
     entities (the mapping lives per-job, so older documents stop reconciling).
   Treat this as a **pre-existing defect to schedule**, not a cosmetic fix. `install.ps1`
   does not generate these today; it only tells the operator to fill them in.
2. `install.ps1 -Update` on an already-healthy machine recreates containers; expect a
   short interruption. It does not drain deer-flow runs.
3. The `qm` CLI in `deploy/qm-pacgate/` and `deploy/client-bundle/qm-pacgate/` must be
   kept in lockstep with the `compose.qm.yaml` digest pin. `npm ci` is required after a
   pin bump; nothing enforces this yet.

## Rollback

The snapshot taken in step 1 is the rollback unit. There is no in-place downgrade path:

1. Stop the stack.
2. Restore `pacgate.dump` into a scratch database and verify counts.
3. Restore `data/`, `openviking/`, and the bundle `.env` files from the snapshot.
4. Re-pin `compose.prod.yaml` / `compose.qm.yaml` to the previous release and
   `docker compose pull && docker compose up -d`.
5. For qm specifically: restore the qm database from its dump; do **not** re-run the
   0.1.15→0.1.17→0.1.19→0.1.20 bridge against an already-upgraded DB.

Do not attempt a partial rollback (e.g. images back, data forward). The formats moved in
lockstep.

## Post-upgrade checklist for the next machine

- [ ] Snapshot taken and verified (pg_dump + `data/` manifest + counts recorded)
- [ ] `git pull --ff-only` clean
- [ ] `.\install.ps1 -Update` exits 0
- [ ] `/version` == 0.3.9
- [ ] All containers healthy (`docker ps`), qm = `core` + `pg` only
- [ ] `scripts/audit-qm-bootstrap.ps1` 36/36
- [ ] `scripts/test-legal-journey.ps1` all lanes PASS (recall lane must not SKIP)
- [ ] QM bootstrap: sign in at `http://<host>:8182` with the `ADMIN_GRANTS` account / password
- [ ] OpenViking: a known memory is recalled via the legal journey (not just "remembered")
- [ ] Data spot-check: your own matter, one document, one deer-flow thread
- [ ] Placeholder check: `PACGATE_JWT_SECRET` and `PACGATE_SANITIZER_KEY` are not `change-me-*`
- [ ] If the installed source is newer than tag 0.3.9, `scripts/test-upgrade-migrations.ps1`
  passes before recreating `pacgate-api` against client data
