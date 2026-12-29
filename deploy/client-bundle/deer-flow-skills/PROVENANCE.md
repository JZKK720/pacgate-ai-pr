# Provenance of the bundled default legal skills

The seeds in this directory are the read-only `public` skills every Pacgate
deployment ships (plan 043). `scripts/test-bundled-legal-skills.ps1` pins every
file's sha256; a single changed byte fails the gate.

## 百宸双技能 v1.1.0 (client-supplied release archives)

| Skill | Source archive | Archive sha256 | Files |
| --- | --- | --- | --- |
| `baichen-legal-docx` | `baichen-legal-docx.skill` (v1.1.0) | `1d01787ac653816af4658be283ef07c4918866d95fbdc5c61c387ab3d10b2ef9` | 21/21 |
| `pacgate-legal-quotation` | `pacgate-legal-quotation.skill` (v1.1.0) | `17934cae2999a8a8007151cc2d737f24a8d78411acce89f42bb67c85eb60e706` | 21/21 |

Vendored **byte-identical** to the reviewed archives: the 21 entries of each
`.skill` zip were extracted as-is (neither zip carried macOS metadata,
`.history`, or nested archives to drop). Both pass the bundle's own
`verify_installed.py` (21/21 each) and the live `officecli validate` proof from
the mounted seeds.

## IMA 1.1.10 (upstream package, repacked)

- Source: `https://app-dl.ima.qq.com/skills/ima-skills-1.1.10.zip`
- Upstream zip sha256: `7E0D07CAE0F98145DC5147E84B77BCC557E2FC4B256B08907922637952C20A7B` (62,183 bytes)
- Upstream zip carries **no LICENSE/NOTICE file**. **Q6 closed 2026-12-29**
  (operator decision): the bundle ships the repacked skill on its on-prem
  deployment and redistribution inside the Pacgate bundle is accepted; see
  `THIRD-PARTY-NOTICES.md` for the recorded notice (a decision record, not
  legal advice) and `plans/043` Q6.

Repack for the DeerFlow loader (a seed must have exactly one root `SKILL.md`
and only allow-listed frontmatter keys):

1. Dropped `__MACOSX/`, `.DS_Store`, and `.history/`.
2. Renamed the nested modules so they are supporting docs, not skills:
   `notes/SKILL.md` -> `notes/GUIDE.md`, `knowledge-base/SKILL.md` ->
   `knowledge-base/GUIDE.md` (references rewritten in all three docs).
3. Root `SKILL.md` frontmatter: dropped `homepage:` (`V7` rejects unknown keys).
   The line in the cross-module section that still said "read both modules'
   SKILL.md" now names the two GUIDE.md files it already listed in its routing
   table (a module file is no longer a SKILL.md).
4. Replaced the Claude-Code dynamic credential probe line with a plain
   instruction to use the credential **files** under `~/.config/ima/`. DeerFlow's
   bash env scrubber strips every `*KEY*`/`*SECRET*`/`*TOKEN*` variable, so
   `IMA_OPENAPI_APIKEY` would never reach `ima_api.cjs`. Compose mounts
   `./data/ima:/root/.config/ima`; `scripts/set-ima-credentials.ps1` writes the
   two files (never printed, never tracked).
5. Sandbox-invocation repair (2026-12-28, field report from AIPC 1 & 2 on
   0.3.28: IMA calls failing with "missing required parameter"). The upstream
   docs call an `ima_api "<apiPath>" '<body>'` shell helper that is never defined
   anywhere in the package, and build the snippet with `$SKILL_DIR="$(cd ...)"`,
   `2>/tmp/ima_err`, `jq` and `curl`. In a DeerFlow sandbox `$SKILL_DIR`, `~`,
   `/tmp` and `$(cd ...)` are rejected by the path guard, and `jq`/`curl` are
   not installed in the image; the model obeyed the docs, hit `缺少必需参数：apiPath。`
   or a rejected command, and looped. `SKILL.md`, `knowledge-base/GUIDE.md` and
   `notes/GUIDE.md` now state the one working form - absolute
   `node /mnt/skills/public/ima-skill/ima_api.cjs <apiPath> '<jsonBody>' '{}'`
   with the credential files read by the script itself - and the module guides
   carry the same contract block. Only docs changed; no upstream logic.
6. Upload-path repair (2026-12-29, round 4 - "IMA image upload is a MUST").
   Probed live with the provisioned local credentials: the knowledge-base
   upload gate works (`create_media` -> `cos-upload.cjs` PUT HTTP 200 ->
   `add_knowledge`) but the notes `--url` path does **not** -
   `openapi/mcp_cloud_agent/{upload_temp_file,get_access_url}` answers
   `{"code":100001,"msg":"session ID is required"}` because it needs an IMA
   MCP cloud-proxy session. Docs only:
   - `knowledge-base/GUIDE.md`: the upload workflow no longer uses
     `$SKILL_DIR`, `jq`, `mktemp`, `curl` or `ima_api "..."`; it is the
     sandbox-runnable `node /mnt/skills/public/ima-skill/...` form with the
     JSON body as one quoted argument (`ima_upload_to_kb` is named as the
     Rust-lane equivalent). The file-URL section downloads with `node -e`
     `fetch` into `/mnt/user-data/workspace` (no `curl`). Remaining example
     calls were rewritten to the same command form.
   - `notes/GUIDE.md`: the image section uses the absolute `note-images.cjs`
     path and states that inlining local images as data URLs is the only
     working way to put an image into a note; the `--url` mode is documented
     as unavailable with local credentials (do not retry).
   - `SKILL.md` and `knowledge-base/references/api.md`: the image rule and
     the preflight examples carry the same correction.
   Upstream logic unchanged (`ima_api.cjs`, `meta.json`, `note-images.cjs`,
   `cos-upload.cjs`, `preflight-check.cjs` are upstream bytes).

Everything else is upstream verbatim (credential setup, module routing,
UTF-8 rules, PowerShell 5.1 section). Nothing leaves the machine unless the
firm configures IMA credentials and invokes the skill; the skill calls only
`https://ima.qq.com` (and `*.myqcloud.com` for uploads).
