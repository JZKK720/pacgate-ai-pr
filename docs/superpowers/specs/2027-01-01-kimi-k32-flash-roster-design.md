# Kimi K3.2 Flash roster + ModelScope staging optimization - short design

Date: 2027-01-01
Status: Autopilot-approved (Option A, user-requested `kimi-k3.2-flash` integration)

## Intent and why

The operator pulled `kimi-k3.2-flash:cloud` into the host Ollama store and wants Pacgate's model bundles, model picker, and model-backed services optimized around it. ModelScope enters the request because Laya weights are staged from ModelScope in CI. Both surfaces need to work for a fresh AIPC install and for the machines already deployed.

## Measured facts driving the design (2027-01-01, live Ollama + deer-flow 0.3.31 container)

- `kimi-k3.2-flash:cloud`: 335B MoE, 1M context, vision + thinking + tools (`ollama show`). `ollama show` lists thinking levels `false, low, medium, high, max` (default `medium`), but `reasoning_effort: "none"` on `/v1/chat/completions` also returns zero reasoning tokens.
- `reasoning_effort: "low"` on a 1,500-token Chinese legal prompt returned 0 visible chars (`finish_reason=length`, all budget to reasoning). With `reasoning_effort: "none"` the same prompt returned 2,592 chars.
- Through deer-flow's real `AppConfig` + `create_chat_model` factory with `when_thinking_disabled: reasoning_effort: none`:
  - thinking off (`flash` mode, deer-flow's default for unset mode): `PONG`, `finish_reason=stop`, 9 output tokens.
  - thinking on (`reasoning_effort=low`): `PONG`, `finish_reason=stop`, 38 output tokens.
- Multi-turn Chinese NDA tool loop (`list_documents` + `kb_search` -> `generate_docx` with a 14k-char contract -> clean summary): succeeds with thinking off or `low`. On an empty KB with a minimal system prompt and `reasoning_effort: none`, Kimi can repeat `kb_search`; deer-flow's real lead-agent prompt plus auxiliary pins avoids relying on Kimi for background jobs.
- Strict `json_schema` via Ollama `/v1` with `reasoning_effort: none` is not honored by the cloud provider path for Kimi or for Inkling, MiniMax, DeepSeek 1214, or GLM 5.4 (tested side-by-side). Local `nemotron-3.5-bolt:e4b-q8_0` remains the right owner of strict-JSON and title/memory/summary lanes.
- ModelScope staging today (`scripts/stage-laya-models.ps1`):
  1. Reads `$listing.Data.Revision`, which is always `null` on ModelScope's listing API (verified live). It then falls back to `https://huggingface.co/api/models/convaiinnovations/laya` to find the snapshot SHA - the exact host ModelScope exists to avoid. On a China-side build host where huggingface.co times out, every run lands in the synthetic-hash fallback key and changes key whenever file count changes, invalidating warm caches and mismatching HF's expected revision key.
  2. Downloads with `Revision=$Revision` (`master`, mutable) instead of the resolved commit SHA, so `master` moving mid-staging can mix files from two commits.
  3. Deletes `$dest` before every attempt and restarts from byte 0. ModelScope supports HTTP `206` Range resumes (verified live). With PowerShell's default progress bar enabled, `Invoke-WebRequest` on a 800 MB file over a 0.59 MB/s link is also 10x+ slower due to progress-record overhead.

## Approaches

1. **Option A (chosen): add Kimi as a first-class selectable cloud option everywhere chat models are selectable; keep local/privacy-sensitive/strict-JSON lanes on their proven models; fix ModelScope commit pinning and Range resume in the Laya stager.** Zero risk to shipped defaults, zero VRAM cost on 16 GB cards, no silent egress.
2. Option B (rejected for shipped defaults): promote Kimi to `pacgate-api` `PACGATE_MODEL_MAIN` or QM `PI_MODEL` or deer-flow `models[0]`. Rejected because `pacgate-llm` hardcodes `reasoning_effort: "none"` (where Kimi retrieval-spun in one probe while Inkling did not), and changing `models[0]` to cloud breaks `test-chat-no-auto-egress.ps1` and the 2026-09-25 no-auto-egress posture. Operators can still opt in per machine via `PACGATE_MODEL_MAIN=kimi-k3.2-flash:cloud`, QM `PI_MODEL`, or `regen-local-model-override.py --promote kimi-k3.2-flash-cloud` (and `-AllowCloudDefault` already auto-promotes the first active `:cloud` entry if requested).
3. Option C (rejected): retire GLM 5.4 or MiniMax to keep 4 cloud entries. Removes a working specialist for no capacity benefit, since `:cloud` tags use 0 local GB.

## What changes (chosen design)

### 1. Model picker (deer-flow)
- Add `kimi-k3.2-flash-cloud` (`model: kimi-k3.2-flash:cloud`) after `glm-5.4-cloud` in:
  - `deploy/client-bundle/deer-flow-config.yaml`
  - `deploy/client-bundle/deer-flow-config.test-profile.yaml`
  - `deploy/deer-flow-pacgate/config.yaml`
- Settings: `max_tokens: 8192`, `temperature: 0.1`, `top_p: 0.9`, `supports_thinking: true`, `supports_vision: true`, `supports_reasoning_effort: true`, `when_thinking_disabled: {reasoning_effort: none}`, `stream_chunk_timeout: 120`.
- Keep `models[0]` = `nemotron-bolt-7b-local`, `model_routing.local_model` and `model_routing.cloud_model` local, and `title` / `summarization` / `memory` on local Nemotron (unchanged).
- Regenerate this machine's gitignored `deer-flow-config.aipc-32g.yaml` with `render-model-profile.ps1` so the running stack picks up Kimi, then recreate `deer-flow` with its existing compose file set and verify `/api/models` and live generation through nginx.

### 2. Bundles and QM
- Add `kimi-k3.2-flash:cloud` to `deploy/client-bundle/ollama-models.txt` (cloud section). `:cloud` tags have no weight layers, so pre-pull costs disk 0 GB and install preflight already pulls missing tags.
- Add `kimi-k3.2-flash:cloud` to `deploy/qm-pacgate/register-ollama-provider.ps1` default `$Models` list (5 cloud tags now) and comments, keeping default `$Model` = `inkling-2-small:cloud`. Update `scripts/test-model-role-roster.ps1` and `scripts/test-aipc-capacity-fit.ps1` (`= 0` size entry) and `scripts/test-model-profile-render.ps1` (expected cloud order) and `scripts/test-model-profile-install.ps1` (Aipc32 pull count 8 -> 9, since `ollama-models.aipc-32g.txt` adds 2 local tags over 9 base = 11? Verify: current base pre-pull non-comment entries = 6 (`e4b`, `nomic`, 4 cloud); Aipc32 adds `qwen4`, `inkling-2-mini` = 8. Adding Kimi to base makes 7 + 2 = 9).
- Add `kimi-k3.2-flash:cloud` to `pacgate-ai/crates/pacgate-core/src/lib.rs` `local_model_roster()` per-tenant override suggestions (not `DEFAULT_*_TAG`), and to `scripts/bench-tool-loop.ps1` default model list.

### 3. Surfaces that intentionally do NOT change model bindings
- **`pacgate-api` tiers:** `DEFAULT_MAIN_TAG` stays `inkling-2-small:cloud`; Mid/Low stay `nemotron-3.5-bolt:e4b-q8_0`. Operators can set `PACGATE_MODEL_MAIN=kimi-k3.2-flash:cloud` in `.env`.
- **OpenViking:** dense embedding stays `nomic-embed-text` (768-dim; Kimi has no embedding output). VLM stays local (`nemotron-3.5-bolt:e4b-q8_0` in `ov.conf.template`, `qwen4:35b-a3b` in Aipc32) so document images/chunks are not sent to ollama.com without an explicit opt-in (`OPENVIKING_VLM_MODEL`).
- **OCR:** stays PaddleOCR 2.9.1 (`ocr-service`); OCR produces spans and coordinates with fail-closed semantics. The deer-flow `ocr-extractor` agent inherits whichever picker model a user selects.
- **Sanitizer:** stays deterministic rules + local `bert4ner-base-chinese` NER (`pacgate-redact`); sending raw pre-sanitization text to cloud is prohibited. `pacgate-mcp` runs no LLM itself. The `sanitizer` review agent in deer-flow can use Kimi explicitly on sanitized material.
- **Laya:** stays `convaiinnovations/laya` multilingual + english checkpoints. No LLM substitution for calibrated clause probabilities.
- **ModelScope staging optimization (this is what changes for Laya / ModelScope):**
  - Resolve branch HEAD commit via ModelScope's own commit API `https://modelscope.cn/api/v1/models/<Repo>/commits?Revision=<Revision>&PageNumber=1&PageSize=1` (`Data.Commit[0].Id`), with `Invoke-RestMethod` retry. Only fall back to huggingface.co when `-Revision` is not a 40-hex commit SHA AND ModelScope's commit API failed. Never use `Data.Revision` (always null) or per-file `Revision` (per-blob last-modified commit).
  - Download every file pinned to `Revision=$resolvedCommitSha` rather than mutable `master`, while writing into `snapshots/$resolvedCommitSha/` and `refs/main` so offline `snapshot_download` finds a coherent snapshot.
  - Stream downloads with `System.Net.Http.HttpClient` (or `HttpWebRequest`) into a `.part` file and resume via HTTP `Range: bytes=<have>-` on retry, honoring `206 PartialContent` (and restarting cleanly on `200` when a server ignores Range). Set `$ProgressPreference = 'SilentlyContinue'` inside the download loop to eliminate progress-bar throttling.
  - Keep pinned SHA-256 verification (`$PinnedSha256` and per-file `Sha256` from metadata) on every cached and downloaded file, keep `trees/` removed, and keep exit codes 0/1/2 unchanged.

## Non-goals / anti-goals

- Do not touch the uncommitted Firecrawl v2 changes in `pacgate-mcp/server.py`, `pacgate-search/src/lib.rs`, `setup-qm.ps1`, `.env.example`, or their related scripts/plans.
- Do not switch default chat or auto-escalation to cloud egress.
- Do not move OCR, NER/sanitizer, Laya, or `nomic-embed-text` to a generative cloud LLM.
- Do not change Laya's pinned checkpoint SHA-256s or the 120-minute CI staging timeout.

## Verification

- Static gates: `test-model-role-roster.ps1`, `test-model-profile-render.ps1`, `test-model-roster-consistency.ps1`, `test-aipc-capacity-fit.ps1` (+ `-strict` wrapper), `test-model-profile-install.ps1`, `test-model-default-capacity.ps1`, `test-chat-no-auto-egress.ps1`, `audit-model-tags.ps1`, `test-auxiliary-model-pins.ps1`, `test-laya-tools.ps1`, `test-pdf-freshness.ps1`, `test-handbook-verify.ps1`.
- New focused unit test: `scripts/test-stage-laya-models.ps1` using a local loopback HTTP mock ModelScope server that verifies: branch HEAD resolved from `/commits` without contacting huggingface.co, downloads pinned by commit SHA, partial `.part` resumed with HTTP Range, SHA-256 mismatch retried, and resulting layout has `refs/main` + no `trees/`.
- Rust: `cargo test -p pacgate-core` (scoped to owning crate).
- Live stack: regenerate `deer-flow-config.aipc-32g.yaml`, recreate `deer-flow`, run `register-ollama-provider.ps1` to register all 5 cloud tags in QM, verify `/api/models` includes `kimi-k3.2-flash-cloud`, run a real generation through nginx with Kimi selected, and run the model-picker E2E gate.
- Docs: EN + ZH README, `README-client.md`, `AIPC-DEPLOYMENT-HANDBOOK.md` / `-ZH.md`, `deer-flow-openviking-pacgate-handbook.zh.md`, `qm-openviking-pacgate-handbook.zh.md`, re-render PDFs via `deploy/handbooks/render_handbooks.py`, sync copies to `deploy/handbooks/pdf/` and `deploy/client-delivery/docs/`.
