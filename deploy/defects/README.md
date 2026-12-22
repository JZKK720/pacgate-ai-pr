# Defect records

Root-cause records for defects found in the Pacgate AIPC stack: what broke, why,
what fixed it, and which gate stops it coming back. Each record is cited from the
source, script, or compose file it explains, so the comment you are reading is
usually the reason this file exists.

These are **not** point-in-time reports. A defect record stays here while it is
still the reference an engineer follows when the symptom reappears, even after it
is fixed - the fix proves it can be found again. Records that stopped being cited
by anything live were moved to [`../archive/`](../archive/).

## Index

| Record | Severity | Status |
| --- | --- | --- |
| [DEFECT-agent-loop-max-rounds](DEFECT-agent-loop-max-rounds.md) | - | Fixed, shipped in 0.1.29 |
| [DEFECT-agent-mcp-gate-name-qualification](DEFECT-agent-mcp-gate-name-qualification.md) | - | Fixed in `scripts/test-agent-mcp-e2e.ps1` |
| [DEFECT-block-verdict-has-no-reason](DEFECT-block-verdict-has-no-reason.md) | HIGH | Fixed in `pacgate-redact` and `pacgate-api` |
| [DEFECT-deer-flow-wal-regrows](DEFECT-deer-flow-wal-regrows.md) | MEDIUM | **Open** - needs a scheduled checkpoint |
| [DEFECT-docx-tracked-edit-nesting](DEFECT-docx-tracked-edit-nesting.md) | - | Fixed, shipped in 0.1.27 |
| [DEFECT-frontend-proxy-timeout](DEFECT-frontend-proxy-timeout.md) | - | Fixed 2026-10-13 (no image rebuild needed) |
| [DEFECT-gate-body-inside-a-comment](DEFECT-gate-body-inside-a-comment.md) | HIGH | Fixed 2026-11-29 |
| [DEFECT-incomplete-extraction-500](DEFECT-incomplete-extraction-500.md) | LOW | **Open** - deliberately not fixed |
| [DEFECT-laya-invisible-to-agents](DEFECT-laya-invisible-to-agents.md) | MEDIUM | Fixed 2026-11-29 |
| [DEFECT-pacgate-api-open-registration](DEFECT-pacgate-api-open-registration.md) | - | Resolved in 0.1.22 |
| [DEFECT-ps51-argumentlist-null](DEFECT-ps51-argumentlist-null.md) | - | **Open** - found 2026-10-14 |
| [DEFECT-ps51-cjk-literal-parse-failure](DEFECT-ps51-cjk-literal-parse-failure.md) | - | Fixed 2026-10-15 |
| [DEFECT-ps51-native-stderr](DEFECT-ps51-native-stderr.md) | - | Fixed 2026-10-11 and 2026-10-13 |
| [DEFECT-qm-sandbox-image-unobtainable](DEFECT-qm-sandbox-image-unobtainable.md) | HIGH on a clean machine | Resolved 2026-10-04 |
| [DEFECT-qm-sandbox-has-no-credentials](DEFECT-qm-sandbox-has-no-credentials.md) | HIGH for the qm co-work lane | Fixed 2026-11-29 |
| [DEFECT-qm-web-ui-blank-on-http](DEFECT-qm-web-ui-blank-on-http.md) | HIGH for the qm front door | Fixed 2026-12-03 |
| [DEFECT-recursion-budget-floor](DEFECT-recursion-budget-floor.md) | HIGH | Fixed in `deer-flow-run-recursion-cap.py` |
| [DEFECT-sanitized-content-not-served](DEFECT-sanitized-content-not-served.md) | - | Fixed and released in 0.1.31 |
| [DEFECT-summarization-recovery](DEFECT-summarization-recovery.md) | - | Fixed in `deer-flow-summarization-recovery.py` |
| [DEFECT-summarization-treadmill](DEFECT-summarization-treadmill.md) | HIGH | Fixed in `deer-flow-config.yaml` |
| [DEFECT-workflow-mount-wrong-service](DEFECT-workflow-mount-wrong-service.md) | - | Resolved 2026-09-22/23 |
| [DEFECT-word-redline-unreachable](DEFECT-word-redline-unreachable.md) | MEDIUM | **Resolved in source** - needs an image rebuild to reach a deployment |

Three records are deliberately still open, and none is a release blocker:
`DEFECT-incomplete-extraction-500` documents a knowingly-deferred client-visible
status-code change, `DEFECT-ps51-argumentlist-null` covers a gate that cannot
run under Windows PowerShell 5.1, and `DEFECT-deer-flow-wal-regrows` needs a
scheduled WAL checkpoint — an installation decision, not a code fix.
`DEFECT-word-redline-unreachable` is resolved in source — pacgate-api now renders
the tracked-change redline from sanitized text — but no published image carries
the route yet, so a deployment still falls back to the text redline until the next
rebuild.

## Why this directory exists

These records used to sit loose in `deploy/` beside live runbooks, handbooks and
dated audit reports. That mixed two different kinds of document: the ones an
operator executes today, and the ones an engineer follows when something specific
breaks. Splitting them means `deploy/` reads as the operator surface, and a
recurring symptom has one obvious place to look.

The move rewrote every inbound reference mechanically - 55 literal
`deploy/DEFECT-*.md` paths across 39 files (Rust doc comments, PowerShell gate
headers, compose comments, and operator-facing `Write-Host` output) now point at
`deploy/defects/`. No reference was left behind, and no gate reads these files
through a path, so nothing at runtime depends on their location.

## Convention

- One defect per file, named `DEFECT-<slug>.md`.
- Open with `**Status:**` so a reader knows immediately whether the described
  behaviour is live.
- Record the root cause and the gate that pins it, not just the symptom. A
  record whose fix has no gate is an unfinished record.
- Cite the record from the code it explains, using the full `deploy/defects/`
  path.

## Known stale references, deliberately deferred

Six comment lines still say `deploy/DEFECT-*.md` instead of
`deploy/defects/DEFECT-*.md`, in five Rust files:

- `pacgate-ai/crates/pacgate-agent/src/lib.rs` (2 lines)
- `pacgate-ai/crates/pacgate-api/src/auth.rs`
- `pacgate-ai/crates/pacgate-api/src/chat.rs`
- `pacgate-ai/crates/pacgate-api/src/workflows.rs`
- `pacgate-ai/crates/pacgate-core/src/enforcement.rs`

Updating them is a one-line-per-site edit, and it was reverted on purpose. Those
five files are Dockerfile COPY inputs, so they reach the published images, and
`scripts/test-release-provenance.ps1` fails when anything that can reach a built
image changes after the tag was built - a comment edit changes the blob exactly
as a functional edit would. Correcting them would have forced a client-facing
release to ship a comment. They should be fixed in whichever release next touches
these crates; the file names are unchanged, so every one of these lines still
leads a reader to the right record.

