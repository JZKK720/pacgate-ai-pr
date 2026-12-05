# Plan 037 - Release 0.3.11: fenced OpenUI cards, drop the AG-UI console

**Date:** 2026-12-04
**Priority:** P1
**Depends on:** plan 036 (v0.3.10, shipped 2026-12-04 at `3f4fe6a`)
**Status:** **OPEN. Not cut. Nothing here is in a published image.**

## 0. Why this exists

`v0.3.10` is published and its images are pullable. The working tree on `main` has since accumulated
changes that change what the frontend image must contain:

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
- uncommitted - the AG-UI console (`/workspace/agui`, `src/core/agui/*`, `app/api/agui/run`) is deleted and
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

None of that is in any published image. That is the whole reason for this release.

## 1. What must happen before cutting

1. **Browser verification is partial, not complete.** The mocked-gateway Playwright spec
   (`tests/e2e/openui-card-actions.spec.ts`) passes against the real rebuilt
   `deer-flow-frontend-pacgate:0.3.11-audit` image (temporary local tag removed after the audit).
   It renders a
   seeded thread whose assistant message carries an ```openui fence and asserts that clicking the
   card button POSTs to the seeded thread's `runs/stream` with visible text `Tell me more` and
   `additional_kwargs.openui_action.type` equal to `continue_conversation`. That covers the fence
   splitter, the renderer, the click dispatch, the surface key, and the owning stream's
   `sendMessage` end to end. It does NOT cover: a live gateway, a real model emitting a card, the
   sidecar surface, the new-thread (pre-id) path, or the
   `@OpenUrl` path in a real browser. Those still need a real stack before tagging. Note: the
   spec is not run by the image build or CI; it is a local check. Also note port 3000 on the dev box
   is held by an unrelated service, so `next start` needs an explicit free `-p` and
   `PLAYWRIGHT_BASE_URL` must match it - otherwise Playwright hits the wrong server and every
   test fails as `404 Not Found`, which is what masked this the first time.
2. **`pnpm exec tsc --noEmit`** and the focused suite (`tests/unit/core/openui`, `tests/unit/core/streamdown`,
   `tests/unit/components/workspace/openui-fence.dom.test.tsx`) must stay green; the full `rstest run`
   shows 7 failing files / 56 failing tests. The exact same file set and counts reproduce on a
   pristine `dfcd764` checkout: one `sidecar-delete-gating` HTTP 405, one sparse-checkout
   `static-mode` ENOENT, and the `localStorage` failures in `password-forms`, `user-preferences*`,
   `favorites-store`, and `thread-model-selection`. Do not call all 56 failures a storage issue;
   do record that none of them are caused by the OpenUI delta.
3. `deploy/AIPC-0.3.9-UPGRADE-RUNBOOK.md` now distinguishes what v0.3.10 actually ships from
   the unreleased 0.3.11 work. Re-check its wording when the release is cut so it changes from
   "unreleased" to shipped only after the tag and images exist.
4. Re-check `deploy/agui-demo/` - it still ships an AG-UI reference client. It is marked NOT SHIPPED
   in its README; decide whether to keep it as a reference or delete it in this release.
5. `scripts/test-release-provenance.ps1` must pass **against the new tag**, not against `main`.
   The current run sees only **4 committed image inputs** in `v0.3.10..HEAD` because the gate
   deliberately ignores the dirty worktree. A temporary-index audit that simulated committing
   the complete pending tree found **25 image inputs** (including 10 deleted overlay paths), so the
   "4 files" message must never be described as the complete 0.3.11 delta.

## 2. What cutting it means

- Bump `pacgate-ai/Cargo.toml` + `compose.*.yaml` + docs pins to 0.3.11 (`scripts/bump-release-version.ps1 -To 0.3.11 -Preview`, review, then apply).
- Commit `chore(release): 0.3.11`, tag `v0.3.11`, push the tag. The workflow publishes the images.
- Verify `test-release-provenance.ps1 -Version 0.3.11` exits 0 and the images are anonymously pullable.
- Update this file, plan 036, and `plans/README.md` in the same commit that bumps the version.

## 3. Do not

- Do not cut the tag from a dirty tree. `git status` must be clean first.
- Do not cut it before the outstanding live-gateway browser checks in step 1.
- Do not "fix" a running 0.3.10 console by adding only `PACGATE_MATTER_ID`: that converts a
  predictable 503 into the anonymous proxy run proved above. Keep the endpoint inactive, or ship
  a rebuilt frontend that includes the session guard before exposing it.
- Do not move `v0.3.10` to include these changes; ship them as 0.3.11.
- Do not re-add the AG-UI route "temporarily" - the removal is the point.