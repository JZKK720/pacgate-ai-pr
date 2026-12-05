# Pacgate AI — upgrade an EXISTING client AIPC from any earlier release to v0.3.9

> **Reading this against v0.3.10 or later?** This runbook is still written against
> the 0.3.9 line. One thing changed afterwards and is not yet folded in: the
> 0.3.10 release added the AG-UI endpoint (off by default) and OpenViking 0.5.7.
> Section 4b item 9 describes the `openui` fence renderer. v0.3.10 shipped the fence
> parser and renderer but **no card-action wiring** — a button in a card rendered
> and did nothing. Item 9's expectation (a rendered card) therefore holds on
> 0.3.10; the click-to-continue behaviour does not.
> In the *unreleased* work tracked in `plans/037-release-0.3.11.md` the AG-UI
> console (`/workspace/agui`, `/api/agui/run`, `PACGATE_MATTER_ID` on the frontend
> service) is deleted in favour of fenced ```openui cards wired to the owning
> thread, and card clicks become a user turn. None of that is in any published
> image yet, so do not expect it on a client box.

This is the upgrade runbook for a machine that **already has a working pacgate-ai
install with real client data** (matters, documents, chat history, memory, qm
workspace). It is not an install runbook. If the machine has never installed
pacgate-ai, stop reading and use the full install instructions in
`deploy/client-bundle/README-client.md` instead.

**Target:** v0.3.9 (published 2026-12-02, revision `283d4696db73` (tag `v0.3.9`)).
**Public GHCR images, no `docker login`.**
**Time:** 20–40 min. **Downtime:** chat / qm / research are unavailable during the update.
**Your data is not touched by the update itself.** The two things that destroy client
data are git commands and Docker volume removal — both are forbidden here.


---

## 1. What this upgrade changes on your machine

| Layer | What happens | Client data at risk? |
|---|---|---|
| Git working tree | `git pull --ff-only` replaces **tracked** files (compose, scripts, docs, patches) | No — your data is untracked/ignored |
| pacgate-api Postgres (matters, workflows, sessions) | volume `pacgate-ai-bundle_pacgate-db-data` | yes |
| Postgres schema | `pacgate-api` runs its embedded migrations at startup (idempotent, `IF NOT EXISTS`; one column drop+re-add in 009) | Existing rows preserved |
| deer-flow SQLite | untouched by the upgrade; same file, same path | No |
| `.env`, `.deer-flow-credentials`, `openviking\ov.conf`, `qm-pacgate\.env` | read, not overwritten; installer re-renders generated files with a timestamped `.bak` | No, but keep your own copy |
| Bind mounts (`data\`, `openviking\`) | same host directory, re-mounted into the new containers | No |
| Named volumes — actually `pacgate-ai-bundle_pacgate-db-data`, `qm-pacgate-coredata`, `qm-pacgate-pgdata` (compose project is pinned to `pacgate-ai-bundle`) | re-attached, never recreated | No |

The only migration that rewrites a column is `009_cjk_fulltext.sql`
(`kb_chunks.content_tsv` dropped and re-created as a generated column). It rebuilds
a search index; it does **not** touch document text, embeddings, matters, users, or
the redaction vault. No rows are deleted. There is **no down-migration** — once you
start the new pacgate-api against a 0.3.9 schema, going back means restoring the DB
backup you take in step 2.

---

## 2. BEFORE ANYTHING — take the snapshot (15 min, do not skip)

Run in an **administrator PowerShell** on the AIPC. Replace `<repo>` with the install
root (the folder that contains `deploy\client-bundle`).

```powershell
cd <repo>\deploy\client-bundle
$stamp = Get-Date -Format yyyyMMdd-HHmmss
$snap  = "..\..\upgrade-snapshot-$stamp"
New-Item -ItemType Directory -Force -Path $snap | Out-Null

# 2a. Machine + repo state, so the vendor can diagnose from this file alone
git rev-parse HEAD            | Out-File "$snap\git-head.txt"
git status --short            | Out-File "$snap\git-status.txt"
git log --oneline -5          | Out-File "$snap\git-log.txt"
docker ps -a --format '{{.Names}} | {{.Image}} | {{.Status}}' | Out-File "$snap\docker-ps-before.txt"
docker volume ls              | Out-File "$snap\docker-volumes.txt"
Copy-Item .env, .deer-flow-credentials $snap

# 2b. Postgres dump — the single most important step
docker exec pacgate-db pg_dump -U pacgate -d pacgate > "$snap\pacgate-db.sql"
(Get-Item "$snap\pacgate-db.sql").Length   # must be > 10 KB; if tiny/empty, STOP

# 2c. Filesystem data (bind mounts) — these are the files themselves
Copy-Item -Recurse -Force .\data            $snap\data      # matters, docs, deer-flow DB, chats
Copy-Item -Recurse -Force .\openviking     $snap\openviking # ov.conf + memory workspace
Copy-Item -Recurse -Force .\qm-pacgate\.env $snap\qm-env.txt

# 2d. Optional but strongly advised if the qm workspace matters
# qm's database lives in the "qm-pacgate-pgdata" named volume; its user/db are
# POSTGRES_USER / POSTGRES_DB from qm-pacgate\.env (postgres/postgres if unset).
docker exec qm-pacgate-pg sh -c 'pg_dump -U "${POSTGRES_USER:-postgres}" "${POSTGRES_DB:-postgres}"' > "$snap\qm-db.sql"
```

If 2b or 2c fails (permissions, disk, container stopped), **STOP.** Do not run the
upgrade hoping it will be fine. Report the error to the vendor.

Check free disk first: `Get-PSDrive C` — you need at least twice the size of `data\`
plus the image pulls (~15 GB is comfortable). If `checkpoints.db-wal` under
`data\deer-flow` is larger than ~500 MB, mention it in your report — do not attempt
the repair yourself.

---

## 2a. What has and has not been verified for this path

**Rehearsed and passing (this machine, 2026-12-02):**

Upgrade-path gates (all run against the repo as it stands at `origin/main`):

- `test-update-end-to-end.ps1` (31/31) — builds a bare client clone from a scratch origin, installs an *older* release, then applies a single `.\install.ps1 -Update` and asserts the machine ends on the new release: fast-forward, config re-render reaches the rendered files, `.bak` written, compose pin advanced, second `-Update` is a clean no-op, `-SkipRepoPull` leaves the repo untouched.
- `test-install-repo-pull.ps1` (38/38) — pull semantics including detached HEAD and untracked-file cases.
- `test-install-render.ps1` (26/26) — rendered config preserves secrets, reports changes, writes timestamped backups.
- `test-installer-self-update.ps1` (11/11) — an installer update hands off to the new copy instead of re-executing the old one.
- `test-qm-restage.ps1` (13/13) — qm re-stage refuses to proceed if tracked source is missing, secrets survive.
- `test-stack-version-coherence.ps1` (18/18) — running images match the compose pins by digest.
- `test-origin-coherence.ps1` (17/17), `test-stale-literal-guard.ps1` (3/3), `test-handoff-command-safety.ps1`, `test-version-marker.ps1` (6/6), `test-version-marker-against-image.ps1` (5/5).

Direct rehearsal of this document:


- `scripts/test-update-end-to-end.ps1` — 31/31 PASS. It builds a bare *client* repo from a
  git remote, installs an *older* release (0.1.13-era fixture), then runs a single
  `.\install.ps1 -Update` against it and asserts the machine ends on the new release:
  repo fast-forwarded, new compose pins and config actually reached the rendered files,
  existing `.env` and connector set preserved, `.bak` written, a second `-Update` is a
  clean no-op, and `-SkipRepoPull` leaves the repo alone. That is the in-place upgrade of
  an existing install, simulated end to end — but on a throwaway fixture, not on a live client.
- `pg_dump -U pacgate -d pacgate` on the live database → 7.98 MB, 16 tables incl.
  matters (17), documents (247), kb_chunks (433), sanitizer_jobs (212),
  redaction_ledger_rows (200), users (4). The dump was restored into a scratch database
  on the same server and every table re-read with the same row counts, then the scratch
  database was dropped. **The step-2 backup in this runbook is known-good.**
- v0.3.9 images verified on the reference machine: `/version` reports
  `283d4696db73`, provenance gate PASS, smoke 27/0/1, legal journey 20/20.

**Not verified anywhere:**

- **No live AIPC carrying production client data has been upgraded from an older release to 0.3.9.**
  Everything above is a fixture rehearsal plus a backup/restore check. The first real client
  box is the first real test of the whole path.
- **The schema upgrade on real populated data.** The migration replay was verified empty-to-schema
  by restore, not as an in-place `ALTER TABLE ... 009_cjk_fulltext.sql` applied to a live,
  in-use database with a prior release running against it. It is designed to be idempotent
  (`IF NOT EXISTS` / `DROP COLUMN IF EXISTS`) and only rebuilds a generated search column,
  but that specific replay has not been exercised on a production-shaped DB.
- **OpenViking memory continuity across versions** (0.2.x → 0.5.x server on the same volume).
  The memory lane was verified on the current bundle only.
- **qm upgrade from an older staged bundle** — `test-qm-currentness.ps1` passes on the
  reference machine; a multi-release-old qm has not been exercised.
- **Rollback.** Nothing here has been tested by rolling back a live client. Treat restore as
  an untested procedure that only a vendor should attempt, from the step-2 snapshot.

If any of these matter to your go-live, say so before the client window — the cheapest way
to close them is a dry run on a cloned AIPC, not a promise.
---

## 3. Upgrade

```powershell
cd <repo>
git status --short          # must print NOTHING about tracked modifications
git pull --ff-only origin main
```

If `git status` lists modified **tracked** files, **STOP**. Do not `git stash`,
do not `git checkout .`, do not `git reset --hard`. Report the list to the vendor.
(Untracked files are fine — they are the machine-local ones listed in 1.)

```powershell
cd <repo>\deploy\client-bundle
.\install.ps1 -Update
```

Watch the output. Expected, in order:

1. repo updated `<old> -> <new>` (or "already current")
2. images pulled (or a warning that a tag did not refresh — if so, see §5)
3. configs re-rendered with a `.bak.<timestamp>` sibling
4. containers recreated / restarted
5. final post-deploy probes print `[OK]`

Hard rules during the run:

- Never answer a prompt with `y` to delete, reset, or re-initialize anything.
- If the installer prints a model-capacity warning and asks about cloud models, **stop** and call the vendor. Do not pass `-AllowCloudDefault` on a client machine.
- Do not re-run `.\install.ps1` from scratch ("clean reinstall") as a fix. That path can re-generate `.env` secrets and orphan the existing DB.
- Declining optional restarts/steps is fine; the stack is left in a consistent state by the script.

### Which PowerShell?
Windows PowerShell 5.1 works. PowerShell 7 (`pwsh`) also works and is preferred.

---

## 4. Verify — data survived, not just "containers are up"

### 4a. Mechanical

```powershell
curl http://localhost:8089/version
# expect: {"revision":"283d4696db73c710a56e109d20663bf2cdbd7e61","version":"0.3.9"}

docker ps --format '{{.Names}}  {{.Image}}  {{.Status}}'
# expect: pacgate-api / pacgate-mcp / deer-flow / deer-flow-frontend / ocr-service /
#         openviking / laya on :0.3.9, all Up/healthy

pwsh -File ..\..\scripts\smoke-full-stack.ps1     # expect: 27 passed / 0 failed / 1 skip
pwsh -File ..\..\scripts\test-legal-journey.ps1  # expect: 20/20
pwsh -File ..\..\scripts\test-release-provenance.ps1 -Version 0.3.9   # expect PASS
```

### 4b. Client-visible data — open the site and look, do not skip this

Sign in at `http://localhost:8089` and check, in order:

1. **Matter list** — the same matters as before the upgrade, same names, same counts.
2. **Open a pre-existing matter** — documents still listed; at least one downloads and opens.
3. **Open a pre-existing chat thread** — previous messages render, including Chinese text.
4. **Memory** — ask the assistant something like "what do you remember about <known matter>?" and confirm it recalls prior context.
5. **Generated documents** — open a `.docx`/PDF produced before the upgrade from the matter.
6. **qm portal** (`http://<this-host>:8181`) — existing workspace and conversations present.
7. **Connectors** — admin → connectors: same configured set, same masked credentials (not reset to "not configured").
8. **New work** — create one new matter and one new document. This proves the write path, not just reads.
9. **New chat rendering** — ask a question whose answer suits a card (e.g. "show me the documents on matter X as a table") and check that an ```openui fence renders as an inline card via the `openui-cards` skill, alongside a fenced ```mermaid``` block and a `<details>` block. Table / math / diagram / collapsible should all render. If the model emits literal ```openui text instead of a rendered card, the fence parser or the `openui` skill is the defect — not a missing feature.

### 4c. Decision

| Result of 4a + 4b | What to do |
|---|---|
| All pass | Upgrade complete. Keep the snapshot for 30 days. Tell the vendor it's done. |
| Any 4a gate fails but 4b data looks fine | Stop. Send the gate output + `git rev-parse HEAD` to the vendor. Do not re-run blindly. |
| Any 4b item is missing/wrong | **STOP. Do not create new matters, do not re-run the upgrade.** Send: snapshot folder name, which item failed, exact wording/screenshot, `docker ps -a`, `docker compose -f compose.prod.yaml logs --tail=200 pacgate-api`. |

---

## 5. If something breaks — bounded recovery only

- **Wrong image / tag did not move** (`/version` shows the old version):
  `docker compose -f compose.prod.yaml pull` then
  `docker compose -f compose.prod.yaml up -d` and re-check. If still stale, stop and report.
- **A container crash-loops**: `docker compose -f compose.prod.yaml logs --tail=100 <service>` and send it. Do **not** delete the container, its volume, or its data directory.
- **"Database is malformed" or WAL warnings in deer-flow logs**: stop. Do not run repair scripts. Send logs.
- **qm reports stale / not staged**: do not copy files by hand, do not overwrite `qm-pacgate\.env`. Send the gate output.
- **Rollback**: only with vendor agreement, and only from the snapshot in step 2
  (restore `data\`, restore the Postgres dump, `git checkout` the prior tag, `install.ps1 -Update` is *not* a rollback). Never "roll back" by deleting volumes.

---

## 6. What you must NOT do — ever

- `git clean`, `git reset --hard`, `git checkout -- .`, `git stash drop`
- `docker compose down -v`, `docker volume rm`, `docker system prune`
- `Remove-Item -Recurse` on `data\`, `openviking\`, `qm-pacgate\`, or anywhere outside the repo
- Editing `.env` to "fix" a value you invented; changing image tags by hand; re-tagging images
- Re-registering the tenant, re-seeding, or re-running the first-time setup flow (it is not idempotent against an existing database)
- Pointing the install at a different database/host because "the old one seems broken" — that is how you lose the matter data

---

**Last known-good reference (for the vendor):** v0.3.9, revision `283d4696db73`, images published
to GHCR `ghcr.io/jzkk720/*:0.3.9` (and `:latest`), release tag `v0.3.9` annotated on the same revision.
Verified end-to-end on the reference machine on 2026-12-02: smoke 27/0/1, legal journey 20/20,
document generation 19/19, agent→MCP 9/9, migration set is non-destructive, no data reset performed by `-Update`.

---

Gate results recorded 2026-12-02 on the reference machine. Re-run with:

```powershell
pwsh -File scripts\test-update-end-to-end.ps1
pwsh -File scripts\test-install-repo-pull.ps1
pwsh -File scripts\test-install-render.ps1
pwsh -File scripts\test-qm-restage.ps1
pwsh -File scripts\test-stack-version-coherence.ps1
```





