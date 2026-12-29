# Third-party notices for the bundled default skills

This directory is shipped inside the Pacgate client bundle (read-only seeds
mounted into `deer-flow` at `/app/backend/.deer-flow/skills/public` and into
`pacgate-api` at `/app/skills`). This file records every third-party component
that is NOT authored by Pacgate or by the client, its origin, and the terms the
operator relies on when the bundle is installed on a client machine.

## ima-skill 1.1.10 - Tencent IMA (ima.qq.com)

| Item | Value |
| --- | --- |
| Upstream package | `ima-skills-1.1.10.zip` |
| Upstream URL | `https://app-dl.ima.qq.com/skills/ima-skills-1.1.10.zip` |
| Upstream zip sha256 | `7E0D07CAE0F98145DC5147E84B77BCC557E2FC4B256B08907922637952C20A7B` (62,183 bytes) |
| Upstream project | IMA OpenAPI skill, `https://ima.qq.com` (Tencent) |
| License file in upstream zip | **none** - the archive carries no `LICENSE`, `NOTICE` or terms text |
| Bundled location | `deer-flow-skills/ima-skill/` (10 files after repack) |
| Pinned by | `scripts/test-bundled-legal-skills.ps1` (10/10 sha256) and `deer-flow-skills/skillscan-waivers.json` |

The upstream archive is published for IMA's own users to install through the
IMA OpenAPI (`https://ima.qq.com/agent-interface`, credentials provisioned per
account). It states no redistribution restriction, but also grants no express
licence. **Operator decision (2026-12-29, plan 043 Q6 closed):** the bundle
ships the repacked skill for its on-prem deployment, and redistribution inside
the Pacgate bundle is accepted by the operator (Pacgate) as a MUST for the
client install - the client (百宸) installs the bundle on its own machines.
This is a record of the operator's decision, not legal advice; if Tencent later
publishes terms for the skill package, those terms govern and this notice must
be revisited.

What was changed from upstream (detail in `PROVENANCE.md`): dropped macOS
metadata and `.history/`; renamed the two nested `SKILL.md` files to `GUIDE.md`
so DeerFlow's loader sees one skill; dropped the `homepage:` frontmatter key;
pointed credential reading at the mounted files; and corrected the invocation
examples so they run in the DeerFlow sandbox (absolute `node` path, no `jq`,
`curl`, `$SKILL_DIR` or `/tmp`), including the image-upload path. No upstream
JavaScript logic changed: `ima_api.cjs`, `meta.json`,
`knowledge-base/scripts/{preflight-check,cos-upload}.cjs` and
`notes/scripts/note-images.cjs` are the upstream bytes.

Network behaviour: the skill calls only `https://ima.qq.com` with the user's
Client ID / API Key headers, and for file uploads only the short-lived Tencent
COS bucket (`https://<bucket>.cos.<region>.myqcloud.com`) with the temporary
credential `create_media` returns. Nothing leaves the machine unless the firm
provisions credentials (`scripts/set-ima-credentials.ps1`) and invokes the
skill.

The bundled `ima-skill` is not the same as the separate `ima-upload` helper
referenced in third-party write-ups: the upstream temporary-URL endpoints
`openapi/mcp_cloud_agent/{upload_temp_file,get_access_url}` require an IMA
cloud-proxy session and are not reachable with locally provisioned credentials
(probed 2026-12-29: `code 100001 "session ID is required"`).

## 百宸双技能 v1.1.0 (client-supplied)

`baichen-legal-docx.skill` and `pacgate-legal-quotation.skill` are the client's
own release archives (百宸律师事务所), vendored byte-identical. They are not
third-party components; provenance and archive hashes are in `PROVENANCE.md`.

## Other seeds

`deliverable-docx`, `cn-contract-review`, `cn-nda-review`,
`en-contract-review`, `en-nda-review`, `matter-scoping` and `openui-cards` are
pre-existing Pacgate bundled playbooks; their review status is recorded in
`skillscan-waivers.json`.
