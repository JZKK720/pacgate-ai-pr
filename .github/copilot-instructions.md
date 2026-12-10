# Pacgate Repo Guidelines

Pacgate AI is currently a proposal-heavy repository with static presentation pages, supporting scripts, and a Rust workspace. Work from the nearest concrete file, symbol, or behavior instead of mapping the whole repo first.

## Execution Baseline

- Start with one local hypothesis and one cheap check before the first edit on non-trivial tasks.
- Make the smallest reviewable change that solves the request. Do not add abstractions, frameworks, or config layers unless the task requires them.
- Validate the touched slice immediately after the first substantive edit. Prefer focused checks over broad repo-wide commands.
- Keep unrelated cleanup out of the diff. If you notice a separate issue, mention it instead of folding it into the same patch.

## THE PRIMARY MISSION: DOCUMENT GENERATION

**Pacgate AI is a legal-AI agent. Its single most important capability is producing
documents.** Lawyers generate contracts, opinions, letters, memos and court forms
continuously - it is the job. A regression in document generation is a P1 incident,
above chat quality, retrieval, UI, and every other surface.

Consequences for any change:

- Treat the document path (deer-flow -> `deliverable-docx` skill -> officecli/
  pandoc/weasyprint -> artifact -> pacgate-api) as production-critical. Never
  merge a change that touches it without running
  `scripts/test-document-generation-e2e.ps1` against a live stack.
- The step/recursion budget is NOT the cost budget. `token_budget`,
  `tool_freq_hard_limit` and summarization bound cost. A recursion ceiling that
  cuts a run mid-build is a defect, not a safety feature. Before lowering one,
  prove the runs it kills were idle - "produced little text" is not proof.
- Never tell the agent a capability is missing without checking the live
  container. Verified 2026-12-10, `deer-flow-pacgate` ships: officecli (pinned
  v1.0.149 in the Dockerfile), pandoc, weasyprint, markitdown, fonts-noto-cjk.
  It does NOT ship soffice/libreoffice/unoconv, a headless browser, the
  officecli PDF-export plugin, or the 91 findings' worth of Word-only metrics.
- A print proof IS possible: `officecli view <f> html -o x.html` then
  `weasyprint x.html x.pdf` produces a real paginated PDF. It is not a Word
  proof - fonts substitute (Calibri/Georgia -> DejaVu) and Word-only fields
  rebuild on open. State both caveats; do not claim layout parity.
- The correct answer to "how does it look when printed?" is the proof plus
  `officecli view <file> issues`, never a hand-written OOXML parser. Twelve
  such scripts caused the 2026-12-09/10 step-limit failures.
## Current Surface Priorities

- Treat `docs/` as the primary presentation surface. Default to static HTML, CSS, and light JavaScript for those pages.
- Treat proposal, quote, appendix, and clarification artifacts as business materials, not generic startup marketing pages.
- Keep temporary Q&A workboards, client clarification forms, and other working materials separate from the public landing or onboarding flow unless the user explicitly asks to integrate them.

## Proposal And Copy Rules

- Keep business copy grounded in real Pacgate surfaces, delivery scope, and commercial logic.
- Prefer procurement, partner, OEM, investor, and client-deployment language over education or training positioning.
- Avoid generic SaaS hype, invented product claims, placeholder metrics, and decorative labels that weaken credibility.
- Use hyphenated punctuation instead of em-dashes in visible copy unless the user explicitly asks otherwise.

## Bilingual And Presentation Rules

- Preserve English and Chinese parity on mirrored proposal surfaces.
- Maintain the established full-block bilingual structure when a page already uses separate `.en` and `.zh` wrappers.
- Protect Chinese typography, spacing, and line-break quality. Do not make font choices or layout changes that degrade Chinese rendering.
- Keep long-form proposal pages readable on desktop, mobile, and PDF export paths.

## Technology Expectations

- For docs work, do not assume React, Next.js, Tailwind, or build tooling. Stay within the existing static stack unless the task says otherwise.
- For Rust work, keep changes scoped to the owning crate when possible and validate the touched crate or module instead of the entire workspace first.
- When adapting outside guidance or reusable skills, translate it into Pacgate-specific rules instead of copying generic upstream conventions verbatim.

## Deployment Ground Truth (AIPC / client install)

- The client install is by our on-site engineer, and the runtime images are public
  on GHCR by design. Do not propose `docker login ghcr.io` for the client path.
  Verify state instead of assuming: anonymous HEAD on the GHCR manifest returns 200
  when public, 401 when still private. Flipping personal-account package visibility
  is UI-only; the API `/visibility` route 404s even with `write:packages`.
- Ollama `:cloud` tags are not local. Models like `deepseek-*-cloud` have no weight
  layers on disk (empty manifest `layers`) and route inference through ollama.com.
  They need no API key — auth rides the `ollama signin` OAuth session — so no-key
  does not mean local; verify with `ollama ps` (cloud tags never appear loaded) and
  the manifest, not by which endpoint was called. Only tags such as
  `gemma4`, `qwen3.8`, and `nomic-embed-text` run on-device.
- **Decided 2026-08-30:** cloud chat models (deepseek-v4-flash/pro) are INTENTIONAL
  for deer-flow and qm generation — the firm accepts prompt egress to ollama.com in
  exchange for faster research timelines. Do not re-flag this as a residency bug or
  propose switching chat to local models unless the user reopens the decision. The
  RAG pipeline itself (nomic embeddings, OpenViking extraction via gemma4, local
  Postgres) stays fully on-device; `ollama signin` remains an AIPC install
  precondition.
- The local Ollama model choice belongs to the user and can change per machine.
  Do not treat a tier set as a fixed repo constant; when a decision depends on it,
  check the current set (`ollama list`, `deer-flow-config.yaml`, `qm.config.jsonc`)
  and keep `deploy/client-bundle/ollama-models.txt` in sync with what configs use.
- A fresh clone is the only valid test for install-path changes. This dev box
  accumulates credentials, pulled models, and rendered gitignored configs, which
  hides failures a clean AIPC would hit. Prove installer and compose changes in a
  clean temp clone before claiming deploy readiness.