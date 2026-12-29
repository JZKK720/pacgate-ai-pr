# Bundled default legal skills (百宸 dual skill + IMA) — decision note

Date: 2026-12-27. Plan: `plans/043-bundle-default-legal-skills-and-ima.md`.

## What was decided

1. The three client-requested skills are **read-only bundle seeds**, not
   uploads: `baichen-legal-docx` and `pacgate-legal-quotation` (百宸双技能
   v1.1.0, vendored byte-identical to the release archives) and `ima-skill`
   (upstream IMA 1.1.10 repacked for the DeerFlow loader). They live under
   `deploy/client-bundle/deer-flow-skills/`, are mounted read-only into
   deer-flow's `skills/public/`, and are byte-pinned by
   `scripts/test-bundled-legal-skills.ps1`.
2. The 百宸 archives are **not patched**. SkillScan still blocks them on the
   UI upload path (`python-shell-exec` on `office_pair.py`'s
   `subprocess.run(..., **kwargs)` — the scanner fails closed on `**kwargs`),
   and IMA's nested `SKILL.md` remains what upstream shipped. Patching vendor
   files would break the legal-reviewed hash chains (`pacgate.json`,
   `pacgate_review.py`) for no gain, because the supported client path is the
   seed. Revisit only if a client needs UI upload of these two.
3. The **full legal-journey gate** exposes the same catalog on every lane
   (Q3 expanded): deer-flow loads them as public seeds; `pacgate-api` serves
   `GET /api/skills` + `GET /api/skills/:name` (authenticated, read-only mount
   at `PACGATE_SKILLS_DIR`); `pacgate-mcp` adds `pacgate_list_skills` /
   `pacgate_read_skill`; the qm bridge adds `pacgate-qm skills` / `skill
   <name>` plus a `pacgate-legal-skills` sandbox skill; OpenViking receives
   the ten skills through `scripts/seed-openviking-skills.ps1` (run by the
   installer, best-effort).
4. **Shadow copies are quarantined, never deleted.** DeerFlow's `load_skills()`
   lets a `custom/` copy overwrite a same-name public seed. A partial text-only
   copy left by the old `skill_manage` import would shadow the new seed
   forever, so the installer moves same-name copies into
   `data/deer-flow/_quarantine_skills_<stamp>/` and prints the restore path.
5. **IMA is enabled by default and inert without credentials.** The env
   scrubber strips `*KEY*`/`*SECRET*`/`*TOKEN*`, so the only credential route
   is the file pair `~/.config/ima/{client_id,api_key}`. Compose mounts
   `./data/ima:/root/.config/ima` (untracked, gitignored);
   `scripts/set-ima-credentials.ps1` writes them without echoing. Credentials
   are never placed in `.env`, git, or logs.
6. IMA redistribution inside the Pacgate bundle was accepted by the operator on
   2026-12-29 (plan 043 Q6 closed; the notice is
   `deploy/client-bundle/deer-flow-skills/THIRD-PARTY-NOTICES.md`). The
   upstream zip carries no LICENSE/NOTICE; the recorded decision is not legal
   advice and is revisited if Tencent publishes terms. The skill calls only
   `https://ima.qq.com` (+ `*.myqcloud.com` for uploads); nothing leaves the
   machine unless the firm configures credentials and invokes the skill.

## Operational notes

- `pacgate-api` must be rebuilt at the next release for `/api/skills` to exist
  in the container image; the live dev box's 0.3.27 image answers 404 until
  then (the catalog code and tests are in the repo).
- The dev box has no DNS egress from deer-flow to `ima.qq.com`; the IMA live
  call is verified on the host with the supplied credentials (`code: 0`) and
  must be confirmed on a WAN-connected client box.
- The qm sandbox has no `officecli`; the qm skill says so and hands 百宸
  document generation to deer-flow.
- Provenance and the exact IMA repack steps: `deploy/client-bundle/deer-flow-skills/PROVENANCE.md`.
