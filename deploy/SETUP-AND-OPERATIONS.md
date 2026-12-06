# Pacgate-ai Setup & Operations Guide

> For Cubecloud engineers — 3-day on-site installation at Pacgate-law
> Version 0.1.0 — Phase 1 pilot

## 1. Overview

### 1.1 What gets installed

- Two AIPC machines with Cubecloud agent OS surface
- Pacgate-ai runtime stack (pacgate-api + deer-flow + Postgres + nginx)
- qm co-working workspace (runs separately via `qm up`)
- Ollama with pre-pulled legal models
- 220 legal workflow templates + 30 personas (pre-loaded in pacgate-api)

### 1.2 Architecture

```mermaid
graph TB
    subgraph "Client AIPC Machine"
        NGINX["nginx :8089<br/>entry point"]
        API["pacgate-api :8080<br/>Rust metadata API"]
        DF["deer-flow :8001<br/>research workspace"]
        DB[("Postgres :5432<br/>metadata DB")]
        QM["qm :8182<br/>co-working workspace"]
        OLLAMA["Ollama :11434<br/>native, GPU/NPU"]
    end

    ATTORNEY["Attorney browser"] --> NGINX
    NGINX -->|"/"| API
    NGINX -->|"/api/"| API
    NGINX -->|"/research/"| DF
    ATTORNEY -->|"http://localhost:8182"| QM
    API --> DB
    DF --> API
    DF --> OLLAMA
    QM --> OLLAMA
    QM -->|"pacgate-qm CLI"| API
```

### 1.3 What lives where

| Component | Location | Owner |
|---|---|---|
| pacgate-api | Docker container (GHCR image) | Cubecloud |
| deer-flow | Docker container (GHCR image) | Cubecloud |
| qm | Docker containers (`qm up`) | Cubecloud |
| Postgres | Docker container (named volume) | Client data |
| `./data/tenants/` | Host filesystem (volume mount) | Client data |
| Ollama | Native Windows (not Docker) | Client |
| Agent OS surface | Native (Hermes, Open WebUI, etc.) | Cubecloud |
| `.env` | Host filesystem (gitignored) | Client secrets |
| Workflow YAMLs | Client bundle `workflows/` (reference) | Cubecloud |

## 2. Pre-installation (Day 1, before arriving on-site)

### 2.1 Build + verify GHCR images

```powershell
cd c:\Users\cubecloud-io\github-pr\pacgate-ai-pr

# Namespace/version corrected 2026-09-22: publishing is ghcr.io/jzkk720; current release is 0.3.12.
# The previous form used pacgate-ai at 0.1.3, and pushed the frontend as 0.1.0 -
# a tag that was never created, so that push could only fail.

# Build pacgate-api (Rust 1.94 multi-stage)
docker build -t ghcr.io/jzkk720/pacgate-api:0.3.16 -f pacgate-ai/Dockerfile ./pacgate-ai

# Build pacgate-mcp bridge
docker build -t ghcr.io/jzkk720/pacgate-mcp:0.3.16 -f deploy/pacgate-mcp/Dockerfile ./deploy/pacgate-mcp

# Build deer-flow wrapper
docker build -t ghcr.io/jzkk720/deer-flow-pacgate:0.3.16 -f deploy/deer-flow-pacgate/Dockerfile .

# Build ocr-service (first-class since 0.1.16)
docker build -t ghcr.io/jzkk720/ocr-service:0.3.16 -f deploy/ocr-service/Dockerfile ./deploy/ocr-service

# Build deer-flow frontend (gateway URL baked in)
.\deploy\build-frontend.ps1 -Push

# Push images
docker push ghcr.io/jzkk720/pacgate-api:0.3.16
docker push ghcr.io/jzkk720/pacgate-mcp:0.3.16
docker push ghcr.io/jzkk720/deer-flow-pacgate:0.3.16
docker push ghcr.io/jzkk720/ocr-service:0.3.16
docker push ghcr.io/jzkk720/deer-flow-frontend-pacgate:0.3.16

# Verify pullable
docker pull ghcr.io/jzkk720/pacgate-api:0.3.16
docker pull ghcr.io/jzkk720/deer-flow-pacgate:0.3.16
```

Note: qm does NOT have a Docker image — it runs via `qm up` from the
`deploy/qm-pacgate/` deployment directory.

### 2.2 Prepare the client bundle

The client bundle is at `deploy/client-bundle/`. Verify it contains:

```
client-bundle/
├── compose.prod.yaml          ← Docker Compose for pacgate-api + deer-flow + nginx + Postgres
├── nginx/
│   └── default.conf           ← Runtime nginx (routes /api/ and /research/)
├── .env.example               ← Client fills in DB password + JWT secret
├── install.ps1                ← One-click Windows installer
├── ollama-models.txt          ← Models to pre-pull
├── deer-flow-config.yaml      ← Multi-model deer-flow config (5 models, switchable)
├── setup-qm.ps1               ← qm bootstrap script (generates secrets, creates .env)
├── README-client.md           ← Quick-start for client IT
├── workflows/                 ← 15 YAML files, 220 workflow templates (reference)
└── personas/
    └── README.md              ← 20 practice-area + 10 SOUL personas reference
```

Package it: `pwsh -File scripts/package-bundle.ps1`

**Do NOT use `Compress-Archive deploy/client-bundle/*`.** Measured 2026-10-29, that
sweeps in live secrets and client data: `.env`, `.deer-flow-credentials`,
`qm-pacgate/.env` (about 15 signing secrets), `openviking/ov.conf`,
`openviking/workspace/`, and `data/` (2.39 GB of run DB and matter documents). On
Windows a leading dot does not hide a file, so `*` matches all of them. The script
uses an allowlist, asserts every named path exists, refuses to write the zip if a
forbidden path reaches staging, and takes the qm deployment from its tracked source
(`deploy/qm-pacgate`) the way `setup-qm.ps1` does. Its output is 84 files /
1.47 MB and ships `.env.example` only.

### 2.3 Prepare the qm deployment

```powershell
cd deploy/qm-pacgate
npm ci            # or npm install
npm exec qm -- check       # must pass
npm exec qm -- sandbox build  # must build successfully
```

## 3. Installation Day 1 — Hardware + base software

### 3.1 Unbox and configure AIPC machines

- Connect GPU docks
- Enable virtualization in BIOS
- Install Windows 11 updates
- Install AMD Adrenalin drivers (for GPU)
- Install Docker Desktop (WSL2 backend)
- Install Ollama (native Windows from ollama.com)
- Install Node.js 24+ (for qm)

### 3.2 Pull Ollama models

```powershell
ollama pull deepseek-v4-flash:0731-cloud
ollama pull deepseek-v4-pro:0813-cloud
ollama pull nomic-embed-text:latest
ollama list   # verify
```

### 3.3 Deploy the stack

**This is a git clone, not a zip.** AIPC 1 and AIPC 2 are clones — see
`AIPC-DEPLOYMENT-HANDBOOK.md` Stage 1, `plans/027-hx370-64gb-install-verify.md`
note 1 ("installed in place... same commit, same pins"), and `README-client.md`
step 3. This section used to say `Expand-Archive ... -DestinationPath C:\pacgate`
and `cd C:\pacgate`, which contradicted all three and sent operators to a path
that does not exist on those machines.

```powershell
cd C:\
git clone https://github.com/JZKK720/pacgate-ai-pr.git
cd pacgate-ai-pr\deploy\client-bundle

# Configure
copy .env.example .env
notepad .env    # fill in PACGATE_DB_PASSWORD, PACGATE_JWT_SECRET, PACGATE_TENANT_ID

# Run installer
.\install.ps1
```

Verify:
```powershell
docker compose -f compose.prod.yaml ps    # all services running
curl http://localhost:8089/health    # ok
```

#### Updating an existing install

```powershell
cd C:\pacgate-ai-pr\deploy\client-bundle
.\install.ps1 -Update
```

`-Update` fast-forwards the repo, re-renders the MCP config, pulls the new GHCR
images, brings the stack up, reloads nginx, and **restarts** deer-flow and the
frontend so bind-mounted `patches/*.py` and `next.config.js` take effect. It
refuses rather than guessing when the machine has local work: uncommitted tracked
changes leave the repo untouched and are listed.

Do **not** run `git pull` separately, and do **not** edit image pins by hand.

#### The zip path (only for a machine with no git)

`pwsh -File scripts/package-bundle.ps1` produces a bundle for a host that cannot
clone. It is **not** the path for AIPC 1 or 2.

```powershell
Expand-Archive pacgate-client-bundle-v<version>.zip -DestinationPath C:\pacgate
cd C:\pacgate
copy .env.example .env ; notepad .env
.\install.ps1
```

Never package with `Compress-Archive deploy/client-bundle/*`: on Windows a leading
dot does not hide a file, so that glob ships `.env`, `.deer-flow-credentials`,
`qm-pacgate/.env` (about 15 signing secrets), `openviking/ov.conf`,
`openviking/workspace/`, and `data/` (2.39 GB of run DB and matter documents).
The script is an allowlist that refuses to write the zip if any of them reach
staging. Its output is 84 files / 1.47 MB.

Verify:
```powershell
docker compose -f compose.prod.yaml ps    # all services running
curl http://localhost:8089/health    # ok
```

### 3.4 Seed the default tenant

The pacgate-api requires a tenant to exist before user registration works.

```powershell
# Create the tenant in Postgres
docker exec pacgate-db psql -U pacgate -c "INSERT INTO tenants (name, slug) VALUES ('Pacgate Law', 'pacgate-law');"

# Register the admin user
$body = @{email="admin@pacgate-law.com"; password="<strong-password>"} | ConvertTo-Json
Invoke-RestMethod -Uri "http://localhost:8089/api/auth/register" -Method POST -Body $body -ContentType "application/json"
```

## 4. Installation Day 2 — qm + agent OS surface

### 4.1 Set up qm co-working workspace

```powershell
# 1. Register a bridge service account in pacgate-api
$body = @{email="qm-bridge@pacgate.local"; password="<generate-strong-password>"} | ConvertTo-Json
Invoke-RestMethod -Uri "http://localhost:8089/api/auth/register" -Method POST -Body $body -ContentType "application/json"

# 2. Stage qm-pacgate (copies from deploy/qm-pacgate, skipping .env/node_modules)
cd C:\pacgate-ai-pr\deploy\client-bundle
.\setup-qm.ps1

# setup-qm.ps1 generates signing secrets, creates qm-pacgate\.env, prompts for
# admin email and bridge credentials, then runs qm check + sandbox build.
# You do NOT copy the directory by hand - it does the staging itself.

# 3. Start qm
cd C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate
npm exec qm -- up

# 5. Verify
# Open http://localhost:8182 → qm web UI loads
# Sign in with the admin email
```

### 4.2 Configure Cubecloud agent OS surface

These are Cubecloud-internal tools installed natively on the AIPC:

- **Hermes**: configure memory + task tracking to point to pacgate-api
- **Open WebUI**: connect to Ollama, configure legal system prompts
- **OpenSpace**: set up team workspace with matter visibility
- **IronClaw**: configure security boundaries + approval paths

### 4.3 Verify deer-flow research workspace

```powershell
# Open http://localhost:8089/research/
# Select a matter (create one first if none exist)
# Ask: "Summarize recent force majeure case law in China"
# Verify: response includes citations
# Verify: response is saved to matter memory
```

### 4.4 Verify qm co-working workspace

```powershell
# In qm chat (http://localhost:8182), ask:
# "List available pacgate workflows"
# The agent should call pacgate-qm and return workflow categories

# Then ask:
# "Execute a contract review workflow for matter Channel Alpha"
# The agent should call pacgate-qm execute-workflow
```

## 5. Installation Day 3 — Training + handoff

### 5.1 Admin training

Show the client IT admin how to:

| Task | Command |
|------|---------|
| Start/stop stack | `docker compose -f compose.prod.yaml up -d` / `down` |
| Update | `.\install.ps1 -Update` |
| Check logs | `docker compose -f compose.prod.yaml logs -f` |
| Switch deer-flow model | Edit `deer-flow-config.yaml`, restart deer-flow container |
| Switch qm model | Edit `qm.config.jsonc` MODEL_NAME, `qm down` + `qm up` |
| Register new user | `POST /api/auth/register` |
| Backup database | `docker exec pacgate-db pg_dump -U pacgate pacgate > backup.sql` |
| Check service health | `curl http://localhost:8089/health` |

### 5.2 Attorney training

Walk through `deploy/USER-MANUAL.md`:
- Demo research mode (deer-flow at `http://localhost:8089/research/`)
- Demo co-working mode (qm at `http://localhost:8182`)
- Demo document upload + workflow execution

### 5.3 Handoff checklist

- [ ] Both AIPC machines running
- [ ] Docker stack healthy (`docker compose ps`)
- [ ] qm running (`npm exec qm -- status`)
- [ ] Ollama models pulled (`ollama list`)
- [ ] Default tenant seeded in pacgate-api
- [ ] Admin user registered
- [ ] Bridge service account registered
- [ ] Firewall rule for port 8089 (if LAN access needed)
- [ ] Agent OS surface configured
- [ ] Attorneys trained
- [ ] `.env` backed up securely (NOT in git)
- [ ] qm `.env` backed up securely (contains signing keys)

## 6. Operations

### 6.1 Switching models (deer-flow)

1. Edit `C:\pacgate-ai-pr\deploy\client-bundle\deer-flow-config.yaml`
2. Reorder the `models` list (first entry = default)
3. Restart: `docker compose -f compose.prod.yaml restart deer-flow`
4. Verify: open `http://localhost:8089/research/` and send a test message

### 6.2 Switching models (qm)

1. Edit `C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate\qm.config.jsonc`
2. Change `MODEL_NAME` to the desired Ollama model
3. Restart: `cd C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate && npm exec qm -- down && npm exec qm -- up`
4. Verify: open `http://localhost:8182` and send a test message

### 6.3 Adding a new attorney user

```powershell
$body = @{email="new.attorney@pacgate-law.com"; password="<temp-password>"} | ConvertTo-Json
Invoke-RestMethod -Uri "http://localhost:8089/api/auth/register" -Method POST -Body $body -ContentType "application/json"
```

The user can now log in to both research (deer-flow) and co-working (qm).
Assign a SOUL persona via the pacgate-api admin endpoint if needed.

### 6.4 Updating the stack

1. Cubecloud ships a new client bundle version
2. On the client AIPC: `.\install.ps1 -Update`
3. This pulls new GHCR images and restarts containers
4. `./data/tenants/` is preserved (volume mount)
5. Postgres data is preserved (named volume)

### 6.5 Backup

| What | How | Frequency |
|------|-----|-----------|
| Matter data | Copy `C:\pacgate-ai-pr\deploy\client-bundle\data\tenants\` | Weekly |
| Database | `docker exec pacgate-db pg_dump -U pacgate pacgate > backup.sql` | Weekly |
| qm state | Backup `C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate\.env` (contains signing keys) | Once (on install) |
| .env | Backup `C:\pacgate-ai-pr\deploy\client-bundle\.env` securely | Once (on install) |

### 6.6 Bounding the deer-flow thread store

`client-bundle\data\deer-flow\` is the deer-flow bind mount (`./data:/data`) and
it grows with every research session. It is gitignored, so nothing in the repo
watches it and no gate goes red when it fills a disk.

Two things grow and they are **not** interchangeable:

| What | Growth | What it is |
|------|--------|-----------|
| `users/<user>/threads/<id>/` | per thread, 1 MB - 500 MB+ | agent workspace: uploads, generated documents, scratch files, and any `.venv` the agent builds for itself |
| `checkpoints.db-wal` | per run, unbounded until checkpointed | un-checkpointed SQLite pages |

Measured on the dev box 2026-10-30: 2.4 GB total, of which one 2026-10-21 thread
held a 517 MB self-created `.venv`, and the WAL was 470 MB.

```powershell
# report only - never deletes anything
.\scripts\clean-thread-workspaces.ps1

# see what a rule would remove, without removing it
.\scripts\clean-thread-workspaces.ps1 -OlderThanDays 30 -WhatIf

# remove threads last active more than 30 days ago, keeping the newest 5
.\scripts\clean-thread-workspaces.ps1 -OlderThanDays 30 -Delete

# reclaim the WAL without deleting any thread (safe during a quiet window)
.\scripts\clean-thread-workspaces.ps1 -CheckpointWal
```

**Do not delete these directories by hand.** A thread is three records that must
stay in agreement: the directory, its rows in `checkpoints.db`, and its entry in
the `store` table that backs `/threads/search`. Removing only the directory leaves
a thread that still appears in the UI and returns 404 for every file. The script
deletes through `DELETE /api/threads/{id}`, which removes all three together.

**Never delete `checkpoints.db-wal` as a file.** It holds committed pages not yet
folded into the main DB. Use `-CheckpointWal` (`PRAGMA wal_checkpoint(TRUNCATE)`),
which verified at 470 MB -> 0 MB with `integrity_check = ok` and all 5,955
checkpoint rows intact.

Matter data, documents and the knowledge base live in Postgres - nothing in this
section touches them. This is run history only.

## 7. Troubleshooting

### Containers won't start

```powershell
# Check .env has real values (not placeholders)
Get-Content .env

# Check Docker Desktop is running
docker info

# Check port 8089 is not in use
netstat -an | findstr 8089

# Check logs
docker compose -f compose.prod.yaml logs <service>
```

### Ollama not reachable from containers

```powershell
ollama list    # should show models
docker run --rm curlimages/curl http://host.docker.internal:11434/api/tags
# If failed: check Ollama is running as a Windows service
```

### GPU not detected

```powershell
ollama ps    # should show GPU in output
# If no GPU: check AMD Adrenalin driver, check virtualization in BIOS
```

### qm won't start

```powershell
cd C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate
npm exec qm -- check    # validate config
# Check .env has all required secrets (no blank values)
# Check signing secrets are 64-char hex strings
# Check PACGATE_API_EMAIL/PASSWORD are correct
# Test bridge login:
#   $body = @{email="$env:PACGATE_API_EMAIL"; password="$env:PACGATE_API_PASSWORD"} | ConvertTo-Json
#   Invoke-RestMethod -Uri "http://localhost:8089/api/auth/login" -Method POST -Body $body -ContentType "application/json"
```

### deer-flow returns errors

```powershell
curl http://localhost:8089/health    # check API is healthy
ollama show deepseek-v4-flash:0731-cloud  # check model is valid
docker compose -f compose.prod.yaml logs deer-flow  # check logs
```

## 8. Architecture reference

### 8.1 GHCR images

| Image | Contains | Base |
|---|---|---|
| `ghcr.io/jzkk720/pacgate-api:0.3.16` | Rust binary (`pacgate-server`) + SQL migrations | `rust:1.94-bookworm` \u2192 `debian:bookworm-slim` |
| `ghcr.io/jzkk720/deer-flow-pacgate:0.3.16` | deer-flow backend + Python adapter (176 lines) | `ghcr.io/bytedance/deer-flow-backend` (pinned SHA) |
| `ghcr.io/jzkk720/pacgate-mcp:0.3.16` | pacgate-api MCP bridge (29 tools incl. DOCX redlines) | `python:3.12-slim` |
| `ghcr.io/jzkk720/deer-flow-frontend-pacgate:0.3.16` | deer-flow Next.js research UI | `node:22-alpine` |
| `ghcr.io/jzkk720/ocr-service:0.3.16` | PaddleOCR extraction service | `python:3.12-slim` |

### 8.2 Data flow

1. Attorney opens `http://localhost:8089` → nginx → pacgate-api (landing)
2. Attorney goes to `/research/` → nginx → deer-flow (research workspace)
3. deer-flow calls pacgate-api for matter memory + document storage
4. deer-flow calls Ollama for model inference
5. Attorney goes to `http://localhost:8182` → qm (co-working workspace)
6. qm agent calls `pacgate-qm` CLI → pacgate-api (workflow execution)

### 8.3 What's NOT in any image (client data)

- `./data/tenants/{tenant_id}/` — matters, documents, memory
- Postgres data volume — metadata database
- `.env` — secrets
- qm `.env` — signing keys + bridge credentials

### 8.4 Reference documents

| Document | Audience | Location |
|---|---|---|
| This guide | Cubecloud engineer (on-site install) | `deploy/SETUP-AND-OPERATIONS.md` |
| Deployment Guide | Cubecloud engineer (build reference) | `deploy/DEPLOYMENT-GUIDE.md` |
| User Manual | Attorneys (day-to-day usage) | `deploy/USER-MANUAL.md` |
| Client README | Client IT (quick start) | `deploy/client-bundle/README-client.md` |
| Chinese client PDF | Client IT / on-site install (ZH) | `docs/SETUP-AND-OPERATIONS-ZH.pdf` |
| Architecture Diagrams | Technical reference | `deploy/ARCHITECTURE-DIAGRAMS.md` |
| Architecture Plans | Architecture memo | `deploy/PLANS.md` |