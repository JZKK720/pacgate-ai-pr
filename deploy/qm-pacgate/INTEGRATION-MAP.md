# qm-pacgate integration map

Evidence-backed. Every claim cites `path:line`. Written after discovering two real
defects by reading the files rather than trusting the documentation — the docs
disagreed with the code in both cases.

## 1. What qm is, and how it is deployed

`deploy/qm-pacgate/` is a **separate deployment definition** for the QM
co-working workspace. It is tracked in git; the runtime copy under
`deploy/client-bundle/qm-pacgate/` is gitignored (`.gitignore:62`) because `qm`
writes generated files into its deployment directory.

Bootstrap: `deploy/client-bundle/setup-qm.ps1`. It checks Node 24+/npm/Docker,
stages the deployment, runs `npm ci`, generates five signing secrets, prompts for
the admin email and the Pacgate bridge service account, writes `.env`, runs
`qm check`, then `qm sandbox build` (`setup-qm.ps1:120-166`).

It deliberately does **not** run `qm up` — the operator verifies config first
(`setup-qm.ps1:14`).

## 2. Topology — qm does NOT join the main stack's network

This is the single most important structural fact, and it is easy to assume wrong.

| Stack | Compose file | Network |
| --- | --- | --- |
| Main (pacgate-api, deer-flow, nginx, openviking, db, ocr) | `deploy/client-bundle/compose.prod.yaml` | `client-bundle_default` |
| qm (core, pg) | `deploy/qm-pacgate/compose.qm.yaml` | `qm-pacgate`, declared `external: true` |

> **Corrected 2026-11-29.** This table used to list the qm 0.1.4 topology
> (web-ui, portal, auth, admin, mailpit). Upstream 0.1.18 collapsed six services
> into `core`; the sandbox is not a compose service and never was — see §3.
> `core` is now the single front door on 8182.

There are **zero** references to `client-bundle` in `compose.qm.yaml`. qm reaches
the main stack only through **published host ports** via
`host.docker.internal`:

| qm needs | Address | Main-stack publish | Verified |
| --- | --- | --- | --- |
| pacgate-api (metadata, workflows) | `http://host.docker.internal:8089/pacgate` (`qm.config.jsonc:75`) | nginx `8089:80` (`compose.prod.yaml:151`) | ✅ matches |
| OpenViking (memory) | `http://host.docker.internal:1933` (`qm.config.jsonc:76`) | openviking `1933:1933` (`compose.prod.yaml:139`) | ✅ matches |
| Ollama (model inference) | `http://host.docker.internal:11434/v1` (`qm.config.jsonc:63`) | Windows-native Ollama | ✅ |
| qm core (from sandboxes) | `http://host.docker.internal:8180` (`compose.qm.yaml:53`) | qm's own `8180:8080` | ✅ |

**Consequence worth knowing:** because the coupling is by host port, changing a
published port in `compose.prod.yaml` silently breaks qm's sandbox tools. Nothing
validates that agreement today. The `/pacgate` path prefix matters too: nginx
routes root `/` to the deer-flow frontend, so qm's sandbox tools must use
`/pacgate` or they reach the frontend instead of the API (`compose.qm.yaml:60-63`
records this as the `7528e49` fix).

## 3. The sandbox — what qm agents can actually do

The sandbox is **not a compose service**. `compose.qm.yaml` declares only `core`
and `pg`; a sandbox is created lazily per turn by
`orchestrator/sandboxes.ts → sandbox.provision()` and named
`qm-sbx-sandbox-<uuid>`. It never appears in `docker ps` for the `qm-pacgate`
project, which is the expected state and not a missing service.

### How to see one, and why `docker ps` keeps looking empty

A sandbox carries **no `com.docker.compose.project` label** — verified on a live
container 2026-11-29:

```
$ docker ps -a --filter "name=qm-sbx-label-demo" --format '{{.Names}} project=[{{.Label "com.docker.compose.project"}}]'
qm-sbx-label-demo-2ad4c2 project=[]
```

Its labels are `qm.sandbox=1`, `qm.scope=<scope>`, `qm.org=<org>`, `agent_env=dev`.
So both of the obvious ways to look are wrong:

| command | result | why |
| --- | --- | --- |
| `docker compose -f compose.qm.yaml ps` | 2 containers | compose only knows what the file declares |
| `docker ps --filter name=qm-pacgate-` | 2 containers | the sandbox is named `qm-sbx-*`, not `qm-pacgate-*` |
| `docker ps -a --filter label=qm.sandbox=1` | **the sandboxes** | the label is the only membership test |

There is also normally **nothing to see**: a sandbox exists only after a turn that
uses an exec tool, and upstream *parks* it (`stop -t 2`, not `rm`) unless
`teardown` is called with `destroy`. A stack where no qm agent has yet run a tool
correctly reports zero sandboxes.

### Seeing them inside the stack

`sandbox-view` (profile `view`) prints the live sandbox list so the stack itself
answers the question:

```
cd deploy/client-bundle/qm-pacgate
docker compose -f compose.qm.yaml --profile view up -d sandbox-view
docker logs -f qm-sandbox-view
```

It is **profile-gated**, so a default `up` does not add it, and it is named
`qm-sandbox-view` — deliberately *outside* the `qm-pacgate-` prefix, because
`install.ps1` counts that prefix to decide whether qm is up and a viewer inside it
would inflate the count.

### Why the sandbox itself is not a compose service

This is the design decision, not an omission. A compose service joins the project's
default network (`qm-pacgate`), which pg is on; compose cannot attach a service to a
network created later at runtime. Measured on a live sandbox 2026-11-29:

```
sandbox -> qm-pacgate-pg    : gaierror  (cannot even resolve it)
sandbox -> qm-pacgate-core  : reachable  (core joined the sandbox network)
```

That isolation is what lets core hand untrusted sandbox code a docker socket and
machine credentials. Core enforces it with `net.ipv4.ip_forward=0`, because joining
two networks would otherwise make it a router between them. Making the sandbox a
stack member would dissolve the boundary the whole design rests on.

Core **joins** the sandbox's private network (`network connect`), so the two must
not be able to route between themselves. That is why `compose.qm.yaml` sets
`sysctls: net.ipv4.ip_forward: 0` on `core` — with forwarding on, core would be a
router from the sandbox to `qm-pacgate`. The sysctl is a Docker safe-list entry
and is accepted unprivileged.

`sandbox-local/Dockerfile` builds on the platform's stock sandbox-base image and
adds two tools plus the skills under `sandbox/skills/`. The image tag is
`LOCAL_SANDBOX_IMAGE`, and it is now **published by CI** as
`ghcr.io/jzkk720/qm-pacgate-sandbox-local:<release>` — the same workflow that
publishes the bundle images. `setup-qm.ps1` pulls it and only builds locally when
the pull fails (air-gapped machine, or a release that did not publish it).

The wrapper used to exist only as a machine-local tag, which made it the one part
of the stack a fresh AIPC could not pull.

| Tool | Binary | Purpose |
| --- | --- | --- |
| `pacgate-qm` | `pacgate_qm.py` | bridge back to pacgate-api |
| `firecrawl-qm` | `firecrawl_qm.py` | web search |

| Skill | |
| --- | --- |
| `pacgate-workflow` | |
| `pacgate-workflow-reference` | |
| `firecrawl-web` | |

The sandbox image is machine-local and rebuilt with
`npm run sandbox:local:build` (`scripts/qm-sandbox-fingerprint.ps1` detects when
`sandbox/` has changed but the image has not, which is otherwise silent).

**How sandbox credentials are supplied is the subtle part, and it was broken.**

`qm.config.jsonc` carries only `"secretEnv": { "core": { "ADMIN_GRANTS": ... } }`.
It no longer carries the seven sandbox values, because the `sandbox` block that
held them was retired in 0.1.18. Upstream 0.1.18 does **not** read
`FLY_RESIDENT_ENV_*` from `compose.qm.yaml` — that convention was invented by the
local-sandbox patch, which 0.1.18 made unnecessary and which was deleted. The
`docker run` that creates a sandbox passes no `-e` flags at all, and the sandbox
image bakes no `PACGATE_*`/`OPENVIKING_*` env. So every `pacgate-qm` call inside a
sandbox fails with `PACGATE_API_URL is required`.

For the OpenViking half specifically, the key must be the **SERVICE** key.
OpenViking 0.5.x answers the ROOT key with HTTP 403 on data APIs:

```
"ROOT API keys cannot access tenant-scoped data APIs in api_key mode.
 Use a user/admin API key for data access..."
```

Measured 2026-11-29 from both `qm-pacgate-core` and a sandbox container:
ROOT -> 403, `OPENVIKING_SERVICE_KEY` -> 200. deer-flow already sends the service
key, so the recall lane worked there and hid the sandbox failure.

## 5. The deer-flow ↔ QM ↔ OpenViking loop

Three services, two directions, memory as the shared substrate:

1. **deer-flow** (research) reads OpenViking for matter memory via
   `deer-flow-extensions-config.json`, which is rendered from a template by
   `install.ps1` and mounted read-only (`compose.prod.yaml:67`).
2. **qm** (collaboration) reaches both pacgate-api and OpenViking over host ports,
   and its sandbox tools (`pacgate-qm`, `firecrawl-qm`) call them during agent runs.
3. **OpenViking** serves both. Keys are not interchangeable: the ROOT key can
   administer the instance but is refused (403) on tenant-scoped data APIs, and
   the SERVICE key (`OPENVIKING_SERVICE_KEY`, sent as `X-API-Key`) is what
   `/mcp` accepts for data operations. `compose.qm.yaml` feeds the service key
   to the sandbox as `FLY_RESIDENT_ENV_OPENVIKING_ROOT_API_KEY` (the sandbox
   bridge reads that variable name; the value is deliberately the service key).
   Verified live 2026-12-03: `initialize` and `tools/list` (27 tools) on
   `http://host.docker.internal:1933/mcp` and on `http://openviking:1933/mcp`
   both returned 200 with the service key, from both qm-core and the mounted
   deer-flow MCP config.

The loop is therefore: qm agent → `pacgate-qm` tool → `/pacgate/` on nginx →
pacgate-api; and qm agent → `firecrawl-qm` / ov-* → OpenViking for recall and
persistence.

## 6. GAPS AND RISKS — ranked by client impact

### FIXED in this pass

**G1 — `setup-qm.ps1` claimed to stage the deployment but never did.** The header
said "Copies qm-pacgate/ to the target directory" and `.gitignore` described the
runtime copy as "staged by setup-qm.ps1", but no `Copy-Item` existed. A fresh
machine hit `qm-pacgate directory not found` at the default path, and a client
engineer was told to copy manually with no stated source. Now stages from the
tracked `deploy/qm-pacgate`, excluding `.env` so a re-run cannot destroy generated
secrets, and fails loudly if the source is absent. Guarded by
`scripts/audit-qm-bootstrap.ps1`.

**G2 — the generated `.env` omitted five required values.** compose substitutes an
**empty string** for an unset `${VAR}`, so these fail late and obscurely:

| Missing | Consequence |
| --- | --- |
| `POSTGRES_PASSWORD` | `DATABASE_URL` becomes `postgres://postgres:@pg:5432/qm` — empty password, no default in compose (`compose.qm.yaml:52`) |
| `OPENVIKING_SERVICE_KEY` | the ov-* sandbox tools cannot authenticate to `/mcp` (ROOT is 403 on tenant-scoped data APIs; the bare app key is not accepted) |
| `OPENVIKING_API_KEY` | legacy fallback for older sandbox envs; not the data-plane key |
| `FIRECRAWL_API_KEY` | `firecrawl-qm` tool unusable |
| `AUTH_ALLOWED_EMAILS` | who may sign in is undefined |

Now generated: `POSTGRES_PASSWORD` is randomly generated; the OpenViking and
Firecrawl keys are read from the main bundle's `.env`, which `install.ps1` already
produced — they must match because qm talks to the **same** OpenViking instance.

**G3 — the workflow's GHCR namespace was inferred, not pinned.** A `v0.1.*` tag
pushed on origin would have published to `ghcr.io/jzkk720/*`, a namespace nothing
pulls from: a release that succeeds, publishes nowhere useful, and leaves clients
on the old image with no error. Now a committed `GHCR_NAMESPACE: pacgate-ai`
constant with a warning if the resolved namespace is not the pinned one, guarded by
`scripts/test-workflow-namespace.ps1` (13 assertions, including that all 8 compose
pins agree).

### OPEN — not fixed here

**R1 — host-port coupling is unvalidated.** qm hardcodes `8089`, `1933`, `11434`,
`8180`. If any published port in `compose.prod.yaml` changes, qm's sandbox tools
break silently. Nothing checks the agreement. *Suggested fix: extend
`audit-qm-bootstrap.ps1` to parse both files and assert the ports line up.*

> **CLOSED.** `audit-qm-bootstrap.ps1` section 4 now parses the published ports
> from `compose.prod.yaml` and qm's `host.docker.internal:<port>` references, and
> asserts agreement in BOTH directions: a port qm reaches that is not published,
> and a documented port qm stops reaching. The second is the quieter failure -
> qm silently loses a capability. `11434` (Ollama) is explicitly carved out as
> host-native and never asserted against compose.
>
> The expected set is NAMED in the script rather than derived from the config.
> Deriving it meant the coupling could be REMOVED rather than broken - deleting
> the `OPENVIKING_URL` line left nothing to iterate and the check stayed green. A
> mutation test caught that; `scripts/test-qm-mutations.ps1` is the regression
> guard.
>
> Not hypothetical: this dev box publishes nginx on **8081** while qm hardcodes
> `8089`. An AIPC following the documented compose file is consistent; a
> remapped one is not, and nothing warned.

**R2 — qm is outside the update path.** `install.ps1 -Update` does not touch qm:
it does not rebuild the sandbox, restart qm containers, or update
`deploy/client-bundle/qm-pacgate`. The repo refresh does update the tracked
`deploy/qm-pacgate/`, but the **runtime copy** in the bundle is a separate
directory that nothing re-stages. So a qm config change reaching a deployed
machine requires re-running `setup-qm.ps1`. **This is the largest remaining gap in
the "unattended update" goal** — plan 014 covers the main stack and reports qm
sandbox drift, but does not deliver qm changes.

> **CLOSED by plan 014 step 7f.** `install.ps1 -Update` now re-stages the runtime
> config from the tracked source, comparing CONTENT rather than mtimes (a git
> checkout rewrites mtimes on identical bytes, which would report every file as
> changed and bury the real one). `.env` is excluded so generated secrets
> survive; `node_modules`, `.generated` and `*.bak.*` are excluded; runtime-only
> files are never deleted; no container is restarted, so the R4 contention cannot
> be triggered. Tests: `scripts/test-qm-restage.ps1` (13/13).
>
> The change still needs a qm restart, which is printed rather than performed.
> That is deliberate - see R4 and the user-visible nature of the co-working
> stack.

**R6 — the drift detector inspects a different file than qm executes.**
`qm-sandbox-fingerprint.ps1` resolves its config as
`<repoRoot>/deploy/qm-pacgate/qm.config.jsonc` — the TRACKED file — while qm
actually RUNS the runtime copy in `deploy/client-bundle/qm-pacgate/`. So the
recorded `sourceFingerprint` and the pinned digest are written to one file while
the executing config is another, and the check can report `CURRENT` while the
config in play is an older revision.

> **Mitigated, not eliminated.** Step 7f converges the two on every `-Update`, so
> after an update they hold the same bytes and the detector's answer is
> meaningful. But the tool still reads the tracked file, so a machine that has
> not run `-Update` can still get a confident answer about the wrong file.
> Recorded here rather than silently patched: pointing the tool at the runtime
> copy would break `-Write` for a developer working in the repo, and it needs a
> decision about which file is authoritative rather than a quick edit.

**R3 — no recorded sandbox fingerprint on any machine.** `qm-sandbox-fingerprint.ps1`
reports `NOT_RECORDED` until someone rebuilds the sandbox, repins the digest, and
runs `-Write`. Honest, but it means the sandbox's provenance is currently
unverifiable on both AIPCs.

**R4 — `compose.qm.yaml` and `qm up` can fight.** The header warns that bringing
the stack up with `docker compose -f compose.qm.yaml up -d` and *also* running
`qm up` in the same directory would contend for the same named volumes and
network. Both paths look valid to a new operator.

**R5 — local test box cannot run qm.** This dev box has no Node 24/npm qm
deployment present, so none of the above was verified by executing qm — only by
reading its configuration and comparing it against the main stack's published
ports. The port comparisons were done against the real compose files, but
"the addresses agree" is not the same as "the loop works end to end".
