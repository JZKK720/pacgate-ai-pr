# Decision and stage record: bundled legal skills + IMA across the legal-journey lanes (2026-12-29)

**Status:** adopted; rounds 1-2 implemented and validated; round 3 (Rust lane wiring) implemented and
released; round 4 (cleanup, native IMA knowledge-base upload, Q6 redistribution closed) implemented and
released; **v0.3.30** tagged from `788b6b3`, built and published (run 52429195835), live stack converged
and post-publish gates green (§5b).
**Scope:** `deploy/client-bundle/` (installer, patches, skills, README), `pacgate-ai/crates/pacgate-agent`,
`pacgate-ai/crates/pacgate-api`, `scripts/` gates, `docs/LOCAL-FIRST-LEGAL-AI-STACK-REFERENCE.*`,
`plans/043-bundle-default-legal-skills-and-ima.md`, `plans/044-wire-skills-and-ima-into-rust-lane.md`.
**Supersedes nothing.** Extends `plans/043-bundle-default-legal-skills-and-ima.md` and `plans/044-wire-skills-and-ima-into-rust-lane.md`.

> Written because the agent's `store_memory` tool was unavailable in this session ("no Copilot token is
> available yet"); this file is the repo-resident memory of the stage. If a Copilot memory is later stored,
> it should point here.

## 1. The field complaint this round closes (2026-12-27/28, AIPC #1 and #2 on `v0.3.28`)

1. Full-stack versions were not equal (`laya` drifted; `compose.prod` vs `compose.bundle` pins).
2. 百宸 v1.1.0 skills and branding were not reachable on the client machines (SkillScan blocked the
   `.skill` uploads; text-only `skill_manage` writes dropped binary assets; old same-name custom copies
   shadowed new seeds).
3. IMA API / `ima-skill` was not reachable: "缺失要件" came from the skill docs teaching an `ima_api`
   shell helper / `$SKILL_DIR` / `jq` / `curl` / `/tmp` that the deer-flow sandbox rejects or lacks.

## 2. Root causes fixed (rounds 1-2, uncommitted on top of `4cbe82d` = `v0.3.29`)

| # | Defect | Fix (file) |
|---|---|---|
| R1 | `install.ps1` dirty-guard regression: bare `git status --porcelain` counts untracked files (`upgrade-snapshot-*`), so `-Update` skipped the repo refresh on the second run and kept old bind-mounted code. Present since `f6b5b2f` (v0.3.26). | `deploy/client-bundle/install.ps1`: `$dirty = @(git status --porcelain --untracked-files=no)` (one line). `.gitignore` now ignores `/upgrade-snapshot-*/`. `scripts/preflight-release-tag.ps1` step 10 pins the flag. |
| R2 | Context-pressure hint `<context-pressure>97% of the fold budget used …` showed in the user-visible chat and duplicated on every model call. | `deploy/client-bundle/patches/deer-flow-summarization-recovery.py`: `_pacgate_hint_result` sets `additional_kwargs={"hide_from_ui": True}` and replaces the previous `pacgate_context_hint` message (`RemoveMessage`). Tests R12c-R12e in `scripts/test_summarization_recovery.py`. |
| R3 | Stack coherence gate skipped `laya` (pin written `${LAYA_IMAGE:-ghcr.io/…:0.3.29}` was not resolved). | `scripts/test-stack-version-coherence.ps1`: resolves `${VAR:-default}` pins → 7 release services, 20 assertions. |
| R4 | Stale client README "Pull every 0.3.27 image" and no mention of the bundled skills. | `README.md`, `README-ZH.md` bilingual bullet; "What a client must do" → 0.3.29. |
| R5 | IMA docs taught an undefined `ima_api` shell helper; sandbox has no `jq`/`curl`; `$SKILL_DIR`/`~`/`/tmp` rejected. Quotation looped on "tool safety limit". | `deer-flow-skills/ima-skill/{SKILL.md,notes/GUIDE.md,knowledge-base/GUIDE.md}` rewritten to `node /mnt/skills/public/ima-skill/ima_api.cjs <apiPath> '<jsonBody>' '{}'` + sandbox contract; hashes re-pinned in `scripts/test-bundled-legal-skills.ps1` (3 passed: 21/21, 10/10, 21/21), `PROVENANCE.md` item 5. |
| R6 | Prompt had no Chinese skill aliases, no routing precedence, no IMA endpoint guidance, no honest-reporting rule. | `deploy/client-bundle/patches/deer-flow-prompt.py`: "百宸 (Baichen / Pacgate) legal skills" block — `百宸报价技能`→`pacgate-legal-quotation`, `百宸文档格式`→`baichen-legal-docx`, `IMA/知识库/笔记`→`ima-skill`; absolute-path script invocation; DOCX+HTML pair; "report every error/retry honestly"; IMA ≠ `pacgate_kb_search`; test-prompt gates 10/0, 9/9, 7/0; memory-prompt-stability pass; summarization-treadmill 6/6 (floor 14,728 tok vs trigger 36,000). |
| R7 | Mutation harness clobbered tracked files with a stale `.git/mutation-guard-backup` (it had overwritten `install.ps1` with the pre-fix copy). | `scripts/lib/mutation-harness.ps1`: `Test-MutationBackupStale`, `journal.json` with sha256 of the mutated bytes, restore only when disk matches the recorded mutation or the pristine HEAD; legacy backup without journal refuses; empty backup dir discarded. New gate `scripts/test-mutation-harness-recovery.ps1` (7/0; old harness was 3/4 against it), registered in `scripts/run-all-checks.ps1`. |
| R8 | Legal-journey gate checked skills were *listed*, not *callable*. | `scripts/test-legal-journey.ps1` step 8b callability probe through the real `LocalSandboxProvider` (`HOME=/root`): quotation → DOCX+HTML, baichen → DOCX, IMA `search_knowledge_base` → `code 0` (skips if creds absent). Gate: 29 assertions (was 26). |

**Repo hygiene (round 2):** removed `pacgate-ai/target` (18.3 GB), `.mypy_cache`, `.pytest_cache`, stray
`__pycache__`, `docker builder prune -f` (5.36 GB → 0): ~16.6 GB freed. `pacgate-ai/target` is recreated
by `cargo check`/`cargo test`; remove it again before hand-off (it is gitignored).

## 3. Answers recorded (round 2)

- **"IMA redistribution" open item (Q6)** — the upstream IMA package (`ima-skills-1.1.10.zip`, Tencent,
  `app-dl.ima.qq.com`) ships **no LICENSE/NOTICE**. Who decides: the **client (百宸)** must confirm
  redistribution of the repacked IMA skill inside the bundle beyond its own on-prem install. It is
  **not a blocker for internal/client-owned deployments** (plan 043 §Q6, spec §6). **Closed in round 4**
  (§5): operator decision recorded in `THIRD-PARTY-NOTICES.md`.
- **"v1.1.0 payload"** — the 百宸 client archives `baichen-legal-docx.skill` (sha256 `1d01787a…`) and
  `pacgate-legal-quotation.skill` (sha256 `17934cae…`), 21 files each + `verify_installed.py` +
  `完整目录/`, vendored byte-identical under `deploy/client-bundle/deer-flow-skills/`.

## 4. Round 3 — the Rust legal-journey lane gap (plan 044)

**Finding:** `pacgate-api`'s in-process agent loop (`/api/chat`, `/api/chat/stream`,
`/api/workflows/:id/execute`) is a second legal-journey lane beside deer-flow. At `v0.3.29` it offered
**11 tools, none for skills or IMA**. `GET /api/skills` worked, so the catalog was reachable, but the
model could neither read a skill nor call IMA. The `pacgate-api` image has no node/python/curl, so
`ima_api.cjs` cannot run there; a native Rust client is the only route.

**Wiring (see plan 044 for detail):** `pacgate_agent::skills` (shared parser + `read_skill_file_in`),
`pacgate_agent::ima` (reqwest port of `ima_api.cjs` 1.1.10, 16-endpoint allowlist, credential files
then env), 4 new tools (`list_skills`, `read_skill`, `read_skill_file`, `ima_api`; catalogue 11 → 15),
`ima_api` classed as mutating, non-zero IMA `code` → tool error, `main.rs` wires
`IMA_CONFIG_DIR` (default `/data/ima`) + `with_skills_dir(config.skills_dir)`,
`system_prompt_base.txt` block, READMEs, reference doc Tables 4/5/7 re-rendered.

**Live proof (scratch `pacgate-server.exe` on throwaway pgvector DB, live `inkling-2-small:cloud`):**
model called `list_skills, read_skill, ima_api` and got `code: 0` + the real KB list; second probe
`read_skill_file, ima_api, read_skill_file` (GUIDE read, PNG refused as binary); log `offered=15`.

## 5. Round 4 (2026-12-29) — cleanup, IMA image upload, redistribution closed

**Cleanup.** Restored the 10 tracked asset deletions from HEAD (`pacgate-ai-assets/.../pacgate-ai-remote*`:
screenshots + handbook PDFs/render.py; no secrets, still on `origin/main`). The untracked client intake
drop (`百宸双技能_含完整资产与固化校验_v1.1.0/` + the 20261226 diagnostic report, 47 files) was moved
out of the repo to `C:\Users\1\github-pr\backups\pacgate-ai-assets-intake-20261229\` — it duplicated the
vendored seeds and `pacgate-seed` would have ingested its 23 `.md` files. `.pytest_cache`/`__pycache__`
removed; `pacgate-ai/target` and `.mypy_cache` absent; `docker builder prune -a` freed 561.5 MB (build
cache 0 B). The single dangling image `57c72fd2a128` (420 MB) is an ancestor of the running
`dockhand-postgres-1`, so it is correctly NOT pruned. Session temp probes removed.

**IMA image upload (MUST) — what actually works.** Live probes with the provisioned `data/ima`
credentials: `openapi/mcp_cloud_agent/{upload_temp_file,get_access_url}` (used only by
`note-images.cjs --url`) answer `code 100001 "session ID is required"` / `code 200001` — they need an
IMA MCP cloud-proxy session and are NOT usable locally. The knowledge-base upload gate works end to
end: `check_repeated_names` → `create_media` (`code 0`, returns temporary COS credential) →
`cos-upload.cjs` PUT (`Upload successful (HTTP 200)`) → `add_knowledge` (`code 0`). Probe image
`pacgate-upload-probe-20261229.png` (7,233 B logo) now sits in the staging KB `ima_kb_syX1dqS4`
(技能暂存) — no delete endpoint exists in the skill to remove it.

- **Rust lane:** new `pacgate_agent::ima_upload` + tool `ima_upload_to_kb` (catalogue 15 → 16, fenced
  as mutating). Input is a bundled skill asset (`skill` + relative `path`), never a matter document
  (egress gate untouched). Refuses a repeated name until the user chooses `keep_both`. COS signature
  pinned to the upstream node script's own output; COS errors/IMA errors never echo secrets.
- **deer-flow lane (docs only):** `ima-skill/knowledge-base/GUIDE.md`, `notes/GUIDE.md`, `SKILL.md`,
  `knowledge-base/references/api.md` repaired (no `$SKILL_DIR`/`jq`/`curl`/`mktemp`; `--url` marked
  unusable; images in notes = data-URL inline, images in KB = upload gate). Hashes re-pinned;
  `PROVENANCE.md` item 6.
- **Redistribution (Q6) — CLOSED** by operator decision: notice in
  `deploy/client-bundle/deer-flow-skills/THIRD-PARTY-NOTICES.md` (upstream URL + sha256, no upstream
  LICENSE/NOTICE, repack changes, network behaviour); plan 043 Q6, spec §6 updated. A decision
  record, not legal advice.

- **Live proof (round 4):** scratch `pacgate-server.exe` (throwaway pgvector DB on 127.0.0.1:15532,
  live Ollama `inkling-2-small:cloud`, real seeds, real `data/ima`). A Chinese `/api/chat` prompt
  asked to upload the quotation logo to KB `ima_kb_syX1dqS4` keeping both on a repeated name;
  `tools_used: ima_api, ima_upload_to_kb` (19 s); the model resolved the KB, called
  `ima_upload_to_kb` and reported `added: true`, title `pacgate-logo_20261229010818.png`, media_type
  9, 7,233 bytes. IMA's own `get_knowledge_list` then showed `pacgate-logo_20261229010818.png [9]`
  in the staging KB. The model also honestly noted the tool cannot set a custom title (title =
  file name, per the skill contract). Scratch DB/container/volumes/temp files and `pacgate-ai/target`
  were removed afterwards.
- **Gates re-run (round 4):** `cargo test -p pacgate-agent --lib` 79 passed (was 69; +10: 6 in
  `ima_upload`, 4 in `skills`/`lib`); `cargo test -p pacgate-api --lib` 184 passed;
  `scripts/test-rust-workspace.ps1` PASS; clippy on touched crates clean (no notes on
  `ima_upload.rs`/`ima.rs`/`skills.rs`); `test-bundled-legal-skills.ps1` 3/3;
  `test-bundled-skill-scan.ps1` 10 skills / 9 waivers live, exit 0; `test-legal-ai-reference-freshness.ps1`
  6 checks PASS; `audit-doc-freshness.ps1 -SkipRemote` exit 0; `test-skills-and-templates.ps1` 14;
  `test-skill-evolution.ps1` 20; 4 prompt gates pass; `check-installer-syntax.ps1` clean;
  `check-credential-state.ps1` clean. `preflight-release-tag.ps1` fails only on the expected
  uncommitted work and the pre-existing `v0.3.29` tag.

## 5b. Release cut (2026-12-29) — v0.3.30 shipped from this box

Both remaining open items are closed:

- **Fork PRs #11/#12/#13** were already CLOSED on `origin` (2026-12-28, by JZKK720, each with a
  supersession comment pointing at the port on `main` / `0.3.29`); `origin` has zero open PRs. Only
  the mirror repo `pacgate-ai/pacgate-ai-pr` still has its own open PR #2 (unrelated numbering).
- **Release cut** under [2026-12-12-origin-owns-release-authority.md](2026-12-12-origin-owns-release-authority.md):
  - `31d2af9 fix(legal-journey): …` — rounds 1–4 committed (41 files).
  - `788b6b3 chore(release): 0.3.30` — `bump-release-version.ps1 -To 0.3.30 -ReleaseDate 2026-12-29`
    (111 edits; Cargo.toml/lock, compose.prod/bundle, qm compose, READMEs, client bundle README, 5
    deploy docs). AIPC handbooks re-rendered via `render_handbooks.py --name aipc`, DEPLOYMENT-GUIDE
    via `safe_markdown_to_pdf.py`; client-delivery copies synced; README "Pull every 0.3.30" and
    "Rust agent lane (since 0.3.30)" wording fixed.
  - `main` pushed; annotated tag `v0.3.30` on `788b6b3` pushed. Workflow run **52429195835**
    (`build-ghcr.yml`, event push, tag `v0.3.30`) → **success**; all 8 images PUBLIC
    (`check-ghcr-anon.py 0.3.30 …` → ALL PUBLIC); `:latest` moved with the tag.
  - `test-release-provenance.ps1 -Version 0.3.30` → **PASSED**: all 8 images share revision
    `788b6b368b38`, tag annotated, tag peels to the built commit, nothing image-affecting changed.
  - Live stack converged: `install.ps1 -Update` → exit 0 (7 services + qm sandbox on 0.3.30);
    `test-stack-version-coherence.ps1` → 20 passed.
  - Post-publish validation on 0.3.30: `test-multistep-workflow.ps1` **11 passed**;
    `test-document-generation-e2e.ps1` **19 passed, 0 failed**; failure-rate soak `-FailureRateRuns 8`
    **8/8 DELIVERED, 20 passed**; `test-legal-journey.ps1` **29 assertions passed, all lanes** (incl.
    skills callability + IMA `search_knowledge_base code 0`); `audit-doc-freshness.ps1` full run exit
    0 (0.3.30 references resolve).

## 6. What this does NOT decide

- Whether a further release ships later work — the normal release process decides
  (`bump-release-version.ps1`, tag, `build-ghcr.yml`, then the published-stack gates).
- Whether the Rust lane should ever run the 百宸 officecli scripts (it cannot today: no python/officecli
  in the image; `pacgate-docx` cannot reproduce the v1.1.0 layout).
- Whether matter-document originals may ever leave for IMA — deliberately refused today (egress gate).
- Whether Tencent later publishes terms for the IMA skill package — revisit `THIRD-PARTY-NOTICES.md` if so.

## 6. Evidence

- Working tree: `pacgate-ai/crates/pacgate-agent/src/{lib.rs,skills.rs,ima.rs,system_prompt_base.txt}`,
  `pacgate-ai/crates/pacgate-api/src/{main.rs,skills.rs}`, `scripts/test-legal-journey.ps1`,
  `scripts/test-mutation-harness-recovery.ps1`, `scripts/lib/mutation-harness.ps1`,
  `scripts/test-legal-ai-reference-freshness.ps1`, `scripts/legal_ai_reference_content.py`,
  `deploy/client-bundle/{install.ps1,README-client.md,patches/*,deer-flow-skills/ima-skill/*}`.
- Tests run 2026-12-29: `cargo test -p pacgate-agent` 69 passed · `cargo test -p pacgate-api --lib`
  183 passed · `scripts/test-rust-workspace.ps1` PASS · `scripts/test-legal-ai-reference-freshness.ps1`
  6 checks PASS · `scripts/audit-doc-freshness.ps1 -SkipRemote` exit 0.
- PyMuPDF (`fitz`) installed into the repo `.venv` (gitignored) for the PDF readback; no tracked
  dependency manifest lists it.
