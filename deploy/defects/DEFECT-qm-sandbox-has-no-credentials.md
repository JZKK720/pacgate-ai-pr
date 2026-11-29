# DEFECT: a qm sandbox can never reach pacgate-api or OpenViking

**Status:** fixed 2026-11-29
**Severity:** high for the qm co-work lane; no impact on the rest of the stack
**Surface:** `deploy/qm-pacgate/patch/local-sandbox.ts` (new),
`deploy/qm-pacgate/compose.qm.yaml`, `scripts/audit-qm-bootstrap.ps1` §3c
**Verified:** 2026-11-29, on the live 0.3.0 stack, through the mounted module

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

## The fix

`patch/local-sandbox.ts` is restored — upstream's own file plus one block in
`provision()`, mounted read-only over `/app/src/sandbox/local-sandbox.ts`.

`provision()` is the single point that builds the handle every exec path reads:
`run()` shells out `export K=V` from `handle.env`, and process sessions do the
same. Forwarding there reaches both without touching either.

```ts
const residentEnv: Record<string, string> = {};
const RESIDENT_PREFIX = "FLY_RESIDENT_ENV_";
for (const [key, value] of Object.entries(process.env)) {
  if (!key.startsWith(RESIDENT_PREFIX)) continue;
  const name = key.slice(RESIDENT_PREFIX.length);
  if (name && value && value.trim() !== "") residentEnv[name] = value;
}
const env =
  Object.keys(residentEnv).length || (provOpts?.env && Object.keys(provOpts.env).length)
    ? { ...residentEnv, ...(provOpts?.env ?? {}) }
    : undefined;
```

A turn-supplied `provOpts.env` wins on collision: it is more specific than a
deployment default. Nothing is logged — the values are secrets and a log line is
one careless edit away from printing them.

Also fixed in the same change: the compose comments claiming the patch was
"removed" and that `QM_CORE_CONTAINER` replaced it. That was true of the patch's
*original* job and false of its only irreplaceable one.

## Verified, through the mounted module, no harness

```
$ node src/sandbox/__final.ts     # createLocalSandbox -> provision -> run
ID       = qm-sbx-final-proof-cd031f
ENV KEYS = 8 keys
WORKFLOWS= [ { "category": "archive_collection", ...
OVSEARCH = "Found 1 item(s): ... viking://user/pacgate-service/memories/events/...
```

Eight keys arrive — `PACGATE_API_URL`, `PACGATE_API_EMAIL`,
`PACGATE_API_PASSWORD`, `OPENVIKING_URL`, `OPENVIKING_ROOT_API_KEY` (bound to the
SERVICE key), `OPENVIKING_API_KEY`, `OPENVIKING_ACCOUNT`, `OPENVIKING_USER`.
`FIRECRAWL_API_KEY` is forwarded too but is empty on this machine, so the loop
skips it by design.

The first real `qm-sbx-sandbox-<uuid>` was created by this run — before it, none
had ever existed, which is why every earlier "missing sandbox container" report
was accurate.

## Regenerating the patch when the qm pin moves

The file is upstream's source, so a qm bump must regenerate it:

```
docker cp <new-core>:/app/src/sandbox/local-sandbox.ts deploy/qm-pacgate/patch/local-sandbox.ts
# then re-apply the "Pacgate: forward the deployment's sandbox credentials" block
```

`audit-qm-bootstrap.ps1` §3c fails if the mount, the `FLY_RESIDENT_ENV_` read, or
the `provOpts?.env` precedence goes missing — so a regeneration that forgets the
block is caught, not shipped. Red-checked by deleting the block (26 → 25).

## Why not upstream

`FLY_RESIDENT_ENV_*` is our prefix. Upstream reads `connectorEnv`, built at turn
time from the credential catalog; it has no deployment-wide env channel for a
local backend. Contributing a reader would need an upstream decision about which
env a sandbox may see, which is the same question this patch answers locally.

## How to check

```
pwsh -NoProfile -File scripts\audit-qm-bootstrap.ps1      # §3c must be 21/21
docker exec qm-pacgate-core env | findstr FLY_RESIDENT     # variables exist...
docker exec qm-pacgate-core sh -c "grep -c RESIDENT /app/src/sandbox/local-sandbox.ts"  # ...but nothing reads them
```
