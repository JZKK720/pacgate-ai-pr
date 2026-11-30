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

**Recommendation: B.** The scheduler launches runs with no human watching. In a
matter-scoped legal deployment that is a *policy* decision, not a technical one,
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

**Escalated 2026-11-30 by measurement.** The question above was framed as a
network-boundary trade-off. It is not: `pacgate-mcp` authenticates with one
shared service identity that holds the **admin** role, and forwards that Bearer
token on every call without carrying the caller's identity. The sandbox's own
credentials are `bridge@pacgate-law.com`, an **attorney**. Attaching the sandbox
to the MCP server would therefore let attorney-scope code invoke admin-scope
tooling through an identity-laundering proxy, bypassing the role gates in
pacgate-api. See answer 2 in "Open questions" below. C is not merely the cheaper
option; A is unsafe until per-caller identity passthrough exists.

## Approaches for `entity_links`

**A. Build it now** exactly as the earlier programme sketched it: one migration,
a NER-to-link writer over the extractors we already run, and a
`PACGATE_GRAPH_RETRIEVAL=0`-gated retrieval booster.

**B. Write the migration and writer, leave retrieval dark.** Graph data
accumulates and is exportable later; the booster waits for evidence.

**C. Defer entirely** until retrieval quality is measurably the bottleneck.

**Recommendation: C, with A recorded as the design if it is ever justified.**
The programme itself called it "one migration + ~200 LOC", which is the estimate
for the *easy* half; the retrieval booster is the part that touches answer
quality, and no measurement currently shows a problem it would solve. Building a
graph we do not query is the same trap as enabling the scheduler and claiming
delivery.

## The deliverable that prevents a repeat

**`scripts/test-upstream-features.ps1`**, registered in `run-all-checks.ps1`.
For each capability it asks the running stack a question whose answer is
observable, not merely a config read:

- scheduler: is the config accepted, do the tables exist, does the gateway report
  the poller started
- subagents: is `max_total_per_run` readable and within range through the config
- plugin platform: does the settings validator accept a contribution
- OpenViking: which `account_store.provider` is live, and does it answer
- qm MCP: is `pacgate-mcp` resolvable from qm core (expected: no, until decided)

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

**Verdict: no, and the network boundary is the wrong thing to be arguing about.**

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

Connecting the sandbox to pacgate-mcp would not give it a new network path. It
would give it **privilege escalation through an identity-laundering proxy**: the
attorney-scope sandbox would invoke MCP tools that execute as admin. The entire
attorney/admin separation that pacgate-api enforces, and that the bridge account
exists to preserve, would be bypassed by one network attach.

That is why this is not a "trust statement" decision. It is a latent defect with
a known trigger, and the answer is to keep the boundary and, separately, to fix
the identity model if MCP parity is ever wanted: per-caller token passthrough
rather than one shared service account.

Note for the record: the sandbox already reaches pacgate-api through
`pacgate-qm` as itself, which is the correct shape. It does not need MCP.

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

