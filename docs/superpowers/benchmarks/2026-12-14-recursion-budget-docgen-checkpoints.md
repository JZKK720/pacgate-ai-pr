# Benchmark record: recursion ceiling, token budget, docgen, checkpoint store

**Date:** 2026-12-14
**Release under test:** v0.3.24, revision `893fc2ea9884`, all 8 images public and deployed
**Why:** these are the numbers behind "recursion vs budget" and "why is the store 15.9 GB".
Measured on this box, not asserted from configuration.

## 1. Token cost per LLM call is FLAT (~30 KB), not growing

From `runs`, grouped by `llm_call_count`, over runs since 2026-12-12:

| run | calls | total tokens | tokens/call |
| --- | --- | --- | --- |
| c261908a | 1 | 17,161 | 17,161 |
| 225c6cd1 | 13 | 276,165 | 21,243 |
| 93957abf | 49 | 1,344,546 | 27,440 |
| e84ff2c6 | 95 | 2,903,928 | 30,568 |
| aa0c544e | 81 | 2,427,457 | 29,969 |
| 1bd84447 | 112 | 3,298,813 | 29,454 |
| 3ca40333 | 113 | 3,520,622 | 31,156 |
| f26b3927 | 113 | 3,483,923 | 30,831 |

Cost per call settles at ~29,500-31,200 and **stays there** from 13 calls to 113.
History does not accumulate in the prompt, so the floor is a fixed system prompt plus
tool schemas. This is what makes the budget arithmetic linear and predictable.

## 2. RECURSION is the binding ceiling; the budget has headroom it never uses

- `recursion_limit: 2000`, ~14.5 graph super-steps per LLM call -> **~138 calls**
- `token_budget.max_tokens: 6,000,000`, ~30,800 tokens/call -> **~195 calls**

Capped runs, and how much budget they actually spent before dying:

| run | calls | tokens | % of 6M |
| --- | --- | --- | --- |
| 828728d7 | 146 | 4,383,553 | 73.1% |
| d1c8532c | 132 | 4,126,932 | 68.8% |
| fe4e23bf | 136 | 4,072,264 | 67.9% |
| 46748eac | 132 | 4,048,052 | 67.5% |
| 763e6226 | 130 | 4,021,399 | 67.0% |

Every one died at two-thirds of the budget or less. **The budget is not the wall.**

## 3. The deepest SUCCESSFUL run justifies the 6M choice

| run | calls | tokens | tokens/call |
| --- | --- | --- | --- |
| 25df5cfe | 148 | 4,489,981 | 30,338 |
| 3c79ff68 | 141 | 4,444,754 | 31,523 |
| c101b5b4 | 144 | 4,158,885 | 28,881 |

The deepest success used 4,489,981 - **74.8% of 6M**. A 4M cap would have killed it; a
5M cap would have left 11% margin, which is a coin flip rather than headroom. 6M is
correct. Note 148 calls is *above* the ~138 recursion allowance, so a deeper build may
need `max_recursion_limit` raised to 3000 - it is server-clamped, no code change.

## 4. Docgen: 8 of 8 delivered

`test-document-generation-e2e.ps1 -FailureRateRuns 8` -> **20 passed, 0 failed,
8 of 8 DELIVERED** (generate_docx in `tools_used` AND a document row exists). Each run
produced a real 3 KB+ OOXML package with the CJK sample intact (`项目概况表`).

## 5. The 15.9 GB store is REDUNDANT SNAPSHOTS, and pruning keeps every thread

`checkpoint_channel_mode: full` means every row is a WHOLE SNAPSHOT. Decoding the
newest row of 2fd5e02f shows it already carries the complete conversation (45 messages
plus every state channel), so the 23,055 older rows repeat state it holds.

| thread | rows | now | keep newest 100 |
| --- | --- | --- | --- |
| 2fd5e02f | 23,056 | 5,935.5 MB | 30.6 MB |
| 3f239fab | 16,564 | 2,702.1 MB | 26.0 MB |
| 8bf6665a | 16,106 | 2,469.4 MB | 24.1 MB |
| 4508edab | 9,385 | 1,625.3 MB | 22.3 MB |

All 30 threads, newest 100 rows each: **15,623.9 MB -> 387.4 MB, 15,236.5 MB
reclaimed**. No thread and no message is lost. `auto_vacuum` is 0, so without a VACUUM
the freed pages are never returned - which is why a 15.9 GB file can hold so little live
data. `scripts/prune-checkpoints.ps1` does prune+VACUUM and is a dry run by default.

## 6. WAL is bounded

`wal 0 MB, truncate busy=0, wal_autocheckpoint 1000 pages`. The earlier 680.8 MB WAL was
a high-water mark that never truncated, and SQLite documents the cost: read time is
proportional to WAL size, paid by every reader. That is the mechanism behind the
chat-page 500s (15 concurrent reads per page load), not recursion.

## 7. End-to-end state at the time of this record

| check | result |
| --- | --- |
| `test-legal-journey.ps1` | PASSED, 20 assertions, all 11 lanes |
| `test-recursion-budget.ps1` | 27 passed, 0 failed (live clamp: 99999->3000) |
| `test-document-generation-e2e.ps1 -FailureRateRuns 8` | 20 passed, 8/8 delivered |
| `test-wal-ceiling.ps1` | WAL bounded, truncate busy=0 |
| `smoke-full-stack.ps1` | 28 passed, 0 failed, 2 cannot-check |
| `test-mcp-tool-surface` / `-argument-paths` / `-repair-hints` | 6 / 22 / 28 passed |
| `test-stack-version-coherence.ps1` | 18 passed |
| `test-qm-currentness.ps1` | current, 0 warnings |

## What was NOT measured

- No load test of concurrent chat users against this store.
- Docgen soak covers ONE workflow step shape, not multi-step workflows.
- The 500 investigation used the access log, not APM traces; the cold-start window is
  inferred from container `StartedAt` vs log timestamps.
- `prune-checkpoints.ps1 -Delete` was NOT executed - only its dry run was verified.

## ADDENDUM 2026-12-14 (later): the load test WAS run, and it changes the ranking

The concurrent-read measurement was done after this record was written. Result:

| concurrency | p50 | p95 |
| --- | --- | --- |
| 1 | 4,851 ms | 4,902 ms |
| 4 | 6,446 ms | 6,562 ms |
| 8 | 8,863 ms | 10,427 ms |
| 16 | 17,591 ms | 17,966 ms |

Reads serialize rather than scale, and p95 crosses 10 s at 8 readers - past where a
gateway timeout kills the request. **That is the mechanism behind the 647 500s.**

Cause, isolated by A/B on the SAME file with the SAME query:

| thread | rows | read |
| --- | --- | --- |
| 2fd5e02f (pruned to 100) | 100 | **19.5 ms** |
| 3f239fab (unpruned) | 16,564 | **3,151 ms** |

**161x, from row count alone.** So pruning is the primary fix, and it is worth more than
any index change. A composite index was tested and did NOT remove the temp B-tree.

Practical warning: mutating this file through Docker Desktop's Windows bind mount is
prohibitively slow. Deleting 23k rows ran >81 minutes without finishing; `VACUUM INTO`
was still writing at 12.6 GB after ~50 minutes. Budget HOURS for the prune, with the
stack stopped, not minutes.

