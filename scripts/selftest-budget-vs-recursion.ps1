# Self-test: the token budget must not bind BEFORE the recursion ceiling does.
#
# WHY THIS EXISTS (measured 2026-12-12). A live chat produced three consecutive
#   [TOKEN BUDGET EXCEEDED] ... (2,004,253 / 2,036,238 / 2,068,212 of 2,000,000)
# and then a stalled page with no output. Raising the budget was already tried once
# (commit 416a91c raised recursion_limit 1000 -> 2000 and added a 2M token budget in
# the same commit) and it did not help, because the two numbers are in DIFFERENT
# UNITS and nobody converted:
#
#   recursion_limit 2000 super-steps / 15.94 per turn  = ~125 agent turns
#   token_budget 2,000,000 / ~30,700 per turn           =  ~65 agent turns
#
# and a turn's ~30,700 is ~27,000 of SYSTEM PROMPT + 65 tool schemas (58 MCP + 7
# built-in), which summarization cannot reduce - it only removes messages. So the
# budget binds at roughly half the recursion allowance, and raising recursion alone
# can never move it. That is the "floor problem, not a budget problem" correctly
# identified elsewhere; this test makes the RELATIONSHIP enforceable instead of
# leaving it to whoever next edits either number.
#
# The invariant is about ORDER, not magnitude: whichever ceiling binds first
# determines when a run stops. If the budget binds first, the recursion raise was
# wasted and document builds abort mid-flight.
#
# EXIT: 0 = the budget does not bind before recursion, 1 = it does, 2 = cannot check.

[CmdletBinding()]
param([string]$ConfigPath)

$ErrorActionPreference = 'Stop'
if (-not $ConfigPath) { $ConfigPath = Join-Path $PSScriptRoot '../deploy/client-bundle/deer-flow-config.yaml' }

$script:failed = 0
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:failed++ }
function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green }

if (-not (Test-Path -LiteralPath $ConfigPath)) {
    Write-Host "CANNOT CHECK: $ConfigPath not found" -ForegroundColor Yellow
    exit 2
}

# Measured constants, named so a future change has one place to update.
#
# CORRECTED 2026-12-12 after an adversarial re-read. The earlier value was 15.94,
# taken from thread 46be0b39 (5165 nodes / 324 turns). That is super-steps per
# AGENT TURN, and this gate was multiplying it against CALLS. Two different
# quantities were being divided and the result looked authoritative.
#
# Re-derived from runs that ACTUALLY hit the ceiling, which is the only direct
# evidence: four `recursion_capped` runs stopped at 135-146 calls against
# recursion_limit 2000, i.e. ~14.5 super-steps per call. The difference matters:
# 2000 / 15.94 = 125, but 2000 / 14.5 = 138 - and the deepest SUCCESSFUL build on
# this box used 148 calls. So the gate's previous arithmetic understated how deep a
# run can actually go before recursion binds.
$SUPER_STEPS_PER_CALL = 14.5
$TOKENS_PER_CALL      = 30338   # mean over the deepest successful run (4,489,981 / 148)

$text = Get-Content -LiteralPath $ConfigPath -Raw

$rec = [regex]::Match($text, '(?m)^recursion_limit:\s*(\d+)')
$budget = [regex]::Match($text, '(?m)^token_budget:\s*\n\s*enabled:\s*true\s*\n\s*max_tokens:\s*(\d+)')

if (-not $rec.Success) { Write-Host '  [skip] no top-level recursion_limit in this config' -ForegroundColor DarkGray; exit 0 }
if (-not $budget.Success) { Write-Host '  [skip] no top-level token_budget in this config' -ForegroundColor DarkGray; exit 0 }

$recLimit = [int]$rec.Groups[1].Value
$maxTokens = [int64]$budget.Groups[1].Value

$callsAllowedByRecursion = $recLimit / $SUPER_STEPS_PER_CALL
$callsAllowedByBudget = $maxTokens / $TOKENS_PER_CALL

Write-Host ("  recursion_limit {0}  -> {1:N0} LLM calls" -f $recLimit, $callsAllowedByRecursion) -ForegroundColor DarkGray
Write-Host ("  token_budget {0:N0} -> {1:N0} LLM calls" -f $maxTokens, $callsAllowedByBudget) -ForegroundColor DarkGray

if ($callsAllowedByBudget -ge $callsAllowedByRecursion) {
    Pass ("the budget allows {0:N0} calls >= recursion's {1:N0}, so a run stops at the step limit rather than the budget" -f $callsAllowedByBudget, $callsAllowedByRecursion)
} else {
    Fail ("the budget binds at {0:N0} turns, BEFORE recursion's {1:N0}. A run dies at the budget with steps left, which is what 'raises recursion but still caps at ~65 turns' means" -f $callsAllowedByBudget, $callsAllowedByRecursion)
    Write-Host ("        Fix: max_tokens >= recursion_limit / {0} * {1:N0}, i.e. >= {2:N0}" -f $SUPER_STEPS_PER_CALL, $TOKENS_PER_CALL, [math]::Ceiling($callsAllowedByRecursion * $TOKENS_PER_CALL)) -ForegroundColor DarkGray
}

Write-Host ''
if ($script:failed -gt 0) {
    Write-Host 'RESULT: the token budget is the binding ceiling, not recursion.' -ForegroundColor Red
    exit 1
}
Write-Host 'RESULT: recursion is the binding ceiling.' -ForegroundColor Green
exit 0
