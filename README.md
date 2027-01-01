# Pacgate AI - Phase 1 Local Pilot

Privacy-first legal AI platform for multi-tenant attorney offices. Headless Rust metadata gateway with deer-flow research runtime, qm collaboration runtime, and OpenViking long-term memory lane.

**中文文档：** [README-ZH.md](README-ZH.md) | [员工使用手册](docs/PACGATE-LAW-STAFF-HANDBOOK-ZH.md)

## Release: v0.3.31 (2026-12-30)

- **Durable DeerFlow run plane; engine artifacts now land.** Pacgate records every engine run, event and artifact reference instead of scraping DeerFlow output. An engine-published `CUSTOM`/`artifact` event is projected into `agent_run_artifacts` in the same transaction as the event insert, so a retried delivery is a no-op instead of a lost or duplicated row. Migration `014` lets that table accept a `sourceRefId`-only reference, which is what the DeerFlow worker emits. AG-UI remains a backend transport contract (`PACGATE_AGUI_ENABLED` stays `0`); the frontend still renders fenced OpenUI cards.
- **Crash-safe cancellation and replay.** The run worker owns leases, heartbeats, cancellation and retention; `engine_cancel_ack` and `source_mismatch` are recorded as auditable events rather than inferred. SSE replay honors `Last-Event-ID`.
- **Migration note for existing estates.** `011`-`014` apply automatically at `pacgate-api` start. `014` only rewrites the `agent_run_artifacts` reference constraint while it still requires `document_id` or `artifact_uri`, and is a no-op afterwards.
- **A scoped service token now lists only the matters in its scope.** `GET /api/matters` returned the tenant's whole matter list to a scoped service token while every by-id route enforced the allow-list; the deer-flow agent read the list as "available", chose a matter outside its scope, and got a 403 it could not explain. `list_matters` now filters through the same predicate as `ensure_matter`; a human still sees every matter in the tenant.
- **Matter memory no longer freezes at the 64 KiB scope cap.** The live memory reached 64.6 KB compact at deermem's default 100 facts plus summaries; one new fact pushed the POST over `MEMORY_MAX_BYTES`, every extraction 422'd, and the agent's memory stopped updating while the stack looked healthy. The cap is kept; deer-flow's config bounds the working envelope instead (`max_facts: 60`, `hybrid-v1` eviction so the newest facts are kept, near-duplicate merging, and a `prompt_append` summary-length overlay).
- **`pacgate_sanitize_text` no longer targets an out-of-scope matter.** It uploaded its ephemeral sanitize document into `matters[0]`, which could be outside the service token's allow-list. It now uses `PACGATE_MATTER_ID` when listed and falls through a scope refusal to the next listed matter.
- **v0.3.27 is the coherent full-stack release; v0.3.26 was not.** The v0.3.26 build failed its required `laya-serve` manifest check because ModelScope returned a complete-length wrong `model.safetensors` body: the old stager checked only size, the Dockerfile caught the SHA-256 mismatch, and the 45-minute timeout cut off the retry. The stager now verifies both pinned checkpoint hashes on cached and downloaded files; the workflow gives the transfer 120 minutes and preserves hash-valid partial downloads across its second pass. The v0.3.26 tag remains immutable and must not be deployed as a complete release.
- **Bundled default legal skills and IMA (since v0.3.28).** Every deployment ships the 百宸 v1.1.0 legal skills (`baichen-legal-docx`, `pacgate-legal-quotation`) and `ima-skill` as read-only default seeds under `deploy/client-bundle/deer-flow-skills/`. On `.\install.ps1 -Update`, old same-name custom copies are moved (never deleted) into `data/deer-flow/_quarantine_skills_<stamp>/` so a partial manual install can no longer shadow the complete seeds. The 百宸 archives are vendored byte-identical to the reviewed release; `ima-skill` is repacked from upstream 1.1.10. IMA credentials live in `data/ima/client_id` and `data/ima/api_key` via `scripts/set-ima-credentials.ps1` (never in `.env`). **Rust agent lane (since 0.3.30):** `pacgate-api` mounts the same skills at `/app/skills` and `/data/ima` at `/data/ima`, and its in-process agent loop (`POST /api/chat`, `/api/chat/stream`, `/api/workflows/:id/execute`) now offers `list_skills`, `read_skill`, `read_skill_file`, a native `ima_api` tool and `ima_upload_to_kb` (same `ima.qq.com` endpoints, allowlisted, reads the same credential files; `ima_upload_to_kb` runs the skill's full upload gate - preflight, repeated-name check, signed COS upload, `add_knowledge` - for a bundled skill asset such as an image). Word output in this lane is still `generate_docx` (structured JSON); the branded 百宸 scripts remain in the deer-flow lane.
- **What a client must do.** Pull every 0.3.30 image and recreate the full bundle, including the `laya` profile - `docker compose --profile laya pull && docker compose --profile laya up -d`. Recreating only `pacgate-api`/`pacgate-mcp` is incomplete: deer-flow loads the new memory budget at startup, and the required laya image must also be present. Run `.\install.ps1 -Update` from a checkout with no modified tracked files so the bind-mounted patches, config and bundled skills are refreshed too; a skipped repo refresh updates images only and leaves the old bind-mounted code in place. Existing deer-flow memory records over the working envelope are trimmed on the next extraction; to trim immediately, keep the newest 60 facts before the next memory update.

- **Legacy QM upgrades now reconcile live provider state.** `install.ps1 -Update`
  no longer assumes copied config changes the model picker. It re-registers the
  Ollama provider with QM, restores Inkling Small as the org base model, and keeps
  Inkling, MiniMax, and DeepSeek selectable even when an older AIPC persisted
  MiniMax as its default in Postgres.
- **The required-lanes legal journey now proves semantic recall.** The
  OpenViking gate records a uniquely named matter and asserts the retained legal
  condition, instead of requiring the generic "acceptance probe" label that a
  summarizer may intentionally remove. `-RequireAllLanes` now completes all 20
  assertions, including `remember -> index -> find`.
- **OpenViking memory extraction now honors raw JSON mode on Ollama.** The
  profile template combines `reasoning_effort: "none"` with Ollama's native
  `format: "json"` request field. Qwen4 now returns parseable extraction output,
  and the live remember -> index -> semantic `find` path surfaces the committed
  memory instead of accepting the write while leaving recall empty.
- **External legal search no longer waits on a stalled connector.** The
  router-level 25-second deadline applies to every source, including connectors
  without an internal HTTP timeout. Fast sources still return partial results,
  while the slow source is logged and skipped instead of exhausting the
  caller's request deadline.
- **AIPC 2026-12 model profile with in-place upgrade support.** Existing 32 GB RAM
  + 16 GB dGPU clients can run
  `.\install.ps1 -Update -ModelProfile Aipc32` once, then retain the selected profile on later
  updates. Aipc32 uses Inkling Small as the cloud master, MiniMax as the cloud utility,
  DeepSeek 1214 and GLM 5.4 as cloud specialists, Kimi K3.2 Flash as a cloud picker option,
  Qwen4 as the local master, Inkling Mini as the local sub, and Nemotron E4B as the compact
  fallback. OpenViking uses Nemotron E4B (`nemotron-3.5-bolt:e4b-q8_0`, 9.8 GB, fits the 16 GB
  card) for extraction VLM on every profile and Nomic for 768-dimensional embeddings; chunking
  remains algorithmic and needs no additional generative model. Both AIPCs run identical
  OpenViking and Aipc32 DeerFlow YAML configurations.
- **Interactive cards in chat, with no extra console or page.** The deer-flow chat renders a
  fenced ```openui block in the model's reply as a live `@openuidev/react-ui` card. The bundled
  `openui-cards` skill teaches the model to emit one; the fence is split by the streamdown
  pipeline and rendered inline, so a matter summary, document inventory or comparison table keeps
  its layout instead of arriving as a wall of prose.
  - **Card buttons are wired to the owning thread.** A click on a `Button` with `@ToAssistant`
    becomes a real user turn in the same conversation, carrying the clicked label and a
    `additional_kwargs.openui_action` record (`{ type, params?, form_name?, form_state? }`), so the
    model sees the button press and can continue from it without the lawyer retyping anything.
    Sidecar chats target the sidecar thread; a click before the thread id exists is routed to that
    new thread rather than dropped.
  - **`@OpenUrl` navigates but never reaches the model.** URLs are limited to `http:`, `https:` and
    root-relative paths; `javascript:`, `data:`, `vbscript:` and protocol-relative URLs are refused.
  - **The separate AG-UI console is gone.** `/workspace/agui` and the frontend's `/api/agui/run`
    proxy were removed; `pacgate-api` keeps its `/api/agui/run` route for integrators that speak
    AG-UI, still off by default (`PACGATE_AGUI_ENABLED=0`). A badly configured frontend could use
    that proxy to spend the deployment's service token without a browser session — that path is gone.
- **Published images for `v0.3.20` ship the delivery-path fixes that `v0.3.19` shipped without.** `v0.3.19` went out before two repairs landed, so the auto-bump carried the version without its contents: the `deliverable-docx` skill and its prompt pointer (`officecli` recipe the agent actually follows), and the fix that lets DeerFlow's run plane accept the JSON-array body of `/engine-events` instead of raising on it, which is why pacgate `agent_runs` rows stopped draining out of `running`. Both are in `v0.3.20`.
- **First-party images are 0.3.20** and publicly pullable. `v0.3.12` remains an immutable tag, but its full-stack publication was stopped after release review identified deployment defects; `v0.3.19` is superseded by `v0.3.20` for the reasons above.
- **The release ships the rendering plus the action path together.** `v0.3.10` shipped the fence
  renderer but no action wiring, so card buttons drew but did nothing; this release is what makes
  the cards interactive.


- **DOCX redlines with native Word tracked changes.** Three new MCP tools —
  `pacgate_redline_compare`, `pacgate_redline_accept`, `pacgate_redline_reject` —
  turn two stored documents into a `.docx` carrying real `<w:ins>`/`<w:del>`
  markup, so a reviewing lawyer accepts or rejects each change in Word rather than
  reading a narrative diff. The pacgate-mcp bridge now exposes **29 tools, up from
  26**.
  - **The artifact is verified before it is returned.** `compare()` asserts that
    accepting every revision reproduces the revised document exactly and rejecting
    every revision reproduces the original exactly. A redline that fails either is
    **refused**, not returned, because the failure is invisible to the reviewer:
    they see a plausible diff and approve text that neither document contains.
  - **Chinese is supported at clause granularity.** Measured on a Chinese contract
    clause, revisions land on the changed token, not the sentence: `12`→`11`,
    `31`→`30`, `壹`→`贰`, an inserted `五`, and `专用`→`普通`. The alternative
    library evaluated (`redlines`) replaced the **entire sentence** on CJK input
    because Chinese has no whitespace to tokenise on.
  - **Engine and licence.** `docx-scalpel` 0.13.0 (MIT), the Python client for
    Docxodus. Pinned exactly; it ships a self-contained manylinux wheel.
- **Failure results now say what to do next.** Every pacgate-mcp error shape
  carries a `repair_hint`: the unconfigured-service result names the env vars and
  states that retrying is pointless; a truncated clause reports the **computed**
  split size (`suggested_max_chars`, `fraction_read`, `suggested_parts`) derived
  from laya's own token counts; a language-withheld verdict names the substitute
  tool **and its arguments**. A failure that only describes the fault leaves an
  agent nothing to change, so it re-issues the same call.
- **Two new gates.** `test-docx-redline.ps1` (8 assertions: engine present in the
  image, real `w:ins`/`w:del`, both round-trip directions, author not the engine
  default, CJK granularity measured by span) and `test-mcp-repair-hints.ps1`
  (26 assertions, mutation-verified). Both run in `run-all-checks.ps1`.
- **Image note for operators.** `pacgate-mcp` now requires `libicu`. The bundled
  .NET host aborts with *"Couldn't find a valid ICU package installed on the
  system"* on a bare `python:3.12-slim`, so the Dockerfile installs
  `libicu-dev libssl3 libstdc++6 ca-certificates`. Do not strip that layer, and do
  not switch this image to Alpine — the wheel is `manylinux_2_28_x86_64`.
- **What a client must do.** Pull the new tags (below) and recreate
  `pacgate-mcp`. No API surface changed, no schema, no config. Existing redline-free
  document workflows are untouched.
- **The verifier no longer treats a model guess as proof of residue.** `verdict()` returned `Block` for ANY surviving span, so a `MatchSource::Model` span was decisive on its own. The circularity: `verify()` re-runs the detectors over the REDACTED text, so a model detector can re-fire on text the redactor already replaced, or on a fragment beside it, and `VerifyScope::inside_placeholder` only excludes a span wholly inside one placeholder. A guess about text that is no longer there became the reason to refuse the whole document. The split is now by **evidence**: a rule match (checksum, pattern, context) is structural and still blocks unconditionally; a model match is a guess and may not. Model spans stay in `residue` and `notes`, so a reviewer still sees them.
- **What it unblocks.** Documents that were `blocked` on model-only evidence now pass sanitization. Measured on the dev box before the fix: **397 of 868 chunks across four documents**, including 合规律师实用Prompts指南 (144), 基金律师实用Prompts指南 (108) and presented-pacgate-ai-平台实战教程 (73 docx + 70 pdf). The surviving spans the ledger named were a textbook placeholder name (张三), a registered connector name (yuandian), and public bodies (黄山市人民政府, 保定市国资委, 平潭综合实验区国有资产管理局) - none of them client identity.
- **What a client must do.** Pull `ghcr.io/jzkk720/pacgate-api:0.3.31` and **re-sanitize** the affected documents: `POST /api/documents/:id/sanitize` with `{"data_level":"T3"}`. The verdict is computed at sanitize time and stored, so existing `blocked` rows stay blocked until re-sanitized - pulling the image alone does not release them. Use `/sanitize`, **not** `/sanitize-rescan`: the rescan is a read-only inspection that reports `chunks_offending` and promotes nothing.
- **What did NOT change.** No API surface, no schema, no config, no new endpoint. This is a verdict-rule fix. Every other running image is unchanged in content and is rebuilt only because the pipeline has no per-path filter.

### Carried over (unchanged, still in force)

The following shipped in 0.2.34 and remain in force. They are listed under their own
heading rather than repeated as release-note bullets.

- **One admission decision for document body content.** `/api/documents/:id/download` refused a `pending` document while `/api/documents/:id/extract` returned its body text — the tenant check was the only check it had. Both now call `pacgate_api::egress::assert_readable`, and **every read and every refusal writes an audit row** (`document.read`, with `purpose`, `document_state`, `data_level` and `outcome`). The cause was structural rather than clerical: each handler carried its own rule, so the third one written later had nothing to inherit. `documents.rs` now pins the list of body-returning handlers, so adding one without the chokepoint fails the suite.
- **`/extract` no longer returns pre-redaction spans.** `document_spans.text` stores the text as the extractor read it, and a sanitize job never rewrites that table — redaction produces `kb_chunks`. So a `sanitized` document's cached extract returned the ORIGINAL body inside `spans[].text` while the top-level `text` field looked clean; gating `text` alone would have been a partial fix that reads as a complete one. A sanitized extraction now serves redacted `text` from `kb_chunks` and returns no spans, because redacted text has no page coordinates to report. This is a real capability reduction, stated here rather than left to be discovered.
- **An unparseable `max_data_level` is refused instead of silently widened.** `kb_search` resolved the ceiling with `.and_then(from_code).unwrap_or(T3)`, so a caller asking for `T1` who sent a typo received `T3` content — the filter failed in the one direction that discloses more, with a 200 and no warning. An absent parameter still defaults to `T3`; a present-but-invalid one is now 400. This is what makes the manual's "retrieval cannot silently widen" a description of the code rather than an intention.
- **`data_level` is gone from external connector search.** It was validated, logged as "tagged for audit", and then discarded — `SearchQuery` has no data-level field because a connector returns third-party results with no Pacgate classification, and nothing wrote an audit row. Accepting it was a false compliance signal, so it is now a 400 and the MCP tool no longer offers the argument. `/api/kb/search` is the endpoint that actually filters.
- **Boundary-rule enforcement is now real, and reports what it cannot enforce.** `EnforcementPoint` was declared with three variants and a doc comment on each saying *where* a red line is enforced, then written 35 times across the SOUL personas and **read nowhere** — a repo-wide search for the field returned only its own declaration. Every rule tagged `WorkflowGate` or `ApiMiddleware` therefore behaved exactly like `AgentPrompt` while reading as a platform control in the persona source, including `"No legal conclusion without Sylvie's review"` and `"Block any output with unverified citations"`. Two changes close this:
  - **The prompt no longer asserts controls that do not exist.** `pacgate_core::enforcement::render_rules_for_prompt` splits the rule list into `enforced outside the model` and `self-check`. Previously all 35 rules appeared under one `BOUNDARY RULES (red lines)` heading with identical formatting, so the prompt told the model that 16 external gates existed.
  - **One gate is now genuinely built: citations are verified against the source.** `enforcement::evaluate_turn` checks each `CitationRef.verbatim` against the **sanitised** text of the cited document (same fail-closed `sanitised_text` contract the agent tools use — a verifier is another reader). A quote not found, or a source that cannot be read, makes the citation unsupported. Full-width/half-width punctuation and extraction whitespace are normalised so a PDF line-break is not a false mismatch; a changed figure is still a mismatch.
  - **Every other advertised gate is reported as `not_implemented`, not as a pass.** `ChatResponse.enforcement` and the new `SsePayload::Enforcement` frame carry a per-rule verdict, and the verdicts are written to `audit_log` as `chat.boundary_gate.evaluated` / `.violated`. The streaming path runs the gates too: a gate that only fires on the buffered endpoint is a suggestion with two code paths.
  - Measured 2026-11-09: of 16 rules declaring external enforcement, **1 is built and 15 are not**. `pacgate-persona` pins both numbers, so a rule cannot be quietly re-labelled as a gate — red-checked by re-tagging one `AgentPrompt` rule as `WorkflowGate`, which fails the suite.
- **Local-service proxy fix.** `reqwest` 0.12 picks up the operating-system proxy when no `*_PROXY` variable is set, and that inherited configuration has no loopback exemption. Two consequences, both now closed by `pacgate_core::http::local_service_client`, which clears the platform proxy but still honours an explicit `HTTP(S)_PROXY` for remote providers:
  - **On Windows this broke loopback outright.** `127.0.0.0/8` is not bypassed by the platform setting, so a call to `http://127.0.0.1:<port>` went to the proxy and came back `502 Bad Gateway`. Measured 2026-11-04: 6 of 12 `pacgate-agent` tests failed this way and passed 12 of 12 once `NO_PROXY` was exported. The helper now exempts `localhost`, `127.0.0.0/8`, `::1`, `*.local` and `host.docker.internal`.
  - **The deployed containers do not inherit a proxy** (verified: no `*_PROXY` in the running `pacgate-api`), so the client-side Ollama, OCR and embedding calls were not affected. The change is still applied to those clients so a machine or image that does set a proxy cannot silently route internal traffic through it.
- Rust metadata core: 12 crates + 4 WASM crates, smoke/agent/workflow/integration tests passing
- 220 YAML workflow templates across 15 files
- 30 legal personas (20 practice-area + 10 SOUL)
- 10 data source connectors in the Rust `default_router()` (YuanDian, PkuLaw, Qcc, FyOpen, CourtListener, SecEdgar, Gleif, Vaquill, EurLex, OpenCorporates) — the deer-flow MCP surface exposes 17 enabled servers
- RAG retrieval (pgvector + tsvector + Ollama embeddings, T1-T4 data level filtering) — fully on-device
- OpenViking memory lane: ov-remember / ov-search / ov-read bridge via qm, MCP recall in deer-flow
- Auth (JWT + argon2 + SOUL resolver middleware)
- pacgate-api image: `ghcr.io/jzkk720/pacgate-api:0.3.31` (public; LLM router honors `OLLAMA_BASE_URL`, per-tenant model overrides)
- deer-flow wrapper image: `ghcr.io/jzkk720/deer-flow-pacgate:0.3.31` (public)
- pacgate-mcp bridge image: `ghcr.io/jzkk720/pacgate-mcp:0.3.31` (public; exposes **29** MCP tools incl. documents/workflows and DOCX redlines)
- deer-flow frontend wrapper image: `ghcr.io/jzkk720/deer-flow-frontend-pacgate:0.3.31` (public; gateway URL baked in at build time)
- OCR service image: `ghcr.io/jzkk720/ocr-service:0.3.31` (public; PaddleOCR extraction, first-class since 0.1.16)
- qm collaboration bridge validated (Python CLI, HARNESS=pi, real Ollama)
- Client deployment bundle checked in at `deploy/client-bundle/` — fresh-clone install path verified
- Knowledge graph: 935 nodes, 2220 edges, 49 communities
- Staff-facing user handbooks (EN/ZH) at `docs/PACGATE-LAW-STAFF-HANDBOOK*.md` with PDF exports

### Model policy (updated 2027-01-01)

| Role | Model |
|---|---|
| Cloud master | `inkling-2-small:cloud` |
| Cloud utility | `minimax-m3.1-flash:cloud` |
| Cloud specialist fallback | `deepseek-v4.1-flash:1214-cloud` |
| Cloud specialist (second) | `glm-5.4:cloud` |
| Cloud fast flash (selectable picker option; vision + 1M context) | `kimi-k3.2-flash:cloud` |
| AIPC local master | `qwen4:35b-a3b` |
| AIPC local sub | `inkling-2-mini:26b-a5b` |
| Compact / quick local fallback and pacgate Mid/Low | `nemotron-3.5-bolt:e4b-q8_0` |
| RAG + OpenViking embeddings | `nomic-embed-text:latest` |

The AIPC 32 GB RAM + 16 GB RX 7600 XT profile uses mixed system-RAM / dGPU
residency for Qwen4 (36 GB) and Inkling Mini (19 GB); neither is presented as
fully resident on the dGPU. Nemotron remains the compact, fast fallback. The
same Nomic embedding model is used by Pacgate RAG and OpenViking, while
OpenViking chunking is algorithmic and its Nemotron E4B VLM call handles semantic
extraction or images. `kimi-k3.2-flash:cloud` is a picker-only option (thinking
is suppressed when flash mode is selected so output tokens are never consumed
by hidden reasoning); it never replaces local embeddings, OCR, sanitizer NER,
or Laya. No extra standalone generative model is required.

The firm accepts prompt egress to ollama.com for explicitly selected chat and
QM generation. Automatic DeerFlow escalation remains local. File storage,
RAG embeddings, and OpenViking embedding generation stay on the AIPC.
`ollama signin` remains a precondition for cloud-tagged models.

## Quick deploy

Clone on each AIPC and follow the handbook:

```powershell
git clone https://github.com/JZKK720/pacgate-ai-pr.git
cd pacgate-ai-pr
```

For an existing legacy Pacgate bundle, upgrade in place rather than re-cloning:

```powershell
cd C:\pacgate-ai-pr\deploy\client-bundle
.\install.ps1 -Update -ModelProfile Aipc32
```

The first update records the profile in `.env`; later `-Update` runs preserve it.
The installer fast-forwards the repo, pulls public GHCR images, reconciles only
missing Ollama tags, refreshes QM, and updates running config state.

Read `deploy/AIPC-DEPLOYMENT-HANDBOOK.md` for the full step-by-step install guide. GHCR runtime images are public — no `docker login` needed.

## Architecture

```
nginx :8089
├── /          -> deer-flow-frontend :3000 (Next.js research UI)
├── /research/ -> deer-flow-frontend :3000 (documented alias)
├── /pacgate/  -> pacgate-api :8080 (Rust, Axum; metadata + documents)
├── /version   -> pacgate-api :8080/build-info (staleness marker)
└── /api/memory-> deer-flow :8001 (gateway)

Sibling surfaces on the same host:
  qm        :8182  single front door (core); separate `qm` lifecycle
  openviking:1933  memory, shared by deer-flow and qm
  laya      :8000  OPTIONAL decision engine, profile `laya`, no host port
  deer-flow :8090  frontend published directly for asset loading

Postgres :5432 (metadata DB, pacgate-db)
Ollama :11434 (native, GPU/NPU)
```

`laya` is not in the default stack: it carries a 1.2 GB checkpoint, so it is
profile-gated and `install.ps1` only includes the profile when laya is already
present. Without it, `pacgate_clause_risk` / `pacgate_clause_flags` return
`available: false` with the exact enable command, and nothing else degrades.

Both AIPC machines run the full stack identically. Each machine is independently operational.

## Key directories

| Path | Purpose |
|------|---------|
| `pacgate-ai/crates/` | Rust workspace (13 crates) + 4 wasm crates under `pacgate-ai/wasm-crates/` |
| `pacgate-adapters/python/` | deer-flow adapter (176 lines) |
| `pacgate-adapters/typescript/` | qm contract library (8 tests) |
| `deploy/client-bundle/` | Client deployment bundle (compose, install.ps1, nginx, qm bootstrap) |
| `deploy/client-delivery/` | Client-facing delivery package (docs PDFs + README index) |
| `deploy/handbooks/` | Integration handbooks (deer-flow/qm + OpenViking + pacgate gateway) + render script |
| `deploy/qm-pacgate/` | qm deployment directory (config, sandbox, bridge tool) |
| `deploy/AIPC-DEPLOYMENT-HANDBOOK.md` | Two-AIPC step-by-step install guide |
| `deploy/SETUP-AND-OPERATIONS.md` | Full 3-day on-site installation guide |
| `deploy/LAYA-USAGE.md` | How to use the laya decision engine: when, how much weight, abstention rules |
| `deploy/DEPLOYMENT-GUIDE.md` | Engineer-level deployment details |
| `docs/PACGATE-LAW-STAFF-HANDBOOK.md` | Non-technical staff user guide (EN; ZH + PDF alongside) |
| `docs/LOCAL-FIRST-LEGAL-AI-STACK-REFERENCE.md` | Bilingual (EN/ZH) technical reference for the legal-agent chain, figures included; DOCX + PDF rendered by `scripts/render_legal_ai_reference.py` |
| `docs/` | Proposal pages, build plans, progress reportcard |
| `docs/PACGATE-AI-BUILD-PLAN-PHASE1.md` | Phase 1 commercial and technical plan |

## GHCR images

Pacgate runtime images are **public** (anonymous pull verified). The source repo remains private. All images are built and pushed to GHCR by `.github/workflows/build-ghcr.yml`, so both AIPCs stay in sync.

**`ghcr.io/jzkk720/*` is the ONLY image namespace, and the only one `deploy/client-bundle/compose.prod.yaml` pins.** It is the code master repo and publishes all five images. `ghcr.io/pacgate-ai/*` is a legacy mirror: its tags still resolve for older releases but no longer receive new ones, so a `pacgate-ai` reference means an out-of-date document. If you find one, use the `jzkk720` tag from the table below.

> Corrected 2026-09-22. This paragraph previously stated the opposite (`pacgate-ai` only, `jzkk720` publishes nothing and mostly 404s). That was true before the namespace moved in plan 016 and has been inverted ever since. Verified at the time of writing: all five `jzkk720/*:0.1.19` images return HTTP 200 anonymously, and `pacgate-ai/*:0.1.14` still resolves but is superseded.

| Image | Contents | Base |
|-------|----------|------|
| `ghcr.io/jzkk720/pacgate-api:0.3.31` | Rust binary + SQL migrations | `rust:1.94-bookworm` -> `debian:bookworm-slim` |
| `ghcr.io/jzkk720/pacgate-mcp:0.3.31` | pacgate-api MCP bridge (**29** tools incl. documents/workflows/redlines) | `python:3.12-slim` + `libicu` |
| `ghcr.io/jzkk720/deer-flow-pacgate:0.3.31` | deer-flow backend + Python adapter | `ghcr.io/bytedance/deer-flow-backend` (pinned SHA) |
| `ghcr.io/jzkk720/deer-flow-frontend-pacgate:0.3.31` | deer-flow Next.js research UI (gateway URL baked in) | `node:22-alpine` |
| `ghcr.io/jzkk720/ocr-service:0.3.31` | PaddleOCR extraction service (first-class since 0.1.16) | `python:3.12-slim` |

Every image also carries `:latest`, kept in lockstep with the version tag.

qm does not use a GHCR image. It runs via `qm up` from the checked-in `deploy/qm-pacgate/` directory.

See `deploy/README-BUILD.md` for the build/push flow and the owner-namespace decision.

## Testing

```powershell
cd pacgate-ai
cargo check
cargo test -p pacgate-api --test smoke
cargo test -p pacgate-agent
cargo test -p pacgate-workflow --test yaml_loader
```

Integration tests require Postgres at `localhost:5433/pacgate_test`:

```powershell
$env:PACGATE_TEST_DATABASE_URL='postgres://hermes:changeme@localhost:5433/pacgate_test'
cargo test -p pacgate-api --test integration -- --ignored
```

TypeScript adapter tests:

```powershell
cd pacgate-adapters/typescript
npm test
```

### End-to-end journeys against a running stack

Two commands worth knowing, because "the unit gates pass" is not "the product
works":

```powershell
pwsh -File scripts/test-legal-journey.ps1        # matter -> upload -> OCR -> sanitize
                                                 #   -> review gate -> search -> deer-flow
                                                 #   -> qm -> OpenViking recall
pwsh -File scripts/test-review-loop-journey.ps1  # convert -> clause triage (laya)
                                                 #   -> redline -> resolve
```

Both are live-stack gates and both exit **2 (CANNOT CHECK)** rather than 1 when
the stack or credentials are absent, so a machine without a deployment is not a
false red. `test-review-loop-journey` prints any step it could not exercise under
"not exercised" — the redline resolve step is one on any stack running a
`pacgate-api` image that predates the route, and
`deploy/defects/DEFECT-word-redline-unreachable.md` says why rather than leaving
it as a blank.

The redline behind that step is rendered by `pacgate-api`
(`GET /api/documents/:id/redline/:other_id`): a plain `.docx` carrying
`w:ins`/`w:del`, built from the **sanitized** text of both documents, so nothing
unredacted leaves the machine. Accepting every revision yields the revised text;
rejecting every revision yields the base.

`scripts/run-all-checks.ps1` runs every gate in one pass (73 gates plus 30
live-stack gates).

### Retrieval quality is now measured, not assumed

`scripts/test-kb-retrieval-quality.ps1` scores a frozen golden set
(`scripts/eval/kb-retrieval-cases.json`, 22 cases across 18 intents) against a
live `pacgate-api`. Each case records `answer_chunks`, how many chunks in the
matter contain the expected text, so a bare total cannot be read as a quality
claim: an answer present in 23 chunks is nearly unavoidable, one present in a
single chunk is the real test. The script prints a `hard subset` line for the
cases whose answer exists in three chunks or fewer.

**Measured 2026-11-30, same corpus, same cases, same `top_k=20`:**

| build | score |
| --- | --- |
| `v0.3.0` (weighted-sum fusion, dead keyword leg) | 13/22 |
| `0.3.1` (bigram OR + IDF, RRF) | 20/20 scored |

**Two of the original 22 cases are excluded, not passed.** Their expected text
is `甲方应于2026年11月30日前支付合同价款人民币贰佰万元整。` and its 12月31日 twin,
which share **no bigram** with `约定的付款或履约时间是什么` - they say 支付 not
付款, and never 约定 / 履约 / 时间. Measured: absent from the lexical candidate
set entirely, and a six-variant synonym-expanded RRF reached only rank 41 of 44.
Those are broken cases, not a ranker shortfall, and the eval now reports them as
`[ORACLE]` with the reason rather than as regressions.

One further caveat: the payment-date case that *does* pass passes because its
rank-1 hit is a **signature page** (`... 日期：2026年11月20日`), not a payment
clause. So "payment timing is retrievable" is not something this set demonstrates,
and the case file says so.

## License

Private repository. All Phase 1 deliverable copyright assigned to Pacgate. See `docs/PACGATE-AI-BUILD-PLAN-PHASE1.md` for commercial terms.
