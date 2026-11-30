# DEFECT: a Word redline could never be produced, so accept/reject could not run

**Status:** resolved in source 2026-11-30 — needs an image rebuild to reach a
deployment
**Severity:** medium — the review loop's last step was unreachable
**Surface:** `pacgate-docx::diff_documents` (new),
`GET /api/documents/:id/redline/:other_id` (new),
`pacgate_redline_compare` in `pacgate-mcp`
**Verified:** unit + structural, 2026-11-30

## Resolution (2026-11-30)

The redline is now rendered **by pacgate-api**, from the redacted text both
documents are already permitted to expose. No egress-gate change was needed.

| Piece | Where |
| --- | --- |
| `diff_documents(base, revised)` — two texts → a tracked-change `.docx` | `pacgate-docx/src/diff.rs` |
| `diff_documents_with(.., RedlineOptions { author, date })` | same |
| `GET /api/documents/:id/redline/:other_id` — serves the `.docx` | `pacgate-api/src/documents.rs` |
| `_try_server_redline` — MCP prefers it, falls back to text | `pacgate-mcp/server.py` |

Why this is safe: the produced package is **plain**, built from the sanitized
text, so everything in it was already readable. It is not a copy of either
original. Both documents pass `egress::assert_readable` — through the shared
`readable_document_text` helper, so a route that reads two documents cannot gate
one and read the other blind.

Why `never` was NOT the answer: `admit()` is a pure function of document state
("a read is permitted because the firm already decided"), the state is terminal
(`reset_sanitization` only permits `blocked → pending`), and no existing test
would catch a writer being added. See the analysis in the review-loop discussion.

## What the tests pin

| Test | Property |
| --- | --- |
| `diff_documents_marks_a_replacement_and_accepts_to_the_revised_text` | accept → revised **exactly** |
| `diff_documents_marks_a_pure_insertion` / `_deletion` | one-sided changes emit only that side |
| `diff_documents_survives_identical_inputs` | no revisions, no panic |
| `diff_documents_handles_chinese_without_one_revision_per_character` | ≤6 revisions on CJK (coalescing) |
| `diff_documents_never_nests_markup_inside_a_text_node` | valid OOXML |
| `diff_documents_carries_an_author_on_every_revision` | unattributed edit fails |
| `every_body_returning_handler_goes_through_the_egress_chokepoint` | the new route is in the covered set |
| `the_chokepoint_runs_before_the_document_is_read` | gate precedes read; both sides admitted |

Red-checked: emitting no insertions fails 3 tests; misattributing an author fails
with `left: 0, right: 2`; aliasing the gate inside the helper fails with "does not
call the chokepoint".

## Still open: no image has this yet

The running stack uses `ghcr.io/jzkk720/pacgate-api:0.3.0` and
`pacgate-mcp:0.3.0`, both **predating this route**. Probing the live stack:
every path under `/api/documents/...` returns the same bare 404, so a
deployment cannot even distinguish "route absent" from "document absent" — that
ambiguity is itself worth fixing in a later release.

Until a rebuild is published, `test-review-loop-journey.ps1` falls back to the
text redline and reports the resolve step as a named SKIP. That is the honest
state, and the journey does not claim otherwise.

## The original symptom (kept for recognition)

`pacgate_redline_compare` returned `format: "text"` even from two genuine `.docx`
uploads, and `pacgate_redline_accept` answered
`DocxodusTransportError: File contains corrupted data` — because it needs a
document carrying tracked changes, and the text lane never produces one.
`"never"` was a read branch in `documents.rs` / `egress.rs` set by no route.

`pacgate_redline_compare` returns a redline, but with `format: "text"`. Handing
the result to `pacgate_redline_accept` gives:

```json
{"tool":"pacgate_redline_accept","available":true,"ok":false,
 "reason":"DocxodusTransportError: File contains corrupted data.",
 "hint":"This tool expects a document that still carries tracked changes."}
```

That reads like a bug in accept. It is not.

## Root cause: two gates, both correct, in series

**1. `redline_compare` could not obtain the original package.** It needs both
documents downloadable as their original `.docx`. But `pacgate-api` serves a
document's body as **sanitized text** and refuses anything else unless the state
is `"never"` — and that state is a *read* branch, not a writable one.

**2. So there was no redline document for accept/reject to resolve.** The result
carried `diff` and no `document_id`, and the `corrupted data` error followed
because those tools genuinely require a `.docx` with tracked changes.

Note the sequencing: `redline_compare` sanitizes both inputs on demand. The
comparison was what made the package unreachable for the resolve step.

## Why `never` was rejected

Three reasons, all verifiable in the code:

1. `admit()` is a pure function of document STATE — its own doc comment says
   "a read is permitted because the firm already decided this document may be
   read, not because of who is asking". Using `never` as a workflow lever
   inverts a classification claim into an action.
2. It is terminal. `reset_sanitization` permits only `blocked → pending`; nothing
   returns `never → anything`.
3. No test would catch misuse. `a_never_document_is_the_one_original_read` and
   `no_state_is_readable_through_one_channel_and_not_the_other` both still pass
   with a writer added, so the safety case would rest on authorization that does
   not exist.

## How to check

```
cd pacgate-ai
cargo test -p pacgate-docx -p pacgate-api
pwsh -NoProfile -File scripts/test-review-loop-journey.ps1
```

After a rebuild carrying the route, step 6 flips from SKIP to:
`accept resolved the tracked-change redline` + `reject also resolved the same redline`.
