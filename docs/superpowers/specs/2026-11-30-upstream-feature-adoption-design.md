# Adopting the upstream features we never enabled

**Date:** 2026-11-30
**Status:** Awaiting review. No code changed yet beyond documentation.
**Scope:** deer-flow 2.2.0, qm 0.1.20, OpenViking 0.5.6, pacgate-api / pacgate-mcp.
**Supersedes:** the "not doing" list in §6.4 of
`2026-11-24-bundle-upgrade-and-harness-graph-review.md`, for the items below.

## Why this exists

`v0.3.0` shipped three version bumps and no feature adoption. The reason is
written into the upgrade documents themselves: §6.4 deferred eight capabilities
by decision, and the programme's own definition of done
(`AIPC-0.3.0-E2E-VERIFICATION.md`) was never written, so nothing measured what
did and did not arrive. This document closes that gap by ruling on each of the
eight against measured evidence rather than re-reading the earlier verdicts.

The premise behind "resolve these eight" was that all eight were withheld. They
were not. Measured on 2026-11-30 against the running stack:

| # | Item | What the earlier record implied | What is actually true |
|---|---|---|---|
| 1 | `scheduler` | Not done | **Config only.** Fully wired into the gateway; DB tables already exist; frontend page already ships |
| 2 | `agent_teams` | Not done | **Not a gap.** No `agent_teams` exists upstream. Subagents are live at 6 delegations/run by default |
| 3 | `plugin platform` | Not done | **Config only.** Ships; we load no extensions yet |
| 4 | `leader_lease` / multi-instance | Not done | **Not applicable.** Guards IM channel connections; we deploy zero channels |
| 5 | OpenViking postgres stores | Not done | **Config only.** Provider ships; we are on the `file` default |
| 6 | `entity_links` graph layer | Not done | **Real build.** Absent, as described |
| 7 | AG-UI trial endpoint | Not done | **Real build.** Absent, as described |
| 8 | qm MCP adapter | "`QmConfig` has no `mcp` key" | **That record is stale.** qm 0.1.20 ships a full MCP stack. The blocker is network isolation plus qm's private-address refusal |

So the work is four config decisions, two non-gaps, one network question and two
projects. That ordering drives everything below.

## Goals

1. Enable what is already shipped and costs nothing but a config line, with a
   gate proving each capability is reachable (not merely configured).
2. Replace the "was it done?" ambiguity with a written, dated verdict per item.
3. Only build (`entity_links`, AG-UI) where a measured problem justifies it.

## Non-goals

- Chasing parity with upstream for its own sake. A capability we cannot justify
  for a single-node, matter-scoped law-firm deployment stays off, in writing.
- Multi-instance. `leader_lease` exists to coordinate several gateways holding
  the same IM connection. We run one gateway and no channels.
- Re-litigating the third-party repo verdicts (plan 035). Univer, AG-UI as a
  framework, OpenIntelligentUI remain rejected for the reasons recorded there.

## Anti-goals

- **Turning a config flag on and calling the feature delivered.** The earlier
  failure was exactly this: an upgrade that ran, reported green, and shipped
  nothing. Every item below needs a reachability check, which is why the new
  gate is deliverable 1 and not an afterthought.
- Enabling the scheduler before deciding whether unattended runs are safe for
  matter data.
- Widening the qm network boundary to reach pacgate-mcp without a written
  trust statement, because qm's sandbox runs untrusted code.

## Constraints (measured, 2026-11-30)

- `SchedulerConfig` already exists and is wired: `app/gateway/app.py` starts the
  poller, the enqueue worker and the stop bound. Defaults are
  `enabled=False tool_enabled=False multi_instance=False poll=5s lease=120s`.
- The live DB already carries `scheduled_tasks`, `scheduled_task_runs`,
  `scheduled_task_events`, `channel_leases`, `extension_execution_leases`;
  alembic is at `0048_extension_execution_leases`. No migration is needed.
- `SchedulerConfig(**{...})` accepts `enabled=True tool_enabled=True` against our
  config shape. Verified by constructing it in the image venv.
- The frontend already ships `/workspace/scheduled-tasks/page.tsx` and
  `core/scheduled-tasks/*` (cron, run-history, events, hooks). Nothing to build.
- `SubagentsAppConfig` is live with `max_total_per_run=6` (range 1-50). There is
  no `agent_teams` symbol in the image.
- `AccountStoreConfig.provider` ∈ `file | mysql | redis_mysql | postgres`,
  default `file`. Postgres params are `user, password, database, host, port,
  maxsize, connect_timeout, sslmode, sslrootcert, sslcert, sslkey`; `user` and
  `database` are required. Our `ov.conf` has no `account_store` key.
- `PRIVATE_NETWORK_ALLOWED_ORIGINS` is set to exactly
  `http://host.docker.internal:11434`. `pacgate-mcp` is not resolvable from
  `qm-pacgate-core` or from the sandbox: qm core is on `qm-pacgate` and
  `qm-net-sandbox-*`, pacgate-mcp is on `pacgate-ai-bundle_default`.
- No `channels:` block in our config and an empty `channels/` directory.
- No `entity_links` table, writer or retrieval flag anywhere in the repo.

## Approaches for the scheduler (the one item with real design choices)
**A. Enable it (config only).** Add a `scheduler:` block and turn the frontend
page on. Cheapest, and reuses everything upstream built.

**B. Enable it behind a separate deployment profile.** Scheduler off in the
client bundle, on only where an operator opts in, mirroring how `laya` and the
qm `view` profile are handled.

**C. Leave it off and delete the frontend page.** Honest if unattended runs are
unacceptable for matter data, but throws away working software.

**Recommendation: B.** The scheduler launches runs with no human watching. In amatter-scoped legal deployment that is a *policy* decision, not a technical one,
and policy differs between a dev box and a client AIPC. A profile keeps it
available where wanted, absent where not, and still proves reachability. It is
also the pattern `laya` already established, so operators are not learning a
second mechanism.

## Approaches for qm to pacgate-mcp

**A. Join the bundle network.** Attach qm core to `pacgate-ai-bundle_default` so
it can resolve `pacgate-mcp` by name.

**B. Reach pacgate-mcp over the published host port.** `pacgate-mcp:8000` is not
published; `nginx :8089/pacgate/` fronts pacgate-api, not the MCP server. This
would require publishing the MCP port, which is a larger exposure.

**C. Leave qm disconnected.** The qm sandbox already has `pacgate-qm`, the
purpose-built CLI that reaches pacgate-api over `host.docker.internal:8089`.
That is the supported path today, and it works.

**Recommendation: C for now, A only with a written trust statement.** qm's
sandbox runs untrusted code; giving that network reachability to the MCP server
extends what a compromised sandbox can call. The CLI path already covers the
document and memory flows, so the MCP adapter buys tool-catalogue parity rather
than a missing capability. Record the verdict; revisit if a concrete workflow
needs it.

**Updated 2026-11-30: A is now the target, but only behind prerequisite (3).**
Measuring the identity path showed qm already attests the calling principal
(`x-qm-actor` on every `callTool`), so parity is reachable without laundering
admin authority - provided pacgate-mcp is changed to honour that header first.
See "Turning all eight into e2e round trips" §8 for the ordered blockers. The
network trade-off described above is real but secondary; the identity ordering
is what makes this safe.

## Approaches for `entity_links`

**Superseded 2026-11-30** by measurement in "Turning all eight into e2e round
trips" §6: the sanitized corpus already carries stable, value-derived placeholder
tokens that span multiple documents in a matter, so the join key exists and this
is no longer a from-scratch build. The options as originally considered:

**A. Build it now** exactly as the earlier programme sketched it: one migration,
a NER-to-link writer over the extractors we already run, and a
`PACGATE_GRAPH_RETRIEVAL=0`-gated retrieval booster.

**B. Write the migration and writer, leave retrieval dark.** Graph data
accumulates and is exportable later; the booster waits for evidence.

**C. Defer entirely** until retrieval quality is measurably the bottleneck.

**Recommendation now: B, revised.** Materialise links from the tokens already in
`kb_chunks` (no NER run, no new extraction), leave the booster behind the flag,
and turn the flag on only when the cross-document round trip passes. The old
recommendation (C) rested on the join key being absent, which it is not.

## Turning all eight into e2e round trips

The constraint for this revision: every item must become a **true feature with a
round trip the gate suite can observe**, not merely a config value that is set.
That reframes the work. A "round trip" here means: create state through the
product's own surface, let the system act, observe a durable result, and assert
the result is the one the capability promises. Below, per item, is what that
round trip is and what stands between us and it.

Two items moved category on closer inspection. `agent_teams` is not absent: it
ships as **durable subagent batches**, and the live gateway is already answering
`GET /api/threads/{id}/subagent-batches` with 200. `entity_links` is not a build
from nothing either: the sanitized chunks already contain value-derived
placeholder tokens that span several documents in the same matter, which is the
join entity_links was meant to create.

### 1. scheduler

**Round trip.** `POST /api/scheduled-tasks` with a cron that fires in ~60s and a
prompt that needs no tools, then poll `GET /api/scheduled-tasks/{id}/runs` until
a run reaches a terminal status, and assert the run produced an assistant message.

Routes confirmed in the image (`app/gateway/routers/scheduled_tasks.py`):
create, list, get, patch, pause, resume, preview-cron, plus per-thread listing.
Tables confirmed present. Frontend page confirmed present.

**Blockers, in order.**
1. No `scheduler:` block in our config. One block:
   `enabled: true`, `tool_enabled` per the guardrail decision below.
2. `guardrails.enabled` and `token_budget.enabled` both default false. Unattended
   runs must not be able to call `pacgate_reset_sanitization` (destructive) or
   spend unbounded. Both must be enabled **before** the scheduler, not after.
3. The e2e needs a deterministic clock. A cron of `* * * * *` with
   `poll_interval_seconds: 5` makes it fire inside a normal gate run; anything
   less frequent makes the gate slow and flaky.

**Decision taken:** the scheduler stays behind an opt-in profile in the client
bundle, enabled in the e2e/test profile. The round trip is proven on every suite
run; a client machine gets it only if the firm opts in.

### 2. agent_teams (durable subagent batches)

**Round trip.** Create a batch of N trivial items through the batches API, let
the worker drain it, then `GET /api/threads/{id}/subagent-batches` and assert
every item reached `succeeded`, with per-item results readable.

**Current state.** The routes exist and answer 200 on the live gateway. The
service is wired in `app.py` lifecycle.

**Blocker.** `SubagentBatchesConfig.enabled` defaults to **False**, so
`set_subagent_batch_submitter` is never called and `subagent_batches_available`
stays False. The routes answer, but no worker drains a submitted batch. One
config key plus a worker-capacity check.

### 3. plugin platform

**Round trip.** Ship a trivial extension (a no-op `install(registry, config)`),
install it, load the gateway with it in `plugins:`, and assert three things: it
appears in the extension inventory, its `install` was called exactly once, and a
contribution it registers is visible through the host API.

**Current state.** The platform is complete: `ExtensionSpec` requires `use`
(`module:install`), supports `required`, `table_prefix` for its own migrations,
and `host_access`. Install tooling (`uv`) is present in the image.

**Blocker.** We load no extensions, so nothing proves the platform works. This
is the cheapest of the eight to prove and the easiest to keep proven: a
pacgate-owned extension that contributes one harmless capability is a real
round trip, not a stub.

### 4. leader_lease / multi-instance

**Round trip.** Two gateway processes contend for one lease, one wins, and a
simulated loss of the winner's lease causes the survivor to take over and emit
`RUN_ERROR_LEASE_LOST` for the interrupted work.

**Current state.** `channel_leases` and `extension_execution_leases` migrations
are applied (alembic 0048). The lease config model exists. But it is scoped to
**channel** connections, and we deploy zero channels.

**The honest problem.** There is no no-vendor channel in the image (the only
integration shipped is Lark, which needs credentials and a network path we do not
have). Proving this round trip requires either a synthetic channel implementation
we write, or running two gateways against a fake channel.

**Decision taken:** prove the lease **mechanism** rather than a vendor channel:
a two-process contention test against `extension_execution_leases`, which is the
same lease primitive, is vendor-free, and is the layer that would matter if this
deployment ever ran two gateways. Document that the channel-scoped variant is
inapplicable, and keep the mechanism proven.

### 5. OpenViking postgres stores

**Round trip.** Point OpenViking at Postgres, create an account (or a task),
restart the service, and assert the record survives the restart and is readable
from the database directly.

**Current state.** `account_store.provider` accepts `postgres`; the implementation
exists at `openviking/server/account_stores/postgres.py` and needs
`user`/`database` plus host/port. `task_store` postgres exists separately at
`openviking/service/task_store_postgres.py`.

**Blocker.** Our `ov.conf` has no `account_store` key, so we run the `file`
default. One config block, pointing at `pacgate-db`. Two cautions: this is a
**startup-only** selection, and a rollback means restoring the file store, so it
needs the same rehearsed-migration treatment as the 0.5.6 runbook.

**Decision taken:** worth proving precisely because it makes the store
survivable and inspectable - the current file store is the reason a lost volume
loses keys. Prove it against a scratch tenant on the existing Postgres, not by
migrating the live root keys, until the rehearsal is written.

### 6. entity_links

**Round trip.** Ask a question whose answer sits in document A, where the
connecting entity appears in document B, and assert the chunk from A is returned
and cites the shared entity.

**Current state, measured.** This is much closer than the earlier verdict said.
The sanitized corpus already carries placeholder tokens of the form
`[PERSON_39526E39E4DE3B3D]`, `[ORG_…]`, `[LOCATION_…]`, `[USCC_…]`, derived from
the value under a per-matter HMAC, so they are **stable across documents**. On
this box, several already span multiple documents in one matter:
`[PERSON_67832CE470F44F6C]` appears in **5** documents,
`[LOCATION_599E651709A4B32E]` in **4**, `[USCC_05BDD2C3420F2BBA]` in **4**,
`[ORG_39E905C61CBADF01]` in **4**.

That means the join key exists and is already populated. `document_spans` holds
1636 rows but `label` is NULL on all of them, so spans are the wrong source; the
tokens in `kb_chunks.content` are the right one.

**Revised scope.** This is no longer "migration + NER writer + booster". It is:
- an `entity_links` **view or table** materialised from
  `(matter_id, token, document_id, chunk_id)` using the existing token regex -
  no new extraction, no NER run;
- a **retrieval booster** that expands a query's tokens to their sibling chunks;
- the flag, default off, so the graph path can be compared against the baseline.

The earlier "deferred-by-evidence" ruling was right about the *precision* failure
(pgvector neighbours) being unrelated. It was wrong to treat entity data as
missing. The data is there; what is missing is a query that uses it.

**Decision taken:** build it, because the evidence changed. Guard it behind
`PACGATE_GRAPH_RETRIEVAL=0` and require the round trip above to pass before it is
turned on.

### 7. AG-UI endpoint

**Round trip.** Drive one pacgate run through the AG-UI endpoint, decode the SSE
event stream with the official client, and assert the terminal event carries the
assistant message and that CJK content survives intact.

**Current state.** Neither the Python SDK (`ag-ui-protocol`) nor any frontend
package is installed, but PyPI is reachable from `pacgate-mcp`, and the SDK was
already proven to encode a pacgate-shaped run correctly (plan 035 §3 P3).

**Blockers and the honest caveat.** Two plan-035 objections survive and must be
documented, not papered over: the HTTP-SSE binding has no `Last-Event-ID`
resumption, and interrupts are terminal-run plus resume. So the round trip
proves **interoperability**, not parity with our WebSocket resume. That is a real
and defensible goal ("another agent client can drive us") as long as nobody
reads it as replacing the existing transport.

**Decision taken:** build the single flag-gated endpoint as a new
`/api/agui/run` route, prove it with the SDK client, and keep the existing
WebSocket path untouched.

### 8. qm MCP adapter

**Round trip.** From inside a qm sandbox, call a pacgate MCP tool, and assert the
call succeeded **as the sandbox's own attorney principal**, with an admin-only
tool refused.

**Current state, and the finding that changes the design.** qm 0.1.20 ships the
whole stack, and critically it **already attests the calling principal**:
`headersFor()` builds `x-qm-actor` plus `x-qm-actor-aliases` and sends them on
every `callTool`/`listTools`. The server-side flag is `attestActor`, and it is
suppressed when `credentialScope === "per-user"`.

So the identity problem I raised is solvable **on our side**: pacgate-mcp must
honour `x-qm-actor` and act as that principal instead of always using
`admin@pacgate-law.com`. That is a change to our MCP server, and it is the only
way to grant MCP parity without laundering admin authority.

**Blockers, in order.**
1. Network: attach `qm-pacgate-core` (and the sandbox) to the bundle network, or
   publish the MCP port. Attaching the network is the smaller change, and it is
   mechanically simple: `pacgate-ai-bundle_default` is a plain compose bridge
   network, so qm declares it as `external: true` and joins it, exactly as it
   already does for `qm-pacgate` and `qm-pacgate-coredata`. No service on the
   bundle side has to move.
2. Add `pacgate-mcp` to the qm allowlist (`PRIVATE_NETWORK_ALLOWED_ORIGINS`)
   because it resolves to a private address.
3. **pacgate-mcp must verify and honour `x-qm-actor`** - map it to a pacgate
   principal and issue calls as that principal. Without this, step 1 is the
   privilege-escalation defect described above.
4. Register the server via qm's admin MCP CRUD with `attestActor: true`.

**Decision taken:** this is the most work and the highest risk of the eight. It
should come last, and it must not be started before (3) lands, because landing
(1) and (2) first would create exactly the escalation path we are trying to
avoid.

## The deliverable that prevents a repeat

**`scripts/test-upstream-features.ps1`**, registered in `run-all-checks.ps1`.
For each capability it runs the round trip defined above and asserts an observed
result, not a config value:

- scheduler: create a task, wait for a terminal run, assert an assistant message
- subagent batches: submit N items, drain, assert all `succeeded`
- plugin: install the sample extension, assert inventory + install-count + one
  visible contribution
- lease: two-process contention on `extension_execution_leases`, assert one
  winner and takeover on loss
- OpenViking: write through Postgres, restart, assert the record survives
- entity_links: cross-document query returns the sibling chunk and cites the token
- AG-UI: SDK client decodes the SSE stream, terminal event carries CJK content
- qm MCP: sandbox calls a tool as its own attorney principal, admin tool refused

Exit 2 (CANNOT CHECK) when a profile was never enabled, per the house convention.

This is the missing guard. The suite could not previously detect a non-delivery
because every gate asked "does what we built still work", never "is what we paid
for actually reachable".

## Open questions for the owner

Answered below by measurement on 2026-11-30, because the owner was unavailable
and each answer is observable rather than a preference. Each records what would
overturn it.

### 1. Are unattended scheduled runs acceptable against matter data?

**Verdict: not with the current configuration.** Three measured facts decide it.

- `guardrails.enabled` defaults to **False** and we have no `guardrails:` block.
  There is no pre-execution risk gate: nothing inspects a tool call before it
  runs. The `typesafe` provider exists and fails closed, but it is unwired.
- `token_budget.enabled` defaults to **False** and we set nothing. An unattended
  run has **no spend cap**. The scheduler bounds concurrency
  (`max_concurrent_runs=3`, `max_concurrent_runs_per_user=2`), queue wait
  (`queue_timeout_seconds=3600`) and runs-per-owner, but nothing bounds cost per
  run.
- The scheduler dispatches **ordinary runs**. It does not consult the
  sanitize/egress layer, and `pacgate_reset_sanitization` is reachable and
  destructive: it returns a published document and its chunks to `pending`,
  removing reachability for the duration. It is role-gated to admin/partner, and
  the MCP service account is `admin@pacgate-law.com`, so a scheduled run
  reaching that tool would succeed.

What that means in practice: an unattended run can burn unbounded tokens on a
single-node box with one Ollama runner slot, and can un-publish a document with
no human in the loop. Neither is catastrophic (reset is recoverable by
re-sanitizing, and it fails closed on access), but both are policy choices that
belong to the firm, not defaults.

**What would make it acceptable**, and therefore the guardrails to require
before enabling:

1. `guardrails.enabled: true` with `fail_closed: true` and a provider whose
   `allowed_tools` excludes `pacgate_reset_sanitization` and
   `pacgate_rescan_residue`. The denial reason should read as policy, not error.
2. `token_budget.enabled: true` with a `max_tokens` sized to the measured
   per-run cost on this hardware. Warn at 0.8, hard stop at 1.0.
3. Scope scheduled tasks to matters whose owner has opted in, not "any matter".

Until those three exist, the profile stays off by default.

### 2. May the qm sandbox ever call `pacgate-mcp` directly?

**Verdict: yes, but only after pacgate-mcp honours the attested caller. Not
before.** The ordering is the whole answer.

The decisive measurement: `pacgate-mcp` authenticates with **one shared service
identity**, `admin@pacgate-law.com`. Its docstring says so directly: it logs in
with `PACGATE_API_EMAIL`/`PACGATE_API_PASSWORD` and forwards that Bearer token on
**every** call. It does not carry the caller's identity.

The sandbox runs as `bridge@pacgate-law.com`, verified in the live container env,
whose role is **attorney**. This is deliberate and already documented: an earlier
fix reverted an attempt to make the bridge reuse the deployment identity, with the
reasoning that "the sandbox runs model-directed tool calls, so it gets its own
attorney-scoped credential rather than the deployment's own principal".

Admin-only operations are role-gated in pacgate-api. `role_may_restore` (restore),
`role_may_approve` (approve), and the sanitize-reset gate all require `admin` or
`partner`. Today the sandbox's own calls to those are correctly refused.

Attaching the sandbox to pacgate-mcp **as it stands** would not give it a new
network path. It would give it **privilege escalation through an
identity-laundering proxy**: attorney-scope code invoking MCP tools that execute
as admin, bypassing the separation the bridge account exists to protect.

**What makes it safe.** qm already attests the caller: `headersFor()` in
`mcp-tool-service.ts` builds `x-qm-actor` plus `x-qm-actor-aliases` and sends
them on every `callTool` and `listTools`. So the fix is on our side - pacgate-mcp
must verify that header and act as that principal. Once it does, the sandbox
gets attorney-scope MCP calls and the admin gates keep holding.

Note for the record: the sandbox already reaches pacgate-api through
`pacgate-qm` as itself, which is the correct shape. MCP parity is an addition,
not a repair.

### 3. Is there a retrieved-answer failure today that `entity_links` would fix?

**Verdict: no, and the two ideas address different errors.**

The measured retrieval failure is **precision**: pgvector returns `top_k`
least-distant chunks for any query, so a gibberish query came back looking like
an answer. That was fixed on 2026-11-09 by `shares_no_term()`, which suppresses a
result set in which no chunk contains a query term, making the caller's
`no_match` branch reachable. A gate pins that behaviour, including that the branch
returns an empty list rather than merely existing.

`entity_links` proposes **recall through entity expansion**: 1-hop traversal from
an entity the query mentions. Different error, opposite direction. Adopting it
would not have prevented the failure we measured. The corpus is small enough that
recall is not yet the binding constraint (382 chunks, 224 documents on this box),
so there is also no volume argument for it.

There is, however, a **recall risk the graph would have masked**: `shares_no_term`
requires at least one chunk to share a literal term with the query. A
semantically correct answer that shares no term ("termination for convenience"
against a clause reading "may end this agreement at will") is suppressed by that
guard. That is a real, testable limitation, and the honest fix is a lexical
fallback when the vector path is suppressed, not a graph layer.

**Closes as deferred-by-evidence.** It reopens when either is demonstrated:
(a) a query where the correct chunk exists and ranks below `top_k` (a recall
failure), or (b) a matter large enough that exhaustive similarity stops being
adequate. Neither is shown today.

## What is left to the builder

- The exact profile name and switch spelling for the scheduler, and whether
  `tool_enabled` follows `enabled` or is separately opt-in per client.
- The gate's exit semantics on a machine where a profile was never enabled
  (2 = CANNOT CHECK is the house convention; SKIP with a printed reason may fit
  better for an opt-in capability).
- Whether `entity_links` is dropped from the plan entirely or kept as a recorded
  design behind the two reopening conditions above.
- Whether per-caller identity passthrough for pacgate-mcp is worth building. It
  is the only route to giving qm MCP parity without laundering admin authority,
  and it is a change to the MCP server, not to qm.

