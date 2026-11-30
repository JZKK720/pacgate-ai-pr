# DEFECT: deer-flow's WAL regrows past the gate threshold, and nothing checkpoints it

**Status:** open — operational, needs a scheduled checkpoint
**Severity:** medium — a large WAL is the precondition for `database disk image
malformed`, which made every thread creation return 500 on 2026-11-28
**Surface:** `deer-flow` checkpoint store (`/app/backend/.deer-flow/checkpoints.db`)
**Observed:** twice on 2026-11-30 alone (1,089 MB, then 587 MB)

## The symptom

`scripts/test-deer-flow-checkpoints.ps1` fails, correctly:

```
db 2,683 MB   wal 1,089 MB
[FAIL] the write-ahead log is 1088.6 MB (> 512 MB): checkpointing is not
       completing. A WAL this large is how 'database disk image is malformed'
       starts.
```

Nothing is corrupt. `wal_checkpoint(TRUNCATE)` returns `(0, 0, 0)` — no reader
blocking — and the file returns to 0 bytes with every row intact.

## Root cause: nothing runs a checkpoint

`scripts/repair-deer-flow-checkpoints.ps1` exists and is correct: it refuses to run
against a live deer-flow (a live reader is what causes `SQLITE_BUSY`), backs up,
truncates, and verifies. But:

| question | answer |
| --- | --- |
| Is it in the gate suite? | **No** — `run-all-checks.ps1` does not reference it |
| Is it scheduled anywhere? | **No** — only itself and the test reference the name |
| Does anything else checkpoint the WAL? | **No** — no `wal_checkpoint` on a timer |

So the only thing that ever truncates the WAL is a human reading the gate failure.
The gate is behaving as designed (it is a *detector*); the missing piece is a
*remedy on a schedule*.

deer-flow writes a checkpoint per agent turn, so the WAL grows with usage. Idle
traffic lets it sit at whatever size it reached; a busy afternoon pushes it past
512 MB and the gate goes red.

## Why truncation is safe while deer-flow runs

The repair script stops deer-flow because a live *reader* can hold the file and
make the truncate a no-op (`busy=1`). That is a constraint on WHEN it succeeds, not
a requirement to stop the service: `busy=0` means no reader is in the way, and
`TRUNCATE` then reclaims the file without touching a row.

Measured 2026-11-30, deer-flow up and serving (125 log lines in 5 minutes):

```
passive:  (0, 718, 718)   <- busy=0, frames already merged
truncate: (0, 0, 0)       <- reclaimed
-rw-r--r-- ... checkpoints.db-wal   587M -> 0
```

Rows were preserved; `PRAGMA quick_check` reports sound; thread creation still
returns 200.

## What to do

**Recommended: a scheduled passive truncate, not a forced one.**

A small job every 15–30 minutes that runs `PRAGMA wal_checkpoint(TRUNCATE)` and
does nothing when `busy=1` — the passive form never blocks a writer, so it cannot
degrade live traffic. Keep the gate as the alarm for the case where truncation
keeps failing (a genuine stuck reader), which is the state that actually precedes
corruption.

**Do not** silently auto-fix inside the gate. A gate that repairs what it measures
cannot report that the condition recurred, and the recurrence is the signal.

## Why this is not fixed here

Adding a scheduler touches deployment: a compose sidecar or a host task, and the
same job has to exist for both AIPC lanes. That is an installation decision, not
a code fix, and doing it inside a review-loop change would bundle an operational
policy with an unrelated feature.

## How to check

```
pwsh -NoProfile -File scripts/test-deer-flow-checkpoints.ps1
# PASS: "the WAL is within bounds (0 MB)"
```

To reclaim now without stopping deer-flow:

```bash
docker exec deer-flow python3 -c "
import sqlite3; c=sqlite3.connect('/app/backend/.deer-flow/checkpoints.db', timeout=45)
print(c.execute('PRAGMA wal_checkpoint(TRUNCATE)').fetchone()); c.close()"
```
