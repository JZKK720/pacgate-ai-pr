# DEFECT: an entire gate assertion sat inside a trailing comment

**Status:** fixed 2026-11-29
**Severity:** high - the guard reported green while the defect it existed to catch
was live
**Surface:** `scripts/test-cross-stack-credentials.ps1`, section C3
**Found by:** noticing C3 printed its header and then *nothing at all* - not a
pass, not a fail, not a skip - before C4.

## What the output looked like

```
C3  OpenViking data-API key is the right KIND for the running service
C4  the client key authenticates to OpenViking /mcp
  [PASS] pacgate : /mcp accepted OPENVIKING_API_KEY (HTTP 200)
```

No `[PASS]`, no `[FAIL]`, no `[SKIP]` between the two headers. Every other
section emitted at least one line. That asymmetry is the signal.

## Root cause

Line 316 of the script was **2,128 characters long** and read, in shape:

```powershell
Write-Host 'C3  OpenViking data-API key is the right KIND ...' -ForegroundColor Cyan  # 2026-11-25 (OpenViking 0.5.x). This check used to require #   OPENVIKING_API_KEY == OPENVIKING_ROOT_API_KEY # ... (2,022 more chars, all commented) ... } }
```

Everything after the first `#` was a comment. The `$ovChecked = 0`, the
`foreach`, the `Assert`/`Write-Pass` calls - all of it - were text inside one
comment. The line executed as a single `Write-Host` and nothing more.

Proven by executing the line in isolation and then looking for its variables:

```
C3  OpenViking data-API key is the right KIND for the running service
ovChecked defined? False
pair defined? False
```

## Why it mattered

The rule C3 encodes is that an OpenViking client key must be an **account-scoped
USER/SERVICE key**, never the ROOT key. OpenViking 0.5.x refuses ROOT keys on
data APIs with:

```
-32001 "ROOT API keys cannot access tenant-scoped data APIs in api_key mode."
```

Because the body never ran, a deployment holding only the ROOT key stayed green
here - and that is exactly what the qm sandbox path was doing. C4 could not catch
it either: C4 probes `OPENVIKING_API_KEY`, which was a valid service key, while
the broken value was the one handed to the sandbox under the misleading name
`FLY_RESIDENT_ENV_OPENVIKING_ROOT_API_KEY`.

The two failures compounded: the sandbox was given the ROOT key (403 on every
`ov-*` call) and the guard that should have objected was silently dead.

## Fix

The body was rewritten as real code (36 executable lines replacing the tail of
the comment). It now emits, per file:

```
[PASS] pacgate : OPENVIKING_API_KEY (tag ...) is an account-scoped key, not the root key
[PASS] pacgate : OPENVIKING_API_KEY matches OPENVIKING_SERVICE_KEY (one principal per lane)
[warn] qm : OPENVIKING_SERVICE_KEY absent - cannot confirm one principal per lane
```

The stale remediation footer, which told the operator to set
`OPENVIKING_API_KEY` **equal to** `OPENVIKING_ROOT_API_KEY` (the inverted rule),
was corrected in the same edit.

## Red-check

Setting `OPENVIKING_API_KEY` to the ROOT key value in `deploy/client-bundle/.env`
now fails with exit 1:

```
[FAIL] pacgate : OPENVIKING_API_KEY IS the root key (tag B747CA3FCA7C). OpenViking 0.5.x
       refuses root keys on /mcp, so every ov-* call fails with -32001.
[FAIL] pacgate : OPENVIKING_API_KEY (tag B747CA3FCA7C) differs from OPENVIKING_SERVICE_KEY
FAIL: 2 credential problem(s) across the two stacks.
```

Before the fix the same mutation produced no output and exit 0.

## How to catch this class again

A gate that prints a header and then no result line is broken, not quiet. The
mechanical detector is a scan for source lines over ~700 characters that contain
code before a `#` - the shape a commented-out block collapses into. That scan
found no other instance in `scripts/*.ps1`.

Worth checking whenever a gate's output looks suspiciously short.
