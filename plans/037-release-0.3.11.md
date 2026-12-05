# Plan 037 - Release 0.3.11: fenced OpenUI cards, drop the AG-UI console

**Date:** 2026-12-04
**Priority:** P1
**Depends on:** plan 036 (v0.3.10, shipped 2026-12-04 at `3f4fe6a`)
**Status:** **SHIPPED — `v0.3.11` tagged 2026-12-05 at `5b34a6e`, all images published, provenance passes.**

## 0. Why this exists

`v0.3.10` is published and its images are pullable. The following is the work that shipped in
`v0.3.11` (built from `5b34a6e`, tagged `v0.3.11`, workflow run 47485013555). It explains what
the release contains and why the shipped images differ from 0.3.10:

- `881146f` - the deer-flow frontend proxy routes (`/api/pacgate/*`, previously `/api/agui/run`) now
  require an authenticated deer-flow session instead of proxying anonymously.
- `ecc3d72` - `PACGATE_MATTER_ID` is passed to the frontend so the proxy can scope matter-bound calls.
- `ecc3d72` was required but is not a safe standalone fix for the published 0.3.10 image. The tag's
  `/api/agui/run` handler required `PACGATE_MATTER_ID` but the tag's compose file did not provide
  it, so the page rendered but every Run answered `503`. Supplying only the missing matter id
  activates a proxy that does **not** check the deer-flow browser session: verified in the published
  0.3.10 image, an anonymous POST then completed a real SSE run and spent the service-token model
  budget.
- `881146f` closes that proxy-auth hole by requiring a deer-flow session, but that code is post-tag
  and is not in the published 0.3.10 frontend image. This split is why “pull main + keep 0.3.10
  image” is unsafe: compose can make the run reach the old unauthenticated image code.
- the AG-UI console (`/workspace/agui`, `src/core/agui/*`, `app/api/agui/run`) is deleted and
  replaced by a fenced ```openui renderer wired to the chat stream:
  - `src/core/streamdown/openui-fence.ts` splits ```openui fences out of the markdown stream,
  - `src/components/workspace/openui/openui-view.tsx` renders them with `@openuidev/react-ui`,
  - `src/components/workspace/openui/surface.tsx` publishes the owning `threadId` through
    `OpenUiSurfaceContext`, provided by a **forked** `src/components/workspace/messages/message-list.tsx`
    (one `<OpenUiSurfaceContext.Provider>` wrapper; see BUILD-OVERLAY.md "Forked upstream files"),
  - `src/core/openui/card-actions.ts` dispatches card clicks to the owning chat stream's
    `sendMessage`, with `additional_kwargs.openui_action`, `open_url` never reaching the model,
    and `javascript:`/`data:` URLs refused. Registration happens from both send paths in
    `src/core/threads/hooks.ts` (so new threads whose id does not exist yet are covered) and is
    keyed by the surface's thread id; the mount effect re-keys on thread change and the unmount
    effect drops the registration.
- `.gitattributes` now pins `deploy/frontend-patches/**` to `text eol=lf`. Without it a Windows
  checkout wrote CRLF into the overlay, so the clone/overlay `git status` showed a hundred
  false-positive diffs and `deploy/deer-flow-src` had to be hand-synced to LF; CI clones on Linux
  and was fine, but local overlay-vs-clone byte comparison was not.
- `.dockerignore` now excludes `deploy/deer-flow-src/**/.env*`. A local `docker build` was picking
  up the gitignored `.env.local` from the throwaway clone (it pointed the baked-in gateway at
  `127.0.0.1:18001` on this dev box). CI builds do not see it (fresh clone, no such file), but a
  local rebuild of the frontend image for verification did, and would have shipped a wrong base
  URL. Dockerfile is unchanged; the image CI builds is unchanged in behaviour.
- `deploy/client-bundle/deer-flow-skills/openui-cards/SKILL.md` now documents the interactive card
  path: `Button` + `@ToAssistant(...)` emits a user turn whose `additional_kwargs.openui_action`
  carries `{ type, params?, form_name?, form_state? }`, and `@OpenUrl` never reaches the model.
- New e2e `tests/e2e/openui-card-actions.spec.ts` (mocked gateway) proves the full
  fence -> render -> click -> `runs/stream` path.
- `removed.txt` retires the old AG-UI paths from the image.
- `.github/workflows/build-ghcr.yml` now runs the OpenUI unit tests and deletes removed.txt
  paths during the frontend image build, instead of letting stale files survive in the image.

All of this is in the published `v0.3.11` images (all eight share revision `5b34a6e`).

## 1. Verification after the fact

1. **Mocked-gateway Playwright spec** (`tests/e2e/openui-card-actions.spec.ts`) passes against the
   real rebuilt `deer-flow-frontend-pacgate` image. It renders a seeded thread whose assistant
   message carries an ```openui fence and asserts that clicking the card button POSTs to the
   seeded thread's `runs/stream` with visible text `Tell me more` and
   `additional_kwargs.openui_action.type` equal to `continue_conversation`. It does NOT cover: a
   live gateway, a real model emitting a card, the sidecar surface, the new-thread (pre-id) path,
   or the `@OpenUrl` path in a real browser. The spec is not run by the image build or CI; it is a
   local check. Port 3000 on the dev box is held by an unrelated service, so `next start` needs an
   explicit free `-p` and `PLAYWRIGHT_BASE_URL` must match it.
2. **Focused unit suite** (`tests/unit/core/openui`, `tests/unit/core/streamdown`,
   `tests/unit/components/workspace/openui-fence.dom.test.tsx`) passes; `pnpm exec tsc --noEmit` is
   clean. The full `rstest run` still shows 7 failing files / 56 failing tests, reproducing a
   pristine `dfcd764` checkout exactly: one `sidecar-delete-gating` HTTP 405, one sparse-checkout
   `static-mode` ENOENT, and the `localStorage` failures in `password-forms`, `user-preferences*`,
   `favorites-store`, and `thread-model-selection`. None are caused by the OpenUI delta.
3. `deploy/AIPC-0.3.9-UPGRADE-RUNBOOK.md` now says v0.3.11 shipped; re-read its wording on the next
   release so it keeps distinguishing shipped from unreleased work.
4. `deploy/agui-demo/` remains in the tree as a NOT SHIPPED reference client for the AG-UI wire
   format; the shipped client is the fenced-card path in the normal deer-flow chat. Decide whether
   to delete it in a later release.
5. `scripts/test-release-provenance.ps1 -Version 0.3.11` exits 0 and `scripts/check-ghcr-anon.py 0.3.11`
   reports all eight first-party images public.

## 2. How it was cut

- Bumped to `0.3.11` (`scripts/bump-release-version.ps1 -To 0.3.11 -ReleaseDate 2026-12-05`, 111 edits),
  regenerated handbooks, committed `chore(release): 0.3.11`, tagged `v0.3.11` (annotated) at `5b34a6e`.
- Push of the tag fired `build-ghcr.yml` run `47485013555`: `credential-guard`, `pin-coherence`,
  `verification` (incl. the OpenUI overlay unit gate) and `build-and-push` all completed successfully;
  `scripts/test-release-provenance.ps1 -Version 0.3.11` and `scripts/check-ghcr-anon.py 0.3.11` both
  pass on the result.
- `plans/README.md` and `plans/036-release-0.3.10.md` updated to record the shipped state.

## 3. Do not

- Do not move `v0.3.10` or `v0.3.11`; a rebuild must be a new tag.
- Do not re-add the AG-UI route "temporarily" - the removal is the point.
- Do not re-enable `PACGATE_AGUI_ENABLED` in client bundles as a shortcut for the fenced-card path.
