# Plan 044: wire the bundled legal skills and IMA into the Rust legal-journey lane

**Status:** RELEASED in `v0.3.30` (2026-12-29; commit `31d2af9` + release bump `788b6b3`; tag pushed, `build-ghcr.yml` run 52429195835 success, all 8 images PUBLIC, provenance gate PASSED, live stack converged, multistep 11/0, docgen e2e 19/0, soak 8/8 DELIVERED, legal journey 29/29).
**Written against:** `main` @ `4cbe82d` (`v0.3.29`)
**Depends on:** plan 043 (bundle-default legal skills v1.1.0 + `ima-skill` 1.1.10)
**Effort:** M (pacgate-agent + pacgate-api + reference doc render); round 4: M (ima_upload + skill doc repair)
**Risk of the fix:** LOW-MEDIUM — adds 5 tools to the offered catalogue (11 → 16) and sends two of them through the mutating-dispatch fence; the document-generation path is untouched (`generate_docx` unchanged).

---

## Why this exists

The 2026-12-27/28 field complaints from AIPC #1 and #2 were: IMA skill "missing required elements",
百宸 quotation skill looping on a "tool safety limit", both skills unreachable. Plan 043 vendored the
three skills as read-only seeds and proved them through the **deer-flow sandbox lane**
(`LocalSandbox.execute_command`, `node …/ima_api.cjs`, `python3 …/office_pair.py`). That lane is
covered by `scripts/test-legal-journey.ps1` step 8b.

The **Rust lane** — `pacgate-api`'s in-process agent loop behind `POST /api/chat`,
`POST /api/chat/stream` and `POST /api/workflows/:id/execute` — was not wired:

| Surface | Before (v0.3.29) |
|---|---|
| `GET /api/skills`, `/api/skills/:name` | worked (`pacgate-api/src/skills.rs`) |
| Agent tool catalogue (`pacgate-agent::tool_definitions`) | **11 tools, no skills tool, no IMA tool** |
| Live `/api/chat` probe ("do you see any IMA or skill tool?") | model answered "No … my full tool inventory is the 11 document/KB tools" |

Why it could not simply shell out like deer-flow: the `pacgate-api` image is `debian:bookworm-slim`
with `libssl3 + ca-certificates` only — **no node, no python, no curl, no jq** — so
`ima_api.cjs` and the 百宸 scripts cannot run there. The skill instructions *can* be read (the seeds
are already mounted at `/app/skills`), and IMA's wire contract is plain HTTPS JSON that a Rust
client reproduces exactly.

## What was wired

1. **`pacgate_agent::skills` (new, `crates/pacgate-agent/src/skills.rs`)** — the previously
   `pacgate-api`-private skill parser (`parse_frontmatter`, `list_skills_in`, `read_skill_in`,
   `is_safe_skill_name`, `collect_files`) moved here so `GET /api/skills` and the agent tools read
   the same seeds through one code path. Added `read_skill_file_in` with a path guard (no absolute,
   drive, `..`, hidden or symlink-escaping paths; NUL/invalid-UTF-8 refused as binary; 256 KiB cap
   on a UTF-8 boundary).
2. **`pacgate_agent::ima` (new, `crates/pacgate-agent/src/ima.rs`)** — Rust port of `ima_api.cjs`
   1.1.10: `POST {base}/<apiPath>` with `ima-openapi-clientid`, `ima-openapi-apikey`,
   `ima-openapi-ctx: skill_version=1.1.10`, JSON body; credentials from `config_dir/client_id` and
   `config_dir/api_key` first, then `IMA_CLIENT_ID`/`IMA_OPENAPI_CLIENTID` and
   `IMA_API_KEY`/`IMA_OPENAPI_APIKEY`. 16-endpoint allowlist (note + wiki families the bundled
   GUIDE documents); `openapi/check_skill_update` and `openapi/mcp_cloud_agent/*` are refused
   before any network call. Missing credentials return the skill's own message
   `未找到 IMA 凭证（clientId / apiKey）…`. HTTP errors never echo the API key.
3. **`ToolDispatcher`** — new `skills_dir: Option<PathBuf>` + `ima: Option<ima::ImaConfig>` fields,
   builders `with_skills_dir` / `with_ima` (`new()` signature unchanged, existing call sites
   compile untouched). New dispatch arms + `tool_definitions()` entries: `list_skills`,
   `read_skill`, `read_skill_file`, `ima_api` (catalogue 11 → 15).
4. **`is_mutating_tool("ima_api") == true`** — the same tool can write to the user's IMA account
   (`import_doc`, `append_doc`, `add_knowledge`, `import_urls`); a duplicate external write after a
   crash is worse than a conservatively `interrupted_unknown` run.
5. **Non-zero IMA `code` → tool error** — IMA reports business errors as HTTP 200 `{"code":-100,…}`;
   the `ima_api` arm turns that into `{"error": "IMA <path> returned code -100: <msg>"}` so the loop
   counts the call failed and the model reports `msg` instead of treating it as success.
6. **`pacgate-api/src/main.rs`** — reads `IMA_CONFIG_DIR` (fallback `/data/ima`, then
   `$HOME/.config/ima`, then `/root/.config/ima`) and optional `IMA_BASE_URL`, and chains
   `.with_ima(...)` + `.with_skills_dir(config.skills_dir)` onto the dispatcher. Both compose files
   already bind `./data:/data` for `pacgate-api` and set `PACGATE_SKILLS_DIR=/app/skills`;
   `/data/ima` already holds `client_id`/`api_key` after `scripts/set-ima-credentials.ps1`.
7. **`system_prompt_base.txt`** — "BUNDLED LEGAL SKILLS AND IMA" section: Chinese aliases
   (`百宸文档格式` → `baichen-legal-docx`, `百宸报价技能` → `pacgate-legal-quotation`,
   `IMA/知识库/笔记` → `ima-skill`), "call `list_skills`/`read_skill` instead of saying the skill is
   missing", honest lane boundary (Word output here is `generate_docx` JSON; the branded scripts
   run in deer-flow), IMA ≠ `kb_search`, report `code`/`msg` and stop on `未找到 IMA 凭证`.
8. **Docs** — `README.md` / `README-ZH.md` bullet, `deploy/client-bundle/README-client.md` bullets.
   `scripts/legal_ai_reference_content.py` Table 4 (15 tools, 4 new rows), Table 5 (corrected from
   its stale "twenty" to the 31 live `pacgate-mcp` tools in 9 groups — the two skill tools were
   missing), Table 7 wording; `docs/LOCAL-FIRST-LEGAL-AI-STACK-REFERENCE.{md,docx,pdf}` re-rendered.

## Validation

- `cargo test -p pacgate-agent` — 69 passed (was 53: +16; new: skills parser/catalog/file guard,
  IMA allowlist/credentials/headers/HTTP error, catalogue size 15, `is_mutating_tool("ima_api")`,
  4 tool-dispatch tests; existing 53 unchanged).
- `cargo test -p pacgate-api --lib` — 183 passed (+ new `main_wires_skills_and_ima_into_the_agent_dispatcher`).
- `pwsh scripts/test-rust-workspace.ps1` — PASS (workspace tests + pacgate-redact clippy clean).
- **Live** — a scratch `pacgate-server.exe` (final build) on a throwaway pgvector DB, live Ollama
  `inkling-2-small:cloud`, `PACGATE_SKILLS_DIR` = real seeds, `IMA_CONFIG_DIR` = real `data/ima`:
  - Probe 1 (`/api/chat`, Chinese prompt): `tools_used: list_skills, read_skill, ima_api`; the model
    listed all 10 bundled skills, quoted `pacgate-legal-quotation`'s description, called
    `ima_api openapi/wiki/v1/search_knowledge_base` and got `code: 0` with the user's real KB list.
  - Probe 2: `tools_used: read_skill_file, ima_api, read_skill_file` — `notes/GUIDE.md` read,
    `ima_api` `code: 0`, PNG refused as binary with the documented message.
  - Log line `offering tools … offered=15`.
- `scripts/test-legal-ai-reference-freshness.ps1` — PASS 6 checks (md/docx/pdf). Interpreter
  discovery now prefers `.venv/Scripts/python.exe` (PyMuPDF installed there) and passes `-W ignore`
  so the extractor deprecation warning no longer pollutes the readback; before this the PDF check
  reported CANNOT CHECK on this box.

## Round 4 (2026-12-29) — IMA image upload (MUST) and redistribution (MUST)

**Finding (probed live with the provisioned `data/ima` credentials on the host):**

| Endpoint | Result with local credentials |
|---|---|
| `openapi/mcp_cloud_agent/upload_temp_file` (`note-images.cjs --url` first step) | HTTP 200 `{"code":100001,"msg":"session ID is required"}` — needs an IMA MCP cloud-proxy session; not usable |
| `openapi/mcp_cloud_agent/get_access_url` | `{"code":200001,"msg":"get access url failed"}` |
| `openapi/wiki/v1/check_repeated_names` | `code 0` |
| `openapi/wiki/v1/create_media` (image, `media_type 9`) | `code 0`, returns `media_id` + COS `cos_credential` (token, temp secret id/key, start/expired, bucket, region, cos_key) |
| COS PUT (`cos-upload.cjs`) | `Upload successful (HTTP 200)` |
| `openapi/wiki/v1/add_knowledge` (`media_type 9`, `file_info`) | `code 0`; the image then appears in `get_knowledge_list` |

So the working image-upload path is the **knowledge-base file upload gate** (`create_media` → signed
COS PUT → `add_knowledge`), not the temporary-URL pair. The probe image (`pacgate-upload-probe-20261229.png`,
7,233 B, the bundled quotation logo) was uploaded to the staging KB `ima_kb_syX1dqS4` (技能暂存) and
is still there; there is no delete endpoint in the skill to remove it.

**Wired — `pacgate_agent::ima_upload` (new) + `ima_upload_to_kb` tool (catalogue 15 → 16):**

- `preflight` (transcribed from `preflight-check.cjs`): extension → media_type/content_type, per-type
  size caps (image 30 MB, markdown 10 MB, … default 200 MB, hard read cap 50 MB), PNG/JPEG/WebP
  signature must match the extension, videos refused.
- `upload_bytes`: `check_repeated_names` (a repeated name is a `Conflict` error telling the model to
  ask the user; `keep_both=true` appends `_YYYYMMDDHHmmss` — only after the user chooses) →
  `create_media` → COS PUT with the upstream `q-sign-algorithm=sha1` Authorization (signs
  `content-length;host`, the two headers the node script signs) + `x-cos-security-token` → `add_knowledge`
  (`title` = file name verbatim). Any non-zero IMA `code` or a non-2xx COS reply stops before the next
  step; errors never echo the temporary secret key/token or the user's IMA credentials.
- `cos_authorization` is pinned to a vector produced by running the upstream `cos-upload.cjs`
  `buildAuthorization` under node (`…&q-signature=9610736f…`); COS host derivation is pinned too.
- Source bytes: ONLY files inside a bundled read-only skill seed via `skills::read_skill_binary_in`
  (same path guard as `read_skill_file`, 50 MB cap). Matter documents stay behind the egress gate
  (`egress.rs` unchanged: `pending`/`blocked` refused, `sanitized` binaries never served as originals).
- `is_mutating_tool("ima_upload_to_kb") == true`. `ima_api`'s description now points file uploads at
  the new tool. `system_prompt_base.txt` gained the upload guidance; `deer-flow-prompt.py`,
  `README*.md`, `README-client.md` updated.
- Deps: workspace `hmac = "0.12"`, `sha1 = "0.10"` (already in `Cargo.lock` through sqlx/zip), crate
  `hex` — all resolved offline.

**Docs repaired (ima-skill, docs only — hashes re-pinned):** `knowledge-base/GUIDE.md` upload
workflow rewritten to the sandbox-runnable `node /mnt/skills/public/ima-skill/...` form (no
`$SKILL_DIR`/`jq`/`curl`/`mktemp`; file-URL section uses `node -e fetch` into the workspace);
`notes/GUIDE.md` image section uses the absolute `note-images.cjs` path, states data-URL inlining is
the only working note-image path and that `--url` is unavailable with local credentials; `SKILL.md`
and `knowledge-base/references/api.md` carry the same correction. `test-bundled-legal-skills.ps1`
pins updated (`SKILL.md 2feff43e…`, `knowledge-base/GUIDE.md 454e14ff…`,
`knowledge-base/references/api.md 9dad9e71…`, `notes/GUIDE.md e47f1db7…`); gate 3/3 PASS.

**Redistribution (Q6) closed:** operator decision recorded in
`deploy/client-bundle/deer-flow-skills/THIRD-PARTY-NOTICES.md` (shipped with the bundle; outside
`ima-skill/` so the pinned manifest is untouched), `PROVENANCE.md`, `plans/043` Q6, spec §6, decision
record. Not legal advice; revisit if Tencent publishes terms for the skill package.

## Not in this change / follow-ups

- **Branded 百宸 DOCX/HTML from the Rust lane** — `pacgate-docx`'s builder cannot reproduce the
  v1.1.0 layout (header/footer template, logo, HTML pair); the branded deliverable stays in the
  deer-flow lane. This lane reads the skills and generates plain structured DOCX.
- **Matter-document upload to IMA** — deliberately refused: images uploaded by users are `pending`
  and the egress gate does not admit their original bytes; relaxing that is a separate policy
  decision, not a convenience.
- **Release** — the change reaches clients only with the next tag (0.3.30) and the published-stack
  gates (`scripts/test-multistep-workflow.ps1`, `scripts/test-document-generation-e2e.ps1`).
