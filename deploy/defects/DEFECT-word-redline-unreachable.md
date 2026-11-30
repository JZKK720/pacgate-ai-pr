# DEFECT: a Word redline can never be produced, so accept/reject cannot run

**Status:** open, by design of the egress gate — recorded, not "fixed"
**Severity:** medium — the review loop's last step is unreachable; everything
before it works
**Surface:** `pacgate_redline_compare` / `_accept` / `_reject`,
`pacgate-api` document egress
**Verified:** 2026-11-30 on the 0.3.0 stack, via `scripts/test-review-loop-journey.ps1`

## The symptom

`pacgate_redline_compare` returns a redline, but with `format: "text"`. Handing
the result to `pacgate_redline_accept` gives:

```json
{"tool":"pacgate_redline_accept","available":true,"ok":false,
 "reason":"DocxodusTransportError: File contains corrupted data.",
 "hint":"This tool expects a document that still carries tracked changes."}
```

That reads like a bug in accept. It is not.

## Root cause: two gates, both correct, in series

**1. `redline_compare` cannot obtain the original package.** It needs both
documents downloadable as their original `.docx`. But `pacgate-api` serves a
document's body as **sanitized text** and refuses anything else unless the
document's sanitization state is `"never"` — and that state is a *read* branch, not
a writable one. `documents.rs` and `egress.rs` both handle `"never"` when
choosing a body source; nothing in `lib.rs`'s route table sets it.

Verified by uploading **two genuine `.docx` files** (both stored with
`format: docx`) and calling compare:

```
format: text      verified: True
note: "This is a TEXT redline of the sanitized text, not a Word document.
       A Word redline needs both original .docx packages, which pacgate-api
       does not release for a sanitized document..."
```

So the text fallback is reached even when the inputs are the right format. The
tool is behaving exactly as documented — the docstring says `text` is
"what pacgate-api will actually give a caller for a document that has been
sanitized, and it is the honest capability at that lane."

**2. `redline_compare` therefore returns no document id.** Its result keys are
`available, base_document_id, base_text_source, diff, format, note,
revised_document_id, revised_text_source, size_bytes, tool, verified` — there is
no `document_id`. Passing anything else to accept/reject produces the
`corrupted data` error above, because those tools genuinely require a `.docx`
carrying tracked changes.

Note the sequencing: `redline_compare` **sanitizes both inputs on demand**
(`base_text_source: "extract(redacted) (sanitized on demand, verdict=pass)"`).
The comparison is what makes the package unreachable for the resolve step.

## What this means for the legal journey

The loop closes up to the reviewer seeing what changed:

```
upload v1, v2 (.docx)
  → clause triage (laya)          ✓
  → redline_compare               ✓ text mode, verified
  → reviewer reads [-deleted-] / {+inserted+}
  → accept / reject               ✗ no Word document to resolve
```

A reviewer can still act: read the diff, then edit and re-upload. What is missing
is the mechanical "accept all revisions" step that a native tracked-changes file
would allow.

## Why it is not patched here

Making it work means letting a caller mark a document `"never"` so its original
package is releasable. That is a **policy** change to the egress gate, not a bug
fix: it would let a client's unsanitized binary leave the machine for any document
so marked, and the gate exists precisely to prevent that. Whoever introduces the
route needs to decide who may set it and what audits it. Deciding that here, in a
journey script, would be the wrong place.

## What is asserted instead

`scripts/test-review-loop-journey.ps1` step 6 requires the **refusal shape**
(`ok=false`, `available=true`, a hint) and reports the round trip as an explicit
SKIP with the reason. Two red-checks confirm the assertions are real:

- making the two documents identical → `diff carries no tracked-change markers`
  fails, exit 1
- making accept return `ok=true` → `accept did not refuse an unresolvable input`
  fails, exit 1

A green line that means "did not run" is how a suite loses coverage, so the skip
is printed under "not exercised" rather than silently absorbed.

## How to check

```
pwsh -NoProfile -File scripts/test-review-loop-journey.ps1
# expect: 18+ assertions passed, 1 named skip ("accept/reject round trip")
```
