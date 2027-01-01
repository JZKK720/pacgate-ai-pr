# Pacgate-ai Client Bundle v0.3.32

## Quick start

1. Install Docker Desktop (https://docs.docker.com/desktop/)
2. Install Ollama (https://ollama.com) and run `ollama signin` (the research
   chat models route through ollama.com; see `ollama-models.txt` and
   `ollama-models.aipc-32g.txt`)
3. Clone the repo: `git clone https://github.com/JZKK720/pacgate-ai-pr.git`
   and work in `pacgate-ai-pr\deploy\client-bundle`
4. Copy `.env.example` to `.env` and fill in all five values — DB password,
   JWT secret, tenant id, and **both OpenViking keys** (32-char hex each; the
   installer stops without them)
5. On the 32 GB RAM + 16 GB RX 7600 XT AIPC, run:
   `.\install.ps1 -ModelProfile Aipc32`. It renders Qwen4 as local master and
   Inkling Mini as local sub, pulls public GHCR images (no Docker login), and
   renders OpenViking config.
6. Open browser: `http://localhost:8089`

For an existing Pacgate bundle, do not re-clone or overwrite `.env`:

```powershell
.\install.ps1 -Update -ModelProfile Aipc32
```

This first in-place update records the profile. Later updates can use
`.\install.ps1 -Update` and the saved profile is preserved. Already-installed
Ollama models are not downloaded again. A running QM stack also has its live
Ollama provider reconciled from the tracked roster: Inkling remains the org
master, and Inkling, MiniMax, and DeepSeek all stay selectable.

Full step-by-step (tenant seeding, model overrides, qm, acceptance):
see `deploy/AIPC-DEPLOYMENT-HANDBOOK.md`.

## What runs

| Service | Port | Description |
|---------|------|-------------|
| nginx | 8089 (external) | Entry point — routes to API and research |
| pacgate-api | 8080 (internal) | Metadata API, auth, matters, workflows, documents |
| deer-flow | 8001 (internal) | Legal research workspace |
| OpenViking | 1933 | Long-term memory lane (MCP) |
| Postgres | 5432 (internal) | Metadata database |

QM (co-working workspace) runs **separately** via `docker compose -f qm-pacgate/compose.qm.yaml up -d`.
Its front door is port **8182** - sign in there. In 0.1.18+ the old portal/web-ui/admin/auth
services were collapsed into `core`, which serves the browser UI, the sign-in form and the
API on that one port. There is no separate portal to bypass.

## Default legal skills

Deer-flow ships ten read-only seed skills from `deer-flow-skills/` (mounted
read-only at `/app/backend/.deer-flow/skills/public`). Three are added for the
client's legal journey:

| Skill | What it does | Needs |
|---|---|---|
| `baichen-legal-docx` | 百宸 brand-format Chinese legal Word documents (internal review memo, external issues matrix, feasibility report) with the bundled header/footer template | nothing (officecli ships in deer-flow) |
| `pacgate-legal-quotation` | 百宸 client-facing legal service quotations and proposals (DOCX + same-name HTML preview) | nothing |
| `ima-skill` | IMA (ima.qq.com) notes and knowledge base: search/read/write notes, upload files, search knowledge bases | IMA Client ID + API Key in `data/ima/` and internet access to `ima.qq.com` |

The other seven are the existing playbooks and helpers: `deliverable-docx`,
`cn-contract-review`, `cn-nda-review`, `en-contract-review`, `en-nda-review`,
`matter-scoping`, `openui-cards`.

- The seeds are read-only and byte-pinned by `scripts/test-bundled-legal-skills.ps1`.
  A same-name copy saved under `custom/` takes precedence over a seed; the
  installer moves such shadow copies out of the way on update
  (`scripts/quarantine-shadowed-skills.ps1`, never deletes, prints the restore path).
- IMA credentials: run `scripts/set-ima-credentials.ps1` and enter the Client ID
  and API Key from `https://ima.qq.com/agent-interface`. They are written as
  files under the untracked `data/ima/` directory and mounted at
  `/root/.config/ima` in the deer-flow container. They are never put in `.env`,
  and DeerFlow's sandbox strips `*KEY*`/`*SECRET*` env vars, so the file route
  is the only one that reaches the skill.
- Without credentials `ima-skill` still loads and answers "未找到 IMA 凭证";
  without internet it fails with a network error. Nothing is sent to IMA unless
  the firm configures credentials and invokes the skill.
- `./deer-flow-skills` is also mounted into `pacgate-api` at `/app/skills` and
  served on `GET /api/skills` and `GET /api/skills/:name` (authenticated), which
  `pacgate-mcp` (`pacgate_list_skills`, `pacgate_read_skill`) and the qm bridge
  (`pacgate-qm skills`, `pacgate-qm skill <name>`) call. The installer also
  seeds the ten skills into OpenViking (`scripts/seed-openviking-skills.ps1`)
  so the memory lane can recall them.
- `pacgate-api` must be a build that carries `/api/skills` (0.3.28+). An older
  image answers 404 to those routes and the MCP/qm skill tools report the
  upstream error until it is updated.
- The core service's own agent lane (`POST /api/chat`, `POST /api/chat/stream`,
  `POST /api/workflows/:id/execute`) exposes the same seeds and IMA to the model
  as five more tools: `list_skills`, `read_skill`, `read_skill_file`, `ima_api`
  and `ima_upload_to_kb` (plus the existing eleven). `ima_api` is the Rust port
  of `ima_api.cjs` - it reads the same `data/ima/client_id` and
  `data/ima/api_key` files (mounted at `/data/ima` in `pacgate-api`, because
  both compose files already bind `./data:/data`) and calls `https://ima.qq.com`
  directly, so it works in the slim API image that has no node, python or curl.
  It is limited to the documented note and knowledge-base endpoints, and it is
  classed as a mutating tool because some of those endpoints write to the
  user's IMA account. `ima_upload_to_kb` is the native knowledge-base upload
  gate for a file inside a bundled skill seed (e.g. an image such as the
  quotation logo): preflight (type, size, image signature), repeated-name
  check (refuses and asks the user; `keep_both` appends a timestamp), `create_media`,
  the signed COS upload of the original bytes, then `add_knowledge`. It is the
  Rust equivalent of running `preflight-check.cjs` + `cos-upload.cjs` in the
  deer-flow sandbox; matter documents are not uploadable through it (the
  document egress gate still applies). The IMA temporary-URL endpoints
  (`mcp_cloud_agent/*`) need an IMA cloud session and are not used - with local
  credentials they answer `session ID is required`; images go into a NOTE as
  inline data URLs (`note-images.cjs`, deer-flow lane) or into a KNOWLEDGE BASE
  as uploaded files. Missing credentials answer with the same "未找到 IMA 凭证"
  message; this lane generates Word output only through `generate_docx`
  (structured JSON) - the bundled skills' own branded scripts run in the
  deer-flow lane, not inside `pacgate-api`. This wiring ships from 0.3.30
  onwards (`pacgate-api:0.3.30`).
- Redistribution of the bundled `ima-skill` (upstream 1.1.10, no upstream
  LICENSE/NOTICE file): accepted by the operator for this bundle on 2026-12-29;
  the notice is `deer-flow-skills/THIRD-PARTY-NOTICES.md`.

## Setting up qm (co-working workspace)

qm runs separately from the main Docker Compose stack. To set it up:

1. First, start the main stack: `.\install.ps1`
2. Register a service account in pacgate-api:
   ```powershell
   $body = @{email="qm-bridge@pacgate.local"; password="<generate-a-strong-password>"} | ConvertTo-Json
   Invoke-RestMethod -Uri "http://localhost:8089/api/auth/register" -Method POST -Body $body -ContentType "application/json"
   ```
   This account is used by the qm sandbox bridge tool to authenticate with pacgate-api.
   **It is a machine credential, not a portal login.** The staff portal signs in only
   the address in `AUTH_ALLOWED_EMAILS` (the admin email), by magic link; a bridge
   address submitted there is silently not emailed -
   `[auth] sign-in link suppressed: <addr> is not on the permitted list` - and the page
   still says "Check your email", so it looks like a delivery problem rather than a
   refusal. Do not add the bridge address to the allow-list to "fix" this: it would
   grant a non-human service account interactive staff access.
3. Copy the `qm-pacgate/` directory next to this bundle
4. Run the qm bootstrap: `.\setup-qm.ps1`
   - This generates signing secrets, creates `.env`, and validates the config
5. Start qm: `cd qm-pacgate && npm exec qm -- up`
6. Sign in at the URL printed by `setup-qm.ps1` (step 4). It is derived from
   `QM_PUBLIC_URL`, which `setup-qm.ps1` sets to `http://<this-machine>:8182`.

   Use **exactly** that host, even when you are sitting at the machine. The name
   resolves to this box locally too, so it works for both local and remote staff. The
   auth service accepts a sign-in POST only from the one Origin in `QM_PUBLIC_URL`;
   `localhost` is a *different* origin and gets `403 cross-origin request refused`
   even though it reaches the same container. One host, not a list.

   Prefer the hostname over `localhost` for a second reason: OAuth is a **browser**
   redirect, so a `localhost` issuer sends every remote user to their own loopback and
   sign-in can never complete - with no server-side error at all. `test-origin-coherence`
   fails that case when this machine publishes LAN origins.

   Sign-in is a **magic link**, not a password. Open `http://localhost:8025`
   (Mailpit) to collect it; links are not delivered to a real inbox. Mailpit has no
   volume, so links are lost when it restarts.

## Switching models

Use the profile command rather than editing the tracked config:

```powershell
.\install.ps1 -Update -ModelProfile Aipc32
```

The Aipc32 profile renders an ignored `deer-flow-config.aipc-32g.yaml`, so repo
updates cannot overwrite a machine-local picker. To return to the compact
Nemotron roster, run `.\install.ps1 -Update -ModelProfile Compact`.

| Role | Model |
|---|---|
| Cloud master | `inkling-2-small:cloud` |
| Cloud utility | `minimax-m3.1-flash:cloud` |
| Cloud specialist fallback | `deepseek-v4.1-flash:1214-cloud` |
| Cloud specialist (second) | `glm-5.4:cloud` |
| Cloud fast flash (picker option, 335B MoE, 1M context, vision + tools) | `kimi-k3.2-flash:cloud` |
| Local master | `qwen4:35b-a3b` |
| Local sub | `inkling-2-mini:26b-a5b` |
| Compact / quick fallback and pacgate Mid/Low | `nemotron-3.5-bolt:e4b-q8_0` |
| Embeddings | `nomic-embed-text:latest` |

Qwen4 (36 GB) and Inkling Mini (19 GB) use explicit mixed RAM/dGPU residency;
neither is fully resident on the 16 GB card. Automatic DeerFlow utility lanes
stay on Qwen4 so they do not add another hidden local model swap. Nemotron stays
available as the compact fallback and pacgate workflow Mid/Low model.
Inkling Mini's loop requires a larger visible-output budget than a tiny utility
cap: a 300-token title probe returned empty, while the shipped 8192-token cap
completed. Keep it as the explicit local sub, not a title/memory/summary model.

`kimi-k3.2-flash:cloud` is a selectable cloud picker entry (pre-pulled into
Ollama's manifest list at zero local weight cost; it is also registered on qm's
Ollama provider so it appears in qm `/settings`). Selecting Flash mode disables
thinking via `reasoning_effort: none`, because K3.2 Flash at medium/high effort
can consume its whole token budget on hidden reasoning. It is not wired to any
automatic escalation or auxiliary lane, and it does not replace `nomic-embed-text`,
PaddleOCR, the local sanitizer NER, or Laya.

OpenViking has two independent model roles:

- `nomic-embed-text` is the required 768-dimensional embedding encoder. It is not
  a chat or chunking model.
- Nemotron E4B (`nemotron-3.5-bolt:e4b-q8_0`) is the VLM/extraction model on all
  profiles (Compact and Aipc32 alike), identical on AIPC1 and AIPC2. Legacy
  `OPENVIKING_VLM_MODEL=qwen4:35b-a3b` pins migrate automatically on `-Update`.
  Chunk boundaries are still produced
  by parsers/splitters, not by a third generative model.

Temperature and `top_p` are per-lane generation settings. True fine-tuning is not
required for this roster. Do not treat generation `top_k` as RAG retrieval
`top_k`, and do not change chunk size, retrieval `top_k`, temperature, or
`top_p` without a fixed before/after regression corpus.

To inspect the effective AIPC capacity policy:

```powershell
# from the repo root
.\deploy\client-bundle\render-model-profile.ps1 `
  -OutputPath "$env:TEMP\deer-flow-aipc32.yaml"
pwsh -File .\scripts\test-aipc-capacity-fit.ps1 `
  -Config "$env:TEMP\deer-flow-aipc32.yaml" `
  -VramGB 16 -SystemRamGB 32 -AllowMixedResidency -Report
```

The report uses `FITS_VRAM`, `FITS_WITH_OFFLOAD`, or `OVER_CAP`. A model that is
only offload-fit must be tested for cold-load and warm-generation latency rather
than described as fully GPU resident.

## Smoke testing the deer-flow outputs listing

The deer-flow workspace surfaces every file the agent wrote to
`/mnt/user-data/outputs` (docx, pdf, md, csv, …) via
`GET /api/threads/{id}/outputs`, and lets users download each one via
`GET /api/threads/{id}/artifacts/mnt/user-data/outputs/<file>`.

To confirm these are reachable **and** downloadable for a logged-in admin
through the real access path (frontend proxy `:8090` or nginx `:8089`), run:

```powershell
# From deploy/client-bundle/ (defaults to http://localhost:8090)
.\smoke-deer-flow-outputs.ps1

# Against the nginx entry point instead
.\smoke-deer-flow-outputs.ps1 -BaseUrl "http://localhost:8089"

# Pin a specific thread (skips auto-discovery)
.\smoke-deer-flow-outputs.ps1 -ThreadId <thread-uuid>
```

The script:

1. Logs in as the admin (reads `PACGATE_API_EMAIL` / `PACGATE_API_PASSWORD`
   from `.env`, or override with `-Email` / `-Password`).
2. Discovers a thread the admin owns (or uses `-ThreadId`).
3. Creates a temporary `smoke-test-output.md` in that thread's outputs dir.
4. Calls the listing endpoint and verifies each file is enriched with
   `virtual_path` + `artifact_url`.
5. Downloads the file through the artifact route and checks it returns 200
   with content.
6. Removes the temporary file.

Exit code `0` = pass, `1` = fail. Use `-KeepTestFile` to leave the temp file
in place for manual inspection.

## Updating

For the 2026-12 model migration, existing machines run once:

```powershell
.\install.ps1 -Update -ModelProfile Aipc32
```

Subsequent updates:

```powershell
.\install.ps1 -Update
```

This pulls the latest repository content (`git pull --ff-only`), pulls new GHCR
images, reconciles only missing Ollama tags, refreshes the QM deployment
definition, and restarts/recreates affected containers. It preserves:
- `./data/tenants/` (volume mount) — matters, documents, memory
- Postgres data (named volume) — metadata database
- `.env`, QM secrets, existing OpenViking root/service keys, and other machine
  state

`-Update` also repairs two generated values that older releases left wrong. Both
are additive: an existing value is never overwritten, and no secret is touched.

| Value | Why it matters |
|---|---|
| `GATEWAY_CORS_ORIGINS` in `.env` | Sign-in is refused with **403 "cross-site auth request denied"** if the browser's address is not listed. Older installs listed port 8089 only, so signing in on port 8090 failed. `-Update` adds the missing origins. It is a comma-separated LIST, so several hosts can be trusted at once. |
| `QM_PUBLIC_URL` in `qm-pacgate/.env` | The staff portal's OAuth issuer, and the **single** origin the auth service will accept a sign-in POST from. Any other `Origin` is refused with **403 `{"error":"forbidden","message":"cross-origin request refused"}`**. `-Update` sets it to this machine's hostname. |

### `QM_PUBLIC_URL` is one host, and that host is the only one that can sign in

Unlike `GATEWAY_CORS_ORIGINS`, this is **not a list**. Whichever host it names is the
only host whose sign-in form will submit; every other address for the same portal
renders the form and then refuses the POST.

Both directions have shipped broken, which is why the value is not a detail:

- An older release hardcoded `http://localhost:8181` (the pre-0.1.18 portal port), so
  anyone signing in from **another computer** was redirected to their own machine and
  could never finish.
- The `-Update` repair writes **this machine's hostname**, so an operator following the
  installer's printed `http://localhost:8182` is now the one refused.

Measured 2026-11-10 on 0.2.34 (the pre-0.1.18 topology, portal on 8181):
`Origin: http://localhost:8181` → **403**; `Origin: http://<hostname>:8181` → **200**.
The same rule holds on 8182.

**Use the hostname form, including from this machine.** `http://<this-machine>:8182`
resolves to this box's own addresses (measured: the hostname resolves to the LAN IP,
so a local browser reaches the same container), which means one value serves both
local and remote staff. `localhost` only serves local users - and worse, OAuth is a
*browser* redirect, so a `localhost` issuer sends every remote user to their own
loopback and sign-in can never complete, with no server-side error to diagnose.
`scripts/test-origin-coherence.ps1` fails that case once this machine publishes LAN
origins.

```powershell
# deploy/client-bundle/qm-pacgate/.env
QM_PUBLIC_URL=http://<this-machine>:8182
cd qm-pacgate; docker compose -f compose.qm.yaml up -d --force-recreate --no-deps core
```

Set `localhost` here only for a deliberately single-machine install that nobody else
reaches. Pick deliberately - you cannot have both, and silently choosing localhost is
what broke remote sign-in before.

`install.ps1` and `setup-qm.ps1` now both print whichever host is configured, and
`scripts/test-qm-currentness.ps1` fails if either script prints a hardcoded URL or if
the configured URL cannot actually submit the form, so the two cannot drift apart again.

> **Sign-in is magic link, not a password.** There is no admin password to type: the
> form asks only for an email and mails a link. With the shipped development mail
> transport the link lands in **Mailpit at `http://localhost:8025`**, not a real inbox,
> and Mailpit has no volume, so links are lost whenever the qm stack restarts.

### A wrong host breaks more than sign-in - it breaks every action

The portal compares the request's `Origin` against the single value it derived from
`QM_PUBLIC_URL` on **every proxied POST**, not only on the sign-in form
(`portal /app/src/index.ts:241`, enforced at `:1017`). One host mismatch therefore fails
chat, uploads, keychain writes and settings, while the page itself keeps loading - so
the portal looks alive. The failure surfaces as an **LLM error**, because the chat POST
is what the user was doing; it names neither the origin nor the host, which makes it
read as a model problem.

Measured 2026-11-10 on 0.2.34 (pre-0.1.18 topology, portal on 8181), same session and same path:

```
POST <hostname>:8181/api/sessions   Origin http://<hostname>:8181  -> reaches the app
POST <hostname>:8181/api/sessions   Origin http://localhost:8181   -> 403 cross-origin request refused
```

`setup-qm.ps1` also used to hardcode `PUBLIC_API_URL=http://localhost:8180` while
deriving `QM_PUBLIC_URL` from the hostname, putting the page and its API on different
hosts. Both keys now take their host from `QM_PUBLIC_URL`; only the port differs
(core stays on 8180, or `QM_CORE_PORT`). `scripts/test-qm-currentness.ps1` fails if a
POST from the configured host is refused, and warns if a *different* host is
accepted - the latter would mean the one-host rule is not really being enforced.

After `-Update`, recreate the affected services so they pick the new values up:

```powershell
docker compose -f compose.prod.yaml up -d --force-recreate --no-deps deer-flow deer-flow-frontend
cd qm-pacgate; docker compose -f compose.qm.yaml up -d --force-recreate --no-deps core
```

`--no-deps` keeps the recreate scoped to the services you named; without it compose
also recreates their `depends_on` closure.

A corrected `.env` does nothing to a **running** container — it must be recreated.

### Signing in from another computer

If staff use the portal from their own machines rather than on the AIPC itself,
make sure the browser origin is allowed. Both of these must be true:

1. `GATEWAY_CORS_ORIGINS` in `.env` contains the exact address they type, e.g.
   `http://aipc-01.local:8089` and `http://aipc-01.local:8090`.
2. `QM_PUBLIC_URL` in `qm-pacgate/.env` is the address they type, e.g.
   `http://aipc-01.local:8182`.

To check both at once:

```powershell
# from the repo root
.\scripts\test-origin-coherence.ps1
```

It reports every origin this machine advertises and whether auth accepts it,
plus whether the OAuth issuer is reachable from a browser. Use the machine name
rather than a LAN IP where possible — a hostname survives DHCP changes.

## Moving matters between machines

Each AIPC has its own private database, so nothing is shared automatically. To
copy matters (with their documents and memory) from one machine to another:

```powershell
# On the source machine - capture a bundle
.\scripts\sync-pacgate-matters.ps1 -Action Export `
    -BaseUrl http://localhost:8089/pacgate `
    -Email admin@pacgate-law.com -Password '<admin password>' `
    -OutDir D:\sync\aipc1

# Copy that folder to the other machine, then - preview first
.\scripts\sync-pacgate-matters.ps1 -Action Import `
    -BaseUrl http://localhost:8089/pacgate `
    -Email admin@pacgate-law.com -Password '<admin password>' `
    -InDir D:\sync\aipc1 -WhatIf

# ...and apply
.\scripts\sync-pacgate-matters.ps1 -Action Import ... -InDir D:\sync\aipc1
```

Notes worth knowing before you run it:

- **Running it twice is safe.** Import reuses what already exists and never
  deletes anything.
- **Documents that are not sanitized are not copied.** The API refuses to export
  unsanitized material, and the tool reports which documents were held back
  rather than working around it. Sanitize them first if they need to travel.
- **Sanitization is on demand - nothing sweeps the backlog.** A newly ingested
  document starts at `sanitization_state = 'pending'`, and until someone calls
  `POST /api/documents/{id}/sanitize` with a `data_level`, it is **not
  retrievable**: `kb_search` joins on `sanitization_state = 'sanitized'`, so a
  pending document is silently absent from every search while still being listed
  in the matter. There is no worker, cron or retry loop - the only triggers are
  the HTTP handlers (`sanitize`, `restore`, `approve`).
  This is quiet by design (the privacy gate must fail closed) but it means
  "uploaded" does not imply "searchable". Measured on 0.2.34: 40 of 57 documents
  pending, oldest 28 days, while the search index held 142 chunks - so a lawyer
  searching a matter could see roughly a third of it and get no warning that the
  rest existed. If search results look thin, check the state first:

  ```sql
  SELECT sanitization_state, count(*) FROM documents GROUP BY 1;
  ```

- **Passwords do not travel.** Accounts that do not exist on the target are not
  created. Create them there, or the imported matters will be owned by a
  different account.
- **Matter names are not guaranteed unique.** If two matters share a name, the
  tool creates a new one rather than guessing which you meant, and says so.

### Which matter is which

A matter's `external_key` is what makes it the *same* matter on two machines.
Without one, sync matches on the matter's name, and names are not unique (a test
fixture can create dozens with one name), so a document can attach to the wrong
matter.

Setting a key requires an admin. Preview first - `-WhatIf` changes nothing:

```powershell
.\scripts\sync-pacgate-matters.ps1 -Action BackfillKeys `
    -BaseUrl http://localhost:8089/pacgate -Email admin@pacgate-law.com `
    -Password '<admin password>' -KeyPrefix PF -WhatIf

# then scope it to one group of matters and apply
.\scripts\sync-pacgate-matters.ps1 -Action BackfillKeys `
    -BaseUrl http://localhost:8089/pacgate -Email admin@pacgate-law.com `
    -Password '<admin password>' -KeyPrefix PF -NameFilter 'Acme*'
```

Keys come from the prefix you supply (`PF-0001`, `PF-0002`, ...). The tool never
invents a key on its own: a made-up identity would make two machines disagree in
a new way. Choose a prefix that means something to your firm. Running it again is
safe - matters that already have a key are skipped, never overwritten.

If it reports **HTTP 405**, this machine is running a release from before
external-key repair existed. Update first (`.\install.ps1 -Update`), then re-run.

## Troubleshooting

See `deploy/DEPLOYMENT-GUIDE.md` Part 5 for detailed troubleshooting.

Quick checks:
- `docker compose -f compose.prod.yaml ps` — are all services running?
- `docker compose -f compose.prod.yaml logs <service>` — check logs
- `ollama list` — are models available?
- `curl http://localhost:8089/health` — is the API healthy? (returns `ok`)