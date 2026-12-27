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
- Upstream zip carries **no LICENSE/NOTICE file**; redistribution inside the
  Pacgate bundle is the client's confirmation item (plan 043, Q6).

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

Everything else is upstream verbatim (credential setup, module routing,
UTF-8 rules, PowerShell 5.1 section). Nothing leaves the machine unless the
firm configures IMA credentials and invokes the skill; the skill calls only
`https://ima.qq.com` (and `*.myqcloud.com` for uploads).
