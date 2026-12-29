# Plan 043: Bundle-default legal skills (百宸双技能 v1.1.0) + IMA skill, and DeerFlow skill-install audit remediation

**Status:** IMPLEMENTED (2026-12-28, released in v0.3.29) — reviewed and accepted 2026-12-27; the Rust-lane follow-up is `plans/044-wire-skills-and-ima-into-rust-lane.md`
**Written against:** `main` @ `36c127a` (`v0.3.27`)
**Inputs:** client request 2026-12-27 + `DeerFlow技能安装与持久性诊断报告_技术管理人员版_20261226.md` + `pacgate-ai/pacgate-ai-assets/pacgate-ai/assets/assets/百宸双技能_含完整资产与固化校验_v1.1.0/` + `https://app-dl.ima.qq.com/skills/ima-skills-1.1.10.zip`
**Effort:** M–L (content vendoring + gates + docs; small installer change if IMA credential mount is approved)
**Risk:** MEDIUM — touches the document-generation path (`baichen-legal-docx`, `pacgate-legal-quotation` become default seeds) and adds a third-party cloud connector (`ima-skill`)

---

## 1. What was measured live (2026-12-27, dev box, `deer-flow` container, 0.3.27 / deer-flow 2.2.0 base)

Every claim below was reproduced against the running container or the vendored archives, not inferred.

| # | Fact | Evidence |
|---|---|---|
| V1 | The 百宸 v1.1.0 bundle in the repo is the release the diagnosis report appendix A compares to: `baichen-legal-docx.skill` SHA-256 = `1d01787ac653816af4658be283ef07c4918866d95fbdc5c61c387ab3d10b2ef9` (matches the report's candidate `1d9bd2f869f3e8d0`); `pacgate-legal-quotation.skill` SHA-256 = `17934cae2999a8a8007151cc2d737f24a8d78411acce89f42bb67c85eb60e706`. | `Get-FileHash` on both files |
| V2 | The bundle self-verifier passes: `baichen-legal-docx 21/21`, `pacgate-legal-quotation 21/21` byte-identical against `完整目录/`. Both zips have a single top-level dir (21 entries each). PNG magic = `89 50 4E 47`, DOCX magic = `PK\x03\x04`. | `python -B verify_installed.py 完整目录` exit 0 |
| V3 | The report's client-side state does NOT match this release: quotation was labelled v1.0.1 (this is v1.1.0), `pacgate-logo.png` was 4 bytes `test` (this is a 7,233-byte PNG), docx had 2 package-external files (`legal-opinion-template.docx`, `requirements.txt`) that are in neither zip. So the client was running a different/partial copy, not v1.1.0. | report appendix A vs V1/V2 |
| V4 | **Seeded public skills are mounted read-only and bypass the installer scanner.** `./deer-flow-skills:/app/backend/.deer-flow/skills/public:ro` (compose.prod.yaml:490, compose.bundle.yaml:373). Live: `touch` on the mount → `Read-only file system`. Live skills root: `public/` has 7 seeds; `skills_view/public/` mirrors them byte-exact (`deliverable-docx/SKILL.md` sha256 identical in both). | `docker inspect deer-flow`, `docker exec … ls/sha256sum` |
| V5 | **The admin .skill upload/install path is blocked for both 百宸 skills by SkillScan, not by a bug.** Live `enforce_static_scan()` on the vendor trees returns `StaticScanBlockedError`: `python-shell-exec (CRITICAL) at scripts/office_pair.py:12` — `subprocess.run(["officecli", *args], check=True, **kwargs)` trips `_call_shell_may_be_true()` because any `**kwargs` unpacking fails closed (`orchestrator.py:1502-1527`). Also HIGH (non-blocking) `package-nested-archive` for the DOCX assets. | ran live `deerflow.skills.security_static_scanner.enforce_static_scan` on copied trees |
| V6 | **The admin .skill upload/install path is blocked for the upstream IMA zip.** Live `scan_skill_dir()` returns 2 CRITICAL `package-nested-skill-md` (`notes/SKILL.md`, `knowledge-base/SKILL.md` — a dir containing `SKILL.md` is a package boundary and nested ones are forbidden), plus 6 HIGH `secret-env-assignment`. | same live probe on extracted `ima-skills-1.1.10.zip` |
| V7 | **The IMA 1.1.10 SKILL.md fails DeerFlow frontmatter validation** (not loading): `(False, 'Unexpected key(s) in SKILL.md frontmatter: homepage', None)`. Load-time parser accepts it (it ignores unknown keys); install-time / `skill_manage` validator rejects surplus keys against `ALLOWED_FRONTMATTER_PROPERTIES = {name, description, license, allowed-tools, argument-hint, required-secrets, secrets-autonomous, metadata, compatibility, version, author}`. | live `validate_skill_frontmatter_text` + `parse_skill_file` |
| V8 | IMA sub-modules (`notes/SKILL.md`, `knowledge-base/SKILL.md`) have **no frontmatter** and parse as `False` when treated as skills — they are documents, not skills. Root SKILL.md is the only skill. | live `parse_skill_file` |
| V9 | The IMA zip is a macOS-exported archive: `__MACOSX/` 20+ AppleDouble files, `.DS_Store` ×3 (6,148 bytes each), `.history/` 4 old copies (2 `ima_api.cjs`, 2 `meta.json`). All must be stripped before vendoring. | zip listing |
| V10 | IMA runtime: root SKILL.md 16,082 B; `ima_api.cjs` 6,390 B; `meta.json` 237 B (`version 1.1.10`, requires node ≥18); `knowledge-base/` (18,838 B + 27,510 B api.md + 2 scripts); `notes/` (11,535 B + 16,154 B api.md + 1 script). Total ~123 KB (126,141 B) after stripping mac metadata/history. Live container has `node v22.23.4`, `python3 3.12.16`, `officecli 1.0.165`. | zip listing + `docker exec … --version` |
| V11 | IMA network/credentials: all API calls POST to `https://ima.qq.com` with headers `ima-openapi-clientid` / `ima-openapi-apikey`; `ima_api.cjs` reads env `IMA_OPENAPI_CLIENTID`/`IMA_OPENAPI_APIKEY` **or files** `~/.config/ima/client_id` and `~/.config/ima/api_key`. It also POSTs `openapi/check_skill_update` at most once/day and writes `~/.config/ima/last_update_check`. File upload uses short-lived COS credentials against `*.myqcloud.com` (`knowledge-base/scripts/cos-upload.cjs`). | read `ima_api.cjs`, `SKILL.md`, `cos-upload.cjs` |
| V12 | **DeerFlow's bash subprocess scrubber strips env vars matching `*KEY*/*SECRET*/*TOKEN*/*PASS*/*CREDENTIAL*/*DSN*`** (`sandbox/env_policy.py`). `IMA_OPENAPI_APIKEY` contains `KEY` → scrubbed; `IMA_OPENAPI_CLIENTID` survives. `HOME=/root` in the live container and `/root` is writable. So the **file route `~/.config/ima/{client_id,api_key}` is the only credential route that works inside the bundled sandbox** unless the credential is declared in `required-secrets` and injected via `config.context.secrets` (the UI does not send that today). | live env + code read |
| V13 | IMA's root `SKILL.md` embeds a Claude-Code-style dynamic credential probe line `` !`test -f ~/.config/ima/client_id ...` ``; DeerFlow does not execute `!` blocks — it would render literally. Must be rewritten during repack. | read `SKILL.md:86` |
| V14 | The live dev-box deer-flow container has **no outbound DNS/egress** (`urlopen https://ima.qq.com` → `No address associated with hostname`, same for baidu). So IMA cannot be exercised live here; it needs a client box or dev box with egress (the client's AIPC likely has WAN; confirm). | live python probe |
| V15 | `review_skill_package`'s error is a **path-root mismatch, not a broken permission**. Guard = caller's `users/<id>` + configured skills root. From the gateway's real cwd `/app/backend` (`base_dir=/app/backend/.deer-flow`, `skills_root=/app/backend/.deer-flow/skills`), host path `/app/backend/.deer-flow/skills/public/deliverable-docx` is **ALLOWED**; `/mnt/skills/public/...` (virtual sandbox path) is **rejected by design**; thread `user-data/...` paths are outside both roots and rejected. `skill://public/deliverable-docx` resolves through `InstalledSkillReader` and returns a snapshot (verified). | live probe from cwd `/app/backend` + `_snapshot_for_target("skill://public/deliverable-docx")` |
| V16 | Skill discovery/loading: `load_skills()` walks `public`, then `custom`, then `integrations`, then `legacy`; later categories overwrite same-name entries (`skills_by_name[skill.name] = skill`). **Therefore any old custom/user copy of `baichen-legal-docx`, `pacgate-legal-quotation`, or `ima-skill` shadows a new bundled seed.** Per-user custom root is `users/<id>/skills/custom/<name>/`; global legacy is `skills/custom/<name>/`. Live dev box has `users/af4ef…/skills_view/custom` empty and no `users/af4ef…/skills/` dir. | live `skill_storage.py`/`user_scoped_skill_storage.py` read + tree listing |
| V17 | `skill_manage` `write_file` writes **text only** (`write_text(content, encoding="utf-8")`); it cannot round-trip DOCX/PNG bytes. That is the mechanism that explains "logo 4 bytes `test`" and the missing templates in the report: `skill_manage`/copy-paste import cannot carry binary assets. | live `skill_manage_tool.py:170` |
| V18 | Existing static gates that will see the new seeds: `scripts/test-skill-evolution.ps1` E4 already handles block-scalar `description:`; **`scripts/test-skills-and-templates.ps1` K5 does not** — its `^description:\s*\S.{39,}` regex fails on IMA's `description: \|` block scalar. | code read |
| V19 | Standing rule for `deploy/client-bundle/deer-flow-skills/` (decision record `docs/superpowers/plans/2026-10-31-third-party-skill-adoption.md`): no network dependency at runtime, no executable support files, frontmatter inside `ALLOWED_FRONTMATTER_PROPERTIES`, authored/reviewed in-repo; plus "if bundle seeds are ever sourced from outside this repository, add an install-time scan step to `package-bundle.ps1` first" (because the runtime scanner has no hook on the read-only seed load path). | decision record |
| V20 | `git core.autocrlf=true` on this box; `.gitattributes` pins LF only for `deploy/client-bundle/patches/**`, `pacgate-adapters/**`, `memory-prompts/**`, qm sandbox — **not** `deer-flow-skills/**`. Text files inside the 百宸 v1.1.0 bundle are LF today. Without a rule, a fresh Windows clone will checkout CRLF and `package-bundle.ps1` will ship CRLF bytes → byte-hash drift vs the pinned 21/21 manifest. | `git config`, `.gitattributes`, eol scan |
| V21 | 百宸 SKILL.md says "AIPC01 使用 OfficeCLI 1.0.165"; live container is exactly `1.0.165`. `pacgate_review.py` uses `hashlib.file_digest` (Python ≥3.11; live 3.12 ✓). Vendor scripts use only stdlib + `officecli` subprocess. | read + live versions |
| V22 | `local sandbox` bash resolves `/mnt/skills/...` through PathMapping (`LocalSandbox._resolve_paths_in_command`), while `validate_local_bash_command_paths` explicitly allows `/mnt/skills` paths. `/mnt/skills` does not exist as a real container path (it is a virtual mapping). **Not yet executed**: running a vendor generator from `/mnt/skills/public/<skill>/scripts/...` inside a real thread — must be proven in implementation (step 5). | code read + live `ls /mnt/skills` → absent |

---

## 2. Deep-dive on the diagnosis report: what actually went wrong, and what we should change

The report's own conclusion ("当前材料尚不能定位故障发生在哪一层") can now be closed with the measurements above.

### 2.1 Root-cause reconstruction

1. **Why the package was partial and the logo was `test`.**
   The platform has exactly two custom-skill write paths: the `.skill` archive installer (`POST /api/skills/install/upload` → `ainstall_skill_from_archive`) and the agent/UI text writer (`skill_manage` `write_file` / gateway `PUT /api/skills/custom/{name}` → `write_text(..., "utf-8")`). The archive installer runs static SkillScan first. For 百宸 v1.1.0 it **blocks** (`python-shell-exec` CRITICAL at `scripts/office_pair.py:12` — `**kwargs` fail-closed, V5). So an operator trying the clean path gets HTTP 400 and falls back to the text path, which (a) cannot carry DOCX/PNG bytes (V17), and (b) explains: 5 same-name-but-different text files, 12 missing files (binary templates, sample JSON? no — JSON is text, but the partial copy only carried a subset), `logo.png` = 4-byte `test`, plus 2 package-external files from an older build. That is a **text-only import artifact**, exactly the failure shape the bundle's own 使用说明 warns about ("若该接口只支持文本，改用支持完整二进制附件的安装入口").
2. **Why `ima-skill` was a lone 5,268-byte `SKILL.md`.**
   The upstream 1.1.10 root SKILL.md is 16,082 bytes and the zip is 62 KB with modules and scripts. The client's copy is a different, much smaller file — an older/partial release, not 1.1.10. And 1.1.10 itself would be blocked by SkillScan (`package-nested-skill-md` CRITICAL, V6), for the same reason: nested `SKILL.md` files are not allowed in DeerFlow packages.
3. **Why `review_skill_package` refused the paths.**
   Not a bug to "fix by relaxing permissions". It refuses virtual `/mnt/skills/...` and thread `user-data/...` paths by design; the correct target is `skill://public/<name>` (or `skill://custom/<name>`), or the real host path under the skills root from the gateway cwd (V15). The client report asked not to loosen the permission to pass review — agreed; the answer is "use the skill:// form".
4. **Why "same entry version, different executing files".**
   The skills view (`skills_view/`) and the mounted skills root (`skills/`) are two layers. Installed custom copies live at `users/<id>/skills/custom/<name>` and are projected to `users/<id>/skills_view/custom/`. Public seeds are mounted read-only at `skills/public` and projected to `skills_view/public`. There is no version marker on disk other than file content; a partial custom copy with the same `name:` frontmatter **overrides the seed** in `load_skills()` (V16). So the remediation must both (a) ship a clean default seed, and (b) quarantine old same-name custom copies on upgrade.

### 2.2 What we improve because of this audit (concrete, in scope of this plan)

| Improvement | Where | Why |
|---|---|---|
| Ship the three skills as **read-only public seeds** (`deer-flow-skills/`), not via the upload path | `deploy/client-bundle/deer-flow-skills/` | Only route that guarantees byte-exact binary assets and survives restarts/upgrades; installer scan has no hook on the seed path (V4, V19) |
| Add a **byte-pinning gate** for vendored seeds (compare every file to the pinned `.skill` zips / repack manifest) | new `scripts/test-bundled-legal-skills.ps1` | Catches CRLF drift (V20), partial copies, package-external files before release |
| Add an **install-time static scan gate with explicit waivers** | `scripts/package-bundle.ps1` + gate script | Decision record requires it for outside-sourced seeds; the waivers make the two known CRITICAL findings (python-shell-exec via `**kwargs`; nested archive HIGH) deliberate and reviewable, and fail on anything new |
| **Quarantine old same-name custom copies on update** | `deploy/client-bundle/install.ps1` (update path) or a new helper script | Otherwise the client's broken copies shadow the new seeds forever (V16) |
| Fix `review_skill_package` usage guidance in the diagnosis answer | reply / ops runbook | The error is path-form misuse; give the exact `skill://public/<name>` form |
| Fix K5 gate description parser for block scalars | `scripts/test-skills-and-templates.ps1` | Otherwise shipping IMA (with `description: \|`) fails the gate for the wrong reason (V18) |
| Extend `test-skill-evolution.ps1` E4/E5 with an **allowed-frontmatter-keys** check | `scripts/test-skill-evolution.ps1` | Catches `homepage`-style keys that pass load-time parser but fail install-time validator (V7) |
| Update the manual/skill lists and the legal-journey acceptance | `deploy/USER-MANUAL{,-ZH}.md`, `docs/PACGATE-LAW-STAFF-HANDBOOK{,-ZH}.md`, `scripts/test-legal-journey.ps1` or new gate | "defaults" must be documented and verified, not just copied |

---

## 3. Workstreams and exact file changes

### WS-A — Vendor 百宸双技能 v1.1.0 as default seeds (byte-identical)

Target tree:

```
deploy/client-bundle/deer-flow-skills/
  baichen-legal-docx/        (21 files, byte-identical to baichen-legal-docx.skill)
  pacgate-legal-quotation/   (21 files, byte-identical to pacgate-legal-quotation.skill)
```

Steps:

1. Copy `完整目录/baichen-legal-docx/*` and `完整目录/pacgate-legal-quotation/*` from `pacgate-ai/pacgate-ai-assets/pacgate-ai/assets/assets/百宸双技能_含完整资产与固化校验_v1.1.0/` into `deploy/client-bundle/deer-flow-skills/`.
2. Add `.gitattributes` rules **before** committing:
   ```
   deploy/client-bundle/deer-flow-skills/baichen-legal-docx/**   text eol=lf
   deploy/client-bundle/deer-flow-skills/pacgate-legal-quotation/** text eol=lf
   ```
   (`*.docx binary` and `*.png binary` already exist globally; verify no CRLF after a fresh checkout with `git config core.autocrlf true` and a temp clone.)
3. Do **not** edit vendor scripts/templates/SKILL.md in this pass. That keeps `verify_installed.py` 21/21 green and matches the signed-off legal content. (See Decision Q1 for the alternative.)
4. Confirm package-bundle picks the files up automatically (it includes `deer-flow-skills` by git-tracked files, V19); no allowlist edit needed.
5. Add the new gate `scripts/test-bundled-legal-skills.ps1`:
   - pin `baichen-legal-docx` = `1d01787a…`, `pacgate-legal-quotation` = `17934cae…` (full hashes in the script header);
   - for each vendored seed: compare every file byte-for-byte against the pinned package (embed the expected per-file manifest, or read the `.skill` from the assets drop if present — prefer embedding a sha256 manifest so CI needs no large asset);
   - fail on missing/extra/changed file, nested `SKILL.md`, hidden files, CRLF in text assets, or symlinks;
   - assert frontmatter `name` == dir and keys ⊆ allowed set.
6. Register the gate in `scripts/run-all-checks.ps1` (near the skill gates at ~L1361/1384) and keep the mutation checks conventions.

### WS-B — Repack upstream IMA 1.1.10 into a DeerFlow-loadable seed

Source: `https://app-dl.ima.qq.com/skills/ima-skills-1.1.10.zip`, 62,183 bytes, SHA-256 `7E0D07CAE0F98145DC5147E84B77BCC557E2FC4B256B08907922637952C20A7B`.

Repack rules (documented, reproducible script `scripts/repack-ima-skill.ps1` or checked-in diff):

1. Drop `__MACOSX/`, all `.DS_Store`, and `.history/`.
2. Rename nested module docs so they are **supporting docs, not skills**:
   - `notes/SKILL.md` → `notes/GUIDE.md`
   - `knowledge-base/SKILL.md` → `knowledge-base/GUIDE.md`
   - rewrite every reference in root `SKILL.md` and in both module docs (`notes/SKILL.md` → `notes/GUIDE.md`, etc.). Also keep "root SKILL.md" references in module docs pointing to the root skill file (that is correct).
3. Root `SKILL.md` frontmatter: keep only `name`, `description`, `metadata`; drop `homepage:` (V7). Keep `description` (block scalar is fine for E4, and we will fix K5 to accept it — or flatten to one line; prefer fixing the gate). Optionally add `version: "1.1.10"` (allowed) as a visible provenance marker.
4. Rewrite the Claude-Code dynamic credential probe line (V13) into a plain textual instruction:
   `运行前先确认已配置 IMA 凭证（~/.config/ima/client_id 与 api_key 文件，或 IMA_OPENAPI_CLIENTID / IMA_OPENAPI_APIKEY 环境变量；DeerFlow 沙箱子进程会剥离含 KEY/SECRET 的环境变量，因此请使用文件方式）。`
   Keep the rest of the original instructions verbatim (credential setup, module decision table, UTF-8 rules, PowerShell 5.1 section).
5. Path references: verify every relative path used by module docs (`notes/scripts/note-images.cjs`, `knowledge-base/scripts/preflight-check.cjs`, `ima_api.cjs`, `meta.json`) resolves from the skill root; fix only if a doc assumed CWD = module dir.
6. Vendor as `deploy/client-bundle/deer-flow-skills/ima-skill/` and pin with a generated manifest (file → sha256) plus the upstream zip hash in a `PROVENANCE.md` (source URL, date, upstream hash, repack changes list). Mark `.gitattributes` LF for `ima-skill/**`.
7. Confirm static scan result after repack is **non-blocking** (expected HIGH only: `secret-env-assignment` on doc examples and `ima_api.cjs`; `python-subprocess`/node code does not hit Python rules; no nested SKILL.md). Add the expected finding list to the waiver manifest (WS-A step 5) so a new CRITICAL fails the gate.
8. Credentials on a client box (if Q4 approved): compose already sets `HOME=/root`; add a persistent bind mount for the deer-flow service in `compose.prod.yaml` and `compose.bundle.yaml`:
   `- ./data/ima:/root/.config/ima:ro`? — must be **rw** (last_update_check is written there). Use `deploy/client-bundle/data/ima/` gitignored, created by installer with `chmod 700` guidance; add a helper `scripts/set-ima-credentials.ps1` (interactive, never logs/echoes the key, writes `client_id`/`api_key` files under `data/ima`). Do **not** put IMA keys in `.env` — the bash scrubber would hide them from the skill anyway (V12).
9. Egress: IMA requires `ima.qq.com` (+ `*.myqcloud.com` for file upload). The live dev box has none; a client box must be confirmed. Document the failure mode (`code: -100` / network error) and that no client data should be sent unless the firm authorizes IMA as a knowledge destination (already recorded as row 6 in `百宸AI系统资源接入清单` and referenced in `pacgate-review.md`: "所内库或 IMA 仅在实际授权且可用时辅助，禁止发送原案事实、全文或密钥").

### WS-C — Wiring into the "legal journey" defaults and gates

1. `scripts/test-skill-evolution.ps1`
   - E4: keep. Add E7: every seed's frontmatter keys ⊆ `{name, description, license, allowed-tools, argument-hint, required-secrets, secrets-autonomous, metadata, compatibility, version, author}` (list mirrors the live constant; comment the source).
   - E6 live advisory: expect 10 skills.
2. `scripts/test-skills-and-templates.ps1`
   - Fix the description regex (`(?m)^description:\s*\S.{39,}`) to apply the same block-scalar handling as E4 (extract to a shared helper or inline copy).
   - K5d/K5e assertions that assume certain files remain valid (they check `deliverable-docx/SKILL.md` only — unaffected).
3. `scripts/test-legal-journey.ps1` (live acceptance)
   - Add a read-only preflight step: `GET /api/skills` (or the live loader) must expose the 10 default names including the three new ones, and the three must be `public` category + enabled. Must fail loudly if missing, consistent with the script's "CANNOT-CHECK is not a PASS" style.
4. Docs (`docs/` is the primary presentation surface per repo guidelines; bilingual parity mandatory):
   - `deploy/USER-MANUAL.md` + `deploy/USER-MANUAL-ZH.md` — "Research skills available" table: add `baichen-legal-docx`, `pacgate-legal-quotation`, `ima-skill` (with a short note: IMA needs credentials + internet; nothing leaves the box otherwise). Fix the pre-existing count wording ("six seed skills" while the table lists 7).
   - `docs/PACGATE-LAW-STAFF-HANDBOOK.md` + `docs/PACGATE-LAW-STAFF-HANDBOOK-ZH.md` if they enumerate skills (grep showed none — verify during implementation).
   - `deploy/client-bundle/README-client.md` — short "Default skills" section with the same list and the IMA credential/egress note.
   - `docs/superpowers/specs/` or `docs/` decision note recording: seeds are vendored byte-identical; SkillScan waivers; IMA third-party provenance; IMA disabled/enabled stance.
5. `scripts/package-bundle.ps1`
   - Add preflight scan step over `deer-flow-skills/**` implementing the static rules (or invoking the live scanner when the stack image is available) with the pinned waiver list; fail on new CRITICAL. Keep it stdlib/PowerShell-friendly (the repo runs Windows PowerShell 5.1 on AIPCs — no YAML module).
6. `deploy/client-bundle/install.ps1`
   - On `-Update` / fresh install: after the compose files are in place, run a **quarantine** step for same-name custom copies found under `./data/deer-flow/skills/custom/<name>` and `./data/deer-flow/users/*/skills/custom/<name>` for the three names: move to `./data/deer-flow/_quarantine_skills_<timestamp>/<...>` (never delete), log the action, and print the restore path. Only for the three names. This directly fixes the client's shadowing state (V16). If Q8 is declined, make it warn-only.
7. `deploy/client-bundle/deer-flow-extensions-config.template.json` (and `install.ps1` render block + tracked `deer-flow-extensions-config.json`)
   - Only if Q2 chooses "disabled by default": add `"skills": {"ima-skill": {"enabled": false}}` to the template and the render/compare will propagate it. Otherwise no change (skills default enabled).
8. `deploy/client-bundle/compose.prod.yaml` + `compose.bundle.yaml`
   - Only if Q4 approves the IMA credential mount: add `- ./data/ima:/root/.config/ima` to the deer-flow service in **both** lanes, and ensure `data/` is gitignored (already: `deploy/client-bundle/data/`).
   - No other compose change is needed: `./deer-flow-skills` is already mounted read-only.
9. Update `plans/README.md` table with row 043 when the plan is accepted (or leave status PROPOSED until approved).

---

## 4. Decisions needed from review before implementation

| # | Question | Recommendation |
|---|---|---|
| Q1 | Ship 百宸 v1.1.0 **byte-identical** (Option A) or patch `office_pair.py` (`**kwargs` → explicit args, `shell=False`) + bump to v1.1.1 and recompute `pacgate.json`/`pacgate_review.py` hashes (Option B)? | **A**: defaults are seeded read-only; installer-upload remains blocked by SkillScan for these two, which is acceptable because the supported path is the bundle seed. Revisit B only if clients need the UI upload path. Patching vendor files changes legal-reviewed artifacts and hash chains (`pacgate.json`, `pacgate_review.py` POLICY, SKILL.md 候选号) — not worth it for defaults. |
| Q2 | IMA default state: enabled (inert until credentials exist) or disabled by default in `extensions_config` until the client enters credentials? | **Enabled** (matches "as defaults"), because it fails closed with a clear message; alternatively disabled-by-default if the client prefers zero discovery noise on machines without IMA. Confirm. |
| Q3 | Does "legal journey defaults" also include the **qm sandbox lane** (`deploy/qm-pacgate/sandbox/skills` for the codex/QM co-work agent), or only the deer-flow research workspace? | Start with **deer-flow only** (that is where the diagnosis report's skills live); port to qm in a follow-up if requested. |
| Q4 | IMA credential storage: approve the persistent bind mount `./data/ima:/root/.config/ima` + installer-created directory + `set-ima-credentials.ps1` helper (never in git/.env)? | **Approve.** It is the only credential path that survives container recreation and the env scrubber. |
| Q5 | Old same-name custom copies on existing client boxes: auto-quarantine on update (move, never delete) vs warn only? | **Auto-quarantine with log + restore path.** Otherwise the new defaults are shadowed and the client keeps running the broken partial copies. |
| Q6 | IMA redistribution: the upstream zip carries no LICENSE/NOTICE file; confirm the client is allowed to redistribute it inside the Pacgate bundle to its own on-prem box. | **CLOSED 2026-12-29 (operator decision, plan 044 round 4):** redistribution inside the Pacgate bundle is accepted as a MUST for the client install; the notice is `deploy/client-bundle/deer-flow-skills/THIRD-PARTY-NOTICES.md` (upstream URL, sha256, absence of upstream licence, repack changes, network behaviour). Recorded in the decision note (spec §6) and the stage record. A decision record, not legal advice; revisit if Tencent publishes terms. |
| Q7 | Keep `ima-skill` module docs as `GUIDE.md` (so 1 skill, 2 docs) vs split into 3 skills (`ima-skill`, `ima-notes`, `ima-knowledge-base`)? | **Keep 1 skill with 2 guide docs** — preserves the upstream routing table and privacy/global rules in one place. |
| Q8 | Do we also expose the two `.skill` archives to admins in the bundle (for a manual reinstall fallback)? | Not needed for defaults; can be mentioned in docs only. |

---

## 5. Validation plan (must all be green before merge)

1. **Unit/gate (static):**
   - `pwsh -File scripts/test-skill-evolution.ps1`
   - `pwsh -File scripts/test-skills-and-templates.ps1`
   - `pwsh -File scripts/test-bundled-legal-skills.ps1` (new)
   - `pwsh -File scripts/check-installer-syntax.ps1` (if installer touched)
2. **Fresh-clone byte proof:** clone to a temp dir with `core.autocrlf=true`, `git checkout`, then run the new gate; the 3 vendored seeds must match their pinned manifests byte-for-byte (catches V20).
3. **Live skill-loading proof (deer-flow container):**
   - Recreate/restart the stack from the new bundle in a **clean temp clone** (repo rule: a fresh clone is the only valid test for install-path changes).
   - Verify `/api/skills` lists 10 skills incl. the three new `public` ones, all enabled.
   - Verify `skills_view/public/<name>/<file>` byte-equals the seed for each new skill (binary check on `pacgate-logo.png` 7,233 B, both DOCX).
   - Verify `skill://public/baichen-legal-docx` and `skill://public/pacgate-legal-quotation` resolve through `review_skill_package` (the exact path form the client failed on).
   - Run `verify_installed.py`-equivalent check against the mounted `/app/backend/.deer-flow/skills/public/{baichen-legal-docx,pacgate-legal-quotation}` → 21/21 each.
4. **Live document-generation proof (P1 per repo rules):**
   - In a real thread, exercise `baichen-legal-docx` (internal-review with `scripts/examples/…` sample; external-matrix) and `pacgate-legal-quotation` (`office_pair.py assets/pacgate-letterhead-base.docx scripts/examples/test-quotation.json 测试报价.docx` + `audit_quotation.py --mode test`). Confirm DOCX + side HTML produced, `officecli validate` passes, logo present in header, page fields present.
   - Run `pwsh -File scripts/test-document-generation-e2e.ps1` against a live stack.
5. **IMA proof (on a box with egress; or documented 未测 on dev box):**
   - With no credentials: skill loads, is discoverable, and a request produces the skill's own "未找到 IMA 凭证" message, not a crash/silent hang.
   - With test credentials in `data/ima`: read-only `search_knowledge_base` (empty query) / list notebooks returns without sending client documents; confirm nothing is written to git or logs.
   - Confirm `ima_api.cjs` runs under node 22 with `HOME=/root` and the mounted files.
6. **Persistence proof:** restart deer-flow container; recreate container; the three skills still load from read-only seeds and IMA credential files survive (if Q4 approved). The user's custom quarantine directory persists in `data/deer-flow`.
7. **Legal journey acceptance:** run the updated `scripts/test-legal-journey.ps1 -RequireAllLanes` where qm/OpenViking are up; note any unreachable lane as SKIP (non-zero), not pass.

---

## 6. Rollback

- Seeds are files under `deploy/client-bundle/deer-flow-skills/<name>/`; removing a directory and recreating the container removes the skill (the projection is regenerated from the mounted seeds).
- `extensions_config` toggle `"skills": {"<name>": {"enabled": false}}` can disable any seed without touching files.
- Quarantine is a move, never a delete — restore by moving the directory back under `users/<id>/skills/custom/<name>`.
- IMA credential mount removal is a one-line compose revert; no data outside `data/ima`.

---

## 7. Out of scope (mention, do not fold in)

- Patching upstream DeerFlow's SkillScan `_call_shell_may_be_true` over-block on `**kwargs` (it is a deliberate fail-closed policy; a fix belongs upstream or in a separate pinned patch decision).
- Changing `review_skill_package` permission roots (the client asked not to relax it).
- Migrating other client-specific skills (e.g. `corporate-legal_13skill` candidates in the assets drop) — separate evaluation.
- Any change to the document-generation budget/recursion cap.
