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

## What is left to the builder

- Exact profile name and switch spelling for the scheduler.
- Whether `tool_enabled` follows `enabled` or is separately opt-in per client.
- The gate's exit semantics on a machine where a profile was never enabled
  (2 = CANNOT CHECK is the house convention; SKIP with a printed reason may fit
  better for an opt-in capability).
- Whether the OpenViking `account_store` switch belongs in this release at all.
  Its only current benefit is shared key state across replicas, and we run one.
  It is listed here for a verdict, not because it earns one.

## Open questions for the owner

1. Are unattended scheduled runs acceptable against matter data, and under what
   guardrails (which tools, which matters, what spend cap)?
2. Is the qm sandbox ever allowed to call pacgate-mcp directly, accepting the
   network-boundary change?
3. Is there a retrieved-answer failure today that `entity_links` would fix? If
   not, item `entity_links` closes as deferred-by-evidence.
