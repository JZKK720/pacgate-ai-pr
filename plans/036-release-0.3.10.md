# Plan 036 - Release 0.3.10: ship the post-v0.3.9 work (AG-UI console, migration backfill, qm raw-env fix, OpenViking key correction)

**Date:** 2026-12-03
**Priority:** P1
**Depends on:** nothing - the work is committed on `main`
**Status:** **RELEASED.** `v0.3.10` was tagged 2026-12-04 at `3f4fe6a` and published to GHCR (CI run 47208883866 green; all images anonymously pullable). This file is retained as the record of what shipped and what was left open.

---

## 0. What actually shipped

`v0.3.10` = `3f4fe6a`, one commit after the release-bump commit `4f87521`. The image pins inside it (`compose.prod.yaml` / `compose.bundle.yaml`) match the published 0.3.10 images and are correct for that tag.

**This tag is not the end state.** Two commits landed on `main` after it (`ecc3d72`, `881146f` - the `/api/pacgate` proxy now requires a deer-flow session, and the frontend proxy carries `PACGATE_MATTER_ID`), plus an uncommitted set of frontend changes (AG-UI console removed, fenced OpenUI card dispatch wired, overlay tests). None of that is in any published image. `scripts/test-release-provenance.ps1` fails against the workspace, and it is correct to: image-affecting files changed after the tag.

## 1. What was in v0.3.10

| Commit | What | Shipped in |
| --- | --- | --- |
| `483c4ba` | Migration 009/010 rework: idempotent CJK `content_tsv` rebuild; `document_lineage` / `entity_links` backfill with a `pacgate_data_migrations` marker | pacgate-api |
| `6afaf19` | AG-UI console `/workspace/agui` + pacgate-api emits AG-UI frames; frontend proxy injects `PACGATE_JWT_TOKEN` | pacgate-api + deer-flow-frontend |
| `349ab30` | fix(pdf-freshness): re-rendered PDFs not false-flagged stale | docs gate |
| `c3e77ad`, `4a67aa6` | AIPC 0.3.9 runbook, OpenViking /mcp key correction, handbook re-render | docs |
| `3563aa6` | AG-UI follow-ups | pacgate-api |
| `2000102` | OpenViking 0.5.x account-store schema provisioning | pacgate-api |

## 2. What the plan got wrong

- The plan called the release "NOT STARTED" and instructed an operator to cut it. It was in fact cut on 2026-12-04 and this document was not updated at the time.
- The plan assumed the AG-UI console would stay. The working tree now removes it: the fenced ```openui fence rendered by the chat (see `deploy/frontend-patches/`) replaced it.
- `test-release-provenance.ps1` is red against `main` and will stay red until a tag exists that carries the post-v0.3.10 work. Do not move the tag, do not add skips, do not bump without cutting a real release. See `docs/superpowers/decisions/2026-11-08-no-local-release-cut.md`.

## 3. Done

- [x] v0.3.10 tagged (`3f4fe6a`), images published, CI green
- [x] Compose pins in the bundle repo point at 0.3.10
- [x] Frontend unit suite run (7 files / 56 failures reproduce on pristine `dfcd764`: one HTTP 405, one sparse-checkout ENOENT, remainder localStorage; see 037)
- [x] Manual PDFs regenerated for the new skill list
- [ ] Browser verification of the OpenUI card path: mocked-gateway Playwright passed, but live-model/gateway verification remains - tracked in 037
- [ ] v0.3.11 decision (see plan 037)

## 4. Do not

- Do not move or re-point `v0.3.9` or `v0.3.10`.
- Do not bump the version to make a gate green.
- Do not re-publish images from a developer machine; the release path is the tag + workflow.
