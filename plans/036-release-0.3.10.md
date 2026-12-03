# Plan 036 — Release 0.3.10: ship the post-v0.3.9 work (AG-UI console, migration backfill, qm raw-env fix, OpenViking key correction)

**Date:** 2026-12-03
**Priority:** P1
**Depends on:** nothing — the work is committed on `main`
**Status:** **NOT STARTED. Preparing this plan does not release anything.**

---

## 0. Why this plan exists

`v0.3.9` (`283d4696db73`) is the latest published tag. Everything below landed on
`main` **after** it and is therefore not in any published image. `test-release-provenance.ps1`
is red for this reason and will stay red until a new tag exists — that is the
gate working as designed, not a defect to suppress.

Do not move `v0.3.9`. Do not bump the version to make the gate green. Cut `0.3.10`.

## 1. What is unreleased (commits after `283d4696db73`)

| Commit | What | Ships via |
| --- | --- | --- |
| `483c4ba` | Migration 009/010 rework: idempotent CJK `content_tsv` rebuild; `document_lineage` / `entity_links` backfill with a `pacgate_data_migrations` marker | image (pacgate-api) |
| `11cafed` | Docs: upgrade verification path; notes published 0.3.9 lacks the hardening | docs |
| `349ab30` | fix(pdf-freshness): re-rendered PDFs not false-flagged stale | source only (docs gate logic) |
| `6afaf19` | AG-UI: deer-flow `/workspace/agui` console + `pacgate-api` emits `TOOL_CALL_*`/`STATE_SNAPSHOT`/`CUSTOM openui`; frontend proxy adds `PACGATE_JWT_TOKEN` server-side | image (pacgate-api + deer-flow-frontend) |
| `39e9b5f` | `deploy/agui-demo/` reference implementation (tracked, not wired) | docs |
| `c3e77ad` | client AIPC 0.3.9 upgrade runbook + benchmark | docs |
| `4a67aa6` | OpenViking `/mcp` key guidance corrected (service key, not root) + regenerated handbooks | docs |

Also staged but **not committed** at the time of writing: `deploy/client-bundle/qm-pacgate/*`
(`format: raw` compose + un-doubled `.env.secrets`) are gitignored by design — they are
machine-local. The tracked equivalent (`deploy/qm-pacgate/compose.qm.yaml`) already
carries `format: raw` from `0931006`.

## 2. What is proven and what is not

Proven (this machine, 2026-12-03):
- `cargo test --workspace --all-targets` green for `pacgate-api` (AG-UI unit tests).
- Frontend overlay: `tsc --noEmit` clean, `rstest tests/unit/core/agui` 25/25, `next build` green with `/workspace/agui` in the route table.
- `scripts/test-openviking-roundtrip.ps1` PASS; `test-lane-connectivity.ps1` 11/11 PASS; `test-qm-currentness.ps1` PASS after re-staging two drifted files.
- `test-qm-currentness.ps1` caught a real staging drift caused by `0931006` — fixed.

Not proven:
- **No browser run against the new `/workspace/agui` page.** The route renders the login gate when unauthenticated; stream rendering against a live run has not been observed.
- `test-release-provenance.ps1` is red by construction until this release exists.
- The full aggregate suite was not re-run after the AG-UI frontend changes.
- qm login fix confirmed on this machine only; other AIPCs stage from tracked source and will get it via `setup-qm.ps1` re-stage.

## 3. Steps (not started — do not start without the operator)

1. Decide the scope. AG-UI is an additive frontend page plus an additive SSE payload; it is safe to ship, but the operator should decide whether 0.3.10 is "AG-UI + migrations" or "migrations only".
2. Re-run `scripts/run-all-checks.ps1 -SkipOcrPull` and record the result.
3. Bump with `scripts/bump-release-version.ps1 -To 0.3.10 -Preview`, review, then apply.
4. Commit `chore(release): 0.3.10`, tag `v0.3.10`, push tag.
5. Wait for the `build-ghcr.yml` `verification` job (migration rehearsal + workspace tests) to pass, then the image jobs.
6. Confirm all images carry `revision=<tag commit>` and `test-release-provenance.ps1` exits 0 against `v0.3.10`.
7. Update `compose.prod.yaml` / `compose.bundle.yaml` pins, re-run the installer dry-run, update the runbook to 0.3.10.
8. On each client AIPC: `git pull --ff-only`, re-run `setup-qm.ps1` (re-stages the qm definition), then `install.ps1 -Update`.

## 4. Do not

- Do not move or re-point `v0.3.9`.
- Do not bump the version merely to make a gate green.
- Do not re-publish images from a developer machine; the release path is the tag + workflow.
