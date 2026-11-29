---
name: pacgate-workflow
description: Discover Pacgate workflows, bind the current QM scope to a Pacgate matter, read or write matter memory, and execute a workflow through the Pacgate API. Use when QM collaboration needs Pacgate legal workflows or Pacgate-backed matter memory.
---

Use `pacgate-qm workflows --search "<keywords>"` to discover candidate workflows.

Use `pacgate-qm workflow <workflow-id>` before execution when you need to inspect the workflow definition or steps.

Use `pacgate-qm ensure-matter --org-id <org> --channel-id <channel> [--channel-name "..."]` to create or reuse the Pacgate matter bound to the current QM scope.

Use `pacgate-qm memory-get ...` and `pacgate-qm memory-save ... --memory-json '{"key":"value"}'` to persist Pacgate matter memory for the same scope.

Use `pacgate-qm execute-workflow --workflow-id <id> --org-id <org> --channel-id <channel> [--channel-name "..."]` to run a Pacgate workflow inside the bound matter.

## Long-term memory (OpenViking)

Use `pacgate-qm ov-remember --content "<fact worth remembering>"` to store a durable memory (async extraction turns it into structured memories).

Use `pacgate-qm ov-search --query "<semantic query>"` to recall relevant memories, resources, and skills from past sessions.

Use `pacgate-qm ov-read --uri "viking://user/default/memories/<path>"` to read a specific memory document found via search.

Never store matter documents or confidential case files via ov-remember — those belong in Pacgate matter storage. OpenViking memory is for conversational context: decisions, preferences, and working knowledge.

Never fabricate workflow ids, matter ids, or Pacgate scope bindings. Query them first or provide the real QM scope identifiers.

## Clause risk: the local decision engine

Pacgate runs an optional local decision engine (laya). It answers typed questions and
returns a probability rather than generating prose, so its output is a number you can
act on and quote, not something to parse.

**This CLI has no clause subcommand.** The bridge exposes `pacgate-qm <command>` for
workflows, matters, documents and memory only. To reach the clause tools you need the
MCP server, which this sandbox cannot reach over the network. If a clause-risk
judgement is what the task needs, say so and hand it to a deer-flow reviewer, whose
`pacgate_clause_risk` and `pacgate_clause_flags` tools do reach it.

Use clause risk when the work is "is this specific clause dangerous", not "summarise
this contract". The engine judges one bounded clause; a whole document exceeds its
window.

What the two tools return:

- `available: false` - no laya service on this deployment. Not an error to retry.
- `answers.risk.choice` with `probabilities`. **A probability below `min_confidence`
  (default 0.55) is not an answer** - report "requires lawyer review" instead.
- Chinese text is graded by a **separately validated** path with
  `verdict_withheld: true` when the engine declines. That is a refusal, not a
  low-risk finding. Its recall is 0.86-1.00 at precision ~0.4, so roughly 2.5-3
  clauses are escalated per genuinely risky one - over-flagging is deliberate.
- `unilateral_termination` did not separate one-sided from mutual termination clauses
  in testing. Treat that flag as a prompt to read the clause, never as a finding.

The engine knows nothing about commercial context, bargaining power, or matter
memory. A clause it scores low may still be unacceptable. Keep the decision with the
lawyer, and never put a raw probability in a client-facing document.
