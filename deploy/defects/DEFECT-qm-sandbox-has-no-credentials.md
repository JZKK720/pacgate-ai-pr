# DEFECT: a qm sandbox can never reach pacgate-api or OpenViking

**Status:** environment fixed, code gap open (see "What is still broken")
**Severity:** high for the qm co-work lane; no impact on the rest of the stack
**Surface:** `deploy/qm-pacgate/compose.qm.yaml`, qm 0.1.18 sandbox provisioning
**Verified:** 2026-11-29, on the live 0.3.0 stack

## Symptom

Inside a provisioned qm sandbox, every bridge call fails:

```
$ pacgate-qm workflows
pacgate-qm: PACGATE_API_URL is required
```

The sandbox starts, `/usr/local/bin/pacgate-qm` is on `PATH`, and the tool cannot
find its own configuration.

## Root cause: the env bridge was deleted with the patch that provided it

`compose.qm.yaml` declares nine `FLY_RESIDENT_ENV_*` variables. Its own comment
says: *"the secrets and URLs the sandbox tools need live here as
FLY_RESIDENT_ENV_* variables instead."* That was true for qm 0.1.4, where a local
source patch supplied the reader. The deleted `patch/local-sandbox.ts` did:

```js
// Pacgate (verified 2026-10-05): FLY_RESIDENT_ENV_* exists in the core
// process env (compose.qm.yaml) but NOTHING in this core build reads it -
...Object.entries(process.env)
  .filter(([k, v]) => k.startsWith("FLY_RESIDENT_ENV_") && v && v.trim() !== "")
  .flatMap(([k, v]) => ["-e", `${k.slice("FLY_RESIDENT_ENV_".length)}=${v}`]),
```

Upstream 0.1.18 made `QM_CORE_CONTAINER` do that patch's job, so the patch was
deleted (commit `86e2783`) - **taking the only reader of `FLY_RESIDENT_ENV_*` with
it**. Upstream never had one. Verified against the running image:

```
$ grep -rl RESIDENT_ENV /app            # (no output)
$ grep -n -- "-e" /app/src/sandbox/local-sandbox.ts
10:#  ... sandbox-env.ts  (incidental)
13:#  ... docker-exec.ts  (incidental)
```

Neither hit is an env flag. The `docker run` upstream builds passes
`--add-host=host.docker.internal:host-gateway` and **no `-e` at all**. The sandbox
image bakes no `PACGATE_*`/`OPENVIKING_*` env either, and `qm.config.jsonc` now
carries only `"secretEnv": { "core": { "ADMIN_GRANTS": ... } }`.

So the variables in compose are, in 0.1.18, **inert documentation**.

## Second failure, independently fatal: the wrong OpenViking key

Even with env injected, `ov-search` returned 403:

```
pacgate-qm: OpenViking MCP 403 search: "ROOT API keys cannot access
tenant-scoped data APIs in api_key mode. Use a user/admin API key for data
access, or trusted mode for upstream identity assertion."
```

Measured from both `qm-pacgate-core` and a sandbox container:

| key | `/mcp` |
| --- | --- |
| `OPENVIKING_ROOT_API_KEY` | **403** |
| `OPENVIKING_SERVICE_KEY` | **200** |

`FLY_RESIDENT_ENV_OPENVIKING_ROOT_API_KEY` was bound to
`${OPENVIKING_ROOT_API_KEY}`. deer-flow's recall lane sends
`OPENVIKING_SERVICE_KEY` and kept working, so **one healthy lane hid the broken
one** - and the guard that should have caught the inversion was itself dead
(`DEFECT-gate-body-inside-a-comment.md`).

## What was fixed

- `compose.qm.yaml`: the sandbox key now resolves to `${OPENVIKING_SERVICE_KEY}`,
  with the measurement recorded in place.
- `setup-qm.ps1`: writes `OPENVIKING_SERVICE_KEY` into the qm `.env` (compose
  substitutes an empty string for an unset `${VAR}`, so the binding above would
  otherwise be blank), and warns separately when it is missing - a deployment
  with only the root key looks configured and fails every call.
- `audit-qm-bootstrap.ps1` §3c: asserts the six credential variables still exist,
  that the OpenViking one resolves to the SERVICE key, and that `setup-qm.ps1`
  writes it. Red-checked both ways.

Proven working with credentials supplied:

```
$ docker exec qm-sbx-final pacgate-qm workflows
[{"category":"archive_collection", ... 222 workflows

$ docker exec qm-sbx-final pacgate-qm ov-search --query 'sanctions screening' --limit 2
"Found 2 item(s): ... viking://user/pacgate-service/memories/events/..."
```

## What is still broken

**Core does not pass those variables into a sandbox.** A real qm turn would still
fail with `PACGATE_API_URL is required`, because the only mechanism that ever
injected them was the deleted patch. Restoring the behaviour needs a durable
carrier - either re-adding the forwarding at the point where core creates the
container, or expressing the sandbox env through a surface 0.1.18 actually reads.
Not attempted here: it changes how untrusted sandbox code receives machine
credentials, which deserves its own review rather than a same-day patch.

Until then the qm co-work lane works for the agent's own reasoning (model calls
go through core) but its **Pacgate tools and OpenViking memory are unavailable**.

## How to check

```
pwsh -NoProfile -File scripts\audit-qm-bootstrap.ps1      # §3c must be 21/21
docker exec qm-pacgate-core env | findstr FLY_RESIDENT     # variables exist...
docker exec qm-pacgate-core sh -c "grep -c RESIDENT /app/src/sandbox/local-sandbox.ts"  # ...but nothing reads them
```
