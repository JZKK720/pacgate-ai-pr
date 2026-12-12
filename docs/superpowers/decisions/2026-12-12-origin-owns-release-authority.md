# Decision: this box DOES cut releases; tag discipline is unchanged (2026-12-12)

**Status:** adopted
**Supersedes:** the release-authority premise of
[2026-11-08-no-local-release-cut.md](2026-11-08-no-local-release-cut.md), which stays
in force for everything except who may publish.
**Scope:** this machine and the `origin` remote (`JZKK720/pacgate-ai-pr`).

## What changed, and the evidence for it

The 2026-11-08 decision said publishing images is upstream's job and that `0.2.33`
was "not ours to ship". That premise does not describe what has actually shipped.

`origin` is `JZKK720/pacgate-ai-pr` and `fork` is `pacgate-ai/pacgate-ai-pr`. The
release tags live on `origin`, not `fork`:

```
git ls-remote --tags origin v0.3.21  ->  9090243 (tag object)
git ls-remote --tags fork   v0.3.21  ->  (nothing)
```

`.github/workflows/build-ghcr.yml` pins `GHCR_NAMESPACE: jzkk720` and triggers on
`v0.3.*` tag pushes **in this repository**. `gh` is authenticated here as JZKK720
with `write:packages` and `workflow`. Eight consecutive releases were cut and built
this way, every one authored by JZKK720 from this account:

| Run | Tag | Commit | Result |
| --- | --- | --- | --- |
| 48489590450 | v0.3.21 | `chore(release): 0.3.21` | success |
| 48438702157 | v0.3.20 | Merge PR #28 | success |
| 48223186186 | v0.3.19 | `chore(release): 0.3.19 (#17)` | success |
| 48221444061 | v0.3.18 | `chore(release): 0.3.18 (#15)` | failure |
| 47729563399 | v0.3.17 | Merge PR #10 | success |
| 47709743204 | v0.3.16 | Merge PR #9 | success |
| 47701274052 | v0.3.15 | Merge PR #8 | success |
| 47691193972 | v0.3.14 | Merge PR #7 | success |

So "upstream" in the 2026-11-08 sense is this repository, and the person who has
been cutting every release is the account `gh` is authenticated as. Deferring to a
remote that does not own the tag was blocking work on a precondition that was never
true.

## What does NOT change

Every prohibition in the 2026-11-08 decision that concerned **honesty of the
artifact** stays binding, and for the same reason:

- Do not re-point or move a published tag. `v0.3.21` peels to `061d6c2`, which is
  the revision its images were built from. Moving it would make the tag describe a
  build nobody pulled.
- Do not add a skip, allowlist, or `-AllowUnreleased` flag to
  `test-release-provenance.ps1`.
- Do not bump the version purely to make a gate green. A green provenance gate
  bought that way means the tag no longer describes the artifact, which is the
  `0.1.28` defect the gate was written from.

The difference is that a **new** tag is now the sanctioned cure rather than a
blocked action. The gate's own failure text already says so: "cut a new release
containing it, then re-run this gate against the new tag."

## Why a release is warranted now

`test-release-provenance.ps1` is red for five files that can reach a built image:

```
deploy/deer-flow-pacgate/config.yaml
deploy/frontend-patches/files/src/core/threads/hooks.ts
pacgate-adapters/python/pacgate_deerflow_adapter/client.py
pacgate-ai/crates/pacgate-api/src/matters.rs
pacgate-ai/crates/pacgate-api/tests/run_plane.rs
```

Two are product defects that are fixed, tested, and undeployable:

1. `DELETE /api/matters/{id}` answers 500 for a missing matter, because
   `delete_matter` flattened `TenantError::MatterNotFound` into `internal`. Every
   cleanup path deletes twice after a re-run, so the second delete is the common
   case, and `install.ps1` reads the 500 as "the API is down".
2. A workflow step whose declared tool was CALLED AND FAILED reported
   `delivered: true` with no artifact. Fixed in `61b07f9`.

The running `pacgate-api:0.3.21` was built `2026-12-10T06:50Z`, before either.

## Consequence

After the release ships and clients pull it:

- `test-release-provenance.ps1` clears on its own, because the new tag describes
  the new artifacts.
- `test-matter-delete-contract.ps1` goes green against the live stack.
- The docgen silent-empty-success shapes are reported rather than passed.

Both gates stay red until then. That is correct, and it is the signal working.
