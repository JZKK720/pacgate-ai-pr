# DEFECT: laya was wired, reachable, and invisible to every agent

**Status:** fixed 2026-11-29
**Severity:** medium - no capability was broken, but a shipped capability was
unreachable in practice
**Surface:** `deploy/client-bundle/deer-flow-skills/*/SKILL.md`,
`deploy/qm-pacgate/sandbox/skills/pacgate-workflow/SKILL.md`,
`scripts/run-all-checks.ps1`

## The report

> "deerflow in chat cannot locate Laya as service nor tool"

Every layer checked out. The service ran healthy. `pacgate-mcp` advertised
`pacgate_clause_risk`, `pacgate_clause_flags` and `pacgate_route_language` (29
tools total). deer-flow reached `pacgate-mcp` over HTTP 200 from inside its own
container and got all three back in `tools/list`. A call through the adapter
returned `available: True, risk: high`.

So "cannot locate" was not a connectivity or wiring fault. **It was a naming and
guidance fault.**

## Root cause: nothing told the agent the capability existed

Two independent gaps, each sufficient on its own.

### 1. Zero mentions in every skill the agent reads

The five seeded deer-flow skills are the agent's operating instructions for legal
work. `en-contract-review` says "produce a clause-by-clause risk table" and never
names a clause tool. Measured across all seeds:

| skill | mentions of `laya`, `clause_risk`, `clause_flags`, `route_language` |
| --- | --- |
| `en-contract-review` | 0 |
| `en-nda-review` | 0 |
| `cn-contract-review` | 0 |
| `cn-nda-review` | 0 |
| `matter-scoping` | 0 |

The same was true of all three qm sandbox skills. The tools were in the model's
tool list, competing with ~50 others, with nothing selecting them for the task
they exist to serve.

### 2. The model-facing name is not the server's name

The MCP server advertises `pacgate_clause_risk`. deer-flow's adapter prepends the
server name (`mcp/tools.py`: `prefix = f"{server_name}_"`), so the **model** sees:

```
pacgate_pacgate_clause_risk
```

Calling the wire name directly against MCP returns:

```
{"result":{"content":[{"type":"text","text":"Unknown tool: pacgate_pacgate_clause_risk"}],"isError":true}}
```

because that name does not exist server-side. The reverse holds for an agent that
writes the unprefixed name into a skill: the model never has a tool by that name,
so the call cannot be formed at all.

This is the established convention in the repo - the existing skills already use
`pacgate_pacgate_kb_search`, `pacgate_pacgate_list_workflows`. A skill that names a
tool wrongly is worse than a skill that says nothing, because it reads as
authoritative.

## Fix

A "calibrated second opinion" section in each of the four contract/NDA skills, in
the skill's own language, naming the model-facing tool with the double prefix and
stating:

- the four outcomes and what each means (`available: false`, low-confidence,
  `favored_party` abstention, `routing.model`);
- that a probability below `min_confidence` is **not** an answer;
- that for Chinese, `verdict_withheld: true` is a refusal, not a low-risk finding;
- that `unilateral_termination` did not separate one-sided from mutual clauses and
  must be treated as a prompt to read the clause;
- that the engine knows nothing about commercial context, so its "low" does not
  bind the lawyer;
- never to put a raw probability in a client-facing table.

The qm sandbox skill states plainly that **its CLI has no clause subcommand** and
that the tools are reachable only from deer-flow - so an agent does not spend a
turn discovering that by trial.

## Also fixed: the gate that should have caught the service regressing

`scripts/test-laya-tools.ps1` - 43 assertions covering baked weights, dual-form
abstention, the truncation guard and a live round-trip - was in **no** suite array.
`run-all-checks.ps1` never invoked it. A working guard nobody calls is the same as
no guard. Now registered in `$gates`, and it is safe on a machine that never opted
in: with no laya container it SKIPs the live block and exits 0, while an
existing-but-stopped container is a FAIL (the profile was enabled and the service
died).

## How to check

```
pwsh -NoProfile -File scripts\test-laya-tools.ps1          # 43 passed, 0 failed
pwsh -NoProfile -File scripts\run-all-checks.ps1           # must now list test-laya-tools
docker exec deer-flow python3 -c "..."                     # tools/list shows pacgate_pacgate_clause_risk
```

The naming rule in one line: **a skill names the tool as the MODEL sees it, which
is `<server>_<server-tool-name>`; the adapter strips one prefix before it reaches
the wire.**
