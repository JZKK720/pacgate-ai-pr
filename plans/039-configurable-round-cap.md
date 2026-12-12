# Plan 039: Make the per-step tool-round cap configurable and raise it above what the docgen skill requires

> **Executor instructions**: Follow this plan step by step. Run every verification
> command and confirm the expected result before moving to the next step. If
> anything in the "STOP conditions" section occurs, stop and report — do not
> improvise. When done, update the status row for this plan in `plans/README.md`.
>
> **Drift check (run first)**:
> `git diff --stat 480154d..HEAD -- pacgate-ai/crates/pacgate-agent/src/lib.rs pacgate-ai/crates/pacgate-api/src/main.rs deploy/client-bundle/deer-flow-skills/deliverable-docx/SKILL.md`
> On any in-scope change, re-read "Current state" before proceeding.

## Status

- **Priority**: P1
- **Effort**: M
- **Risk**: MED
- **Depends on**: none (plan 038 touches the same file and is independent)
- **Category**: bug
- **Planned at**: commit `480154d`, 2026-12-12

## Why this matters

The docgen skill instructs the model to spend **~15-25 tool calls** building a
branded DOCX, and to give up past 40. The executor that runs that step permits
**10**.

```
deploy/client-bundle/deer-flow-skills/deliverable-docx/SKILL.md:464
  Total budget for a branded DOCX with figures and a TOC: aim for ~15-25 tool
  calls for the build itself. If you are past 40 and have no valid file, stop

pacgate-ai/crates/pacgate-agent/src/lib.rs:1024
  max_rounds: 10,
```

The guidance is unreachable by construction. A step that follows the skill to the
middle of its own stated range is silently cut off at round 10; `max_rounds_reached`
becomes `true` and the closing "summary" never happens, which is why capped runs look
like "a model that sometimes doesn't write anything".

This was masked until now because the current simple template
(`项目概况表编制`) needs only **3** rounds (measured: `tools_used: list_documents,
generate_docx, read_document`). The cap bites on the branded, figures-and-TOC path —
the one the skill is actually written for.

`max_rounds` is hardcoded in `AgentLoop::new`, never overridden in production, and
not readable from configuration. Every caller gets 10.

## Current state

- `pacgate-ai/crates/pacgate-agent/src/lib.rs` — `AgentLoop` struct and its
  constructor.
- `pacgate-ai/crates/pacgate-api/src/main.rs:291` — the single production
  construction site.
- `deploy/client-bundle/deer-flow-skills/deliverable-docx/SKILL.md:460-470` — the
  guidance this cap contradicts. **Read-only** reference; do not edit it.

`lib.rs:875-883`:

```rust
pub struct AgentLoop {
    pub router: Arc<LlmRouter>,
    pub dispatcher: Arc<ToolDispatcher>,
    pub tier: LlmTier,
    /// Maximum tool-call rounds before aborting (prevents infinite loops)
    pub max_rounds: u32,
}
```

`lib.rs:1018-1028`:

```rust
impl AgentLoop {
    pub fn new(router: Arc<LlmRouter>, dispatcher: Arc<ToolDispatcher>) -> Self {
        Self {
            router,
            dispatcher,
            tier: LlmTier::Main,
            max_rounds: 10,
        }
    }
```

`main.rs:291`:

```rust
let agent_loop = Arc::new(AgentLoop::new(router.clone(), dispatcher.clone()));
```

The loop that consumes it, `lib.rs:1201`:

```rust
for round in 0..self.max_rounds {
```

and the cap reporting, `lib.rs:1598-1610` (`max_rounds_reached: true` is set when the
loop exits with a pending tool call rather than a final answer).

Repo conventions:

- Configuration is read from the environment with a documented default. The exemplar
  is `ModelConfig` in `pacgate-ai/crates/pacgate-core/src/lib.rs:208-220`: a
  `pub const DEFAULT_*` value, a `pub const ENV_*` naming the variable, and a `pick`
  helper that falls back to the default rather than sending a blank downstream. Match
  that shape — constant, env name, fallback.
- A wrong env value must not crash the process; clamp it and log a warning. The same
  file's `pick` closure is the local precedent ("a blank override is not a model
  name"), and `scripts/test-recursion-budget.ps1` already asserts that the live stack
  falls back on a junk value rather than erroring.

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Compile | `cargo check --workspace` (in `pacgate-ai/`) | exit 0 |
| Crate tests | `cargo test -p pacgate-agent` | all pass |
| Suite-level contract | `pwsh -NoProfile -File scripts/test-recursion-budget.ps1` | `RESULT: 27 passed, 0 failed` |

## Scope

**In scope**:
- `pacgate-ai/crates/pacgate-agent/src/lib.rs`
- `pacgate-ai/crates/pacgate-api/src/main.rs`

**Out of scope**:
- `SKILL.md` — the guidance stays as written. It is the requirement; the cap was wrong.
- `recursion_limit` / `max_recursion_limit` in the deer-flow YAML. Those bound graph
  super-steps in a different engine and are already at 2000/3000. Changing them here
  would be a second, unrelated variable.
- Any provider-side `max_tokens` or the chat `token_budget`. Different ceiling.
- The 40-call "give up" instruction in the skill — do not encode it as a hard limit.

## Git workflow

- Branch: `advisor/039-round-cap`
- Conventional commits, e.g. `fix(agent): the round cap must not sit below what the skill asks for`
- Do NOT push or open a PR unless instructed.

## Steps

### Step 1: Add a documented default constant and env override

In `lib.rs`, above `AgentLoop::new`:

```rust
/// Maximum tool-call rounds per agent turn when nothing overrides it.
///
/// WAS 10. The `deliverable-docx` skill instructs the model to spend ~15-25 tool
/// calls on a branded DOCX (figures + TOC) and to give up past 40, so 10 made the
/// skill's own stated range unreachable: a step that followed the guidance was cut
/// off mid-build, `max_rounds_reached` fired, and the closing summary never ran.
/// 40 matches the point at which the skill itself says to stop and report.
///
/// Raise with PACGATE_AGENT_MAX_ROUNDS. A value that is not a positive integer is
/// ignored with a warning rather than failing the run.
pub const DEFAULT_MAX_TOOL_ROUNDS: u32 = 40;

fn max_rounds_from_env() -> u32 {
    match std::env::var("PACGATE_AGENT_MAX_ROUNDS") {
        Err(_) => DEFAULT_MAX_TOOL_ROUNDS,
        Ok(raw) => match raw.trim().parse::<u32>() {
            Ok(n) if n > 0 => n,
            _ => {
                tracing::warn!(
                    value = %raw,
                    fallback = DEFAULT_MAX_TOOL_ROUNDS,
                    "PACGATE_AGENT_MAX_ROUNDS is not a positive integer; using the default"
                );
                DEFAULT_MAX_TOOL_ROUNDS
            }
        },
    }
}
```

**Verify**: `cargo check --workspace` → exit 0.

### Step 2: Use it in the constructor

```rust
pub fn new(router: Arc<LlmRouter>, dispatcher: Arc<ToolDispatcher>) -> Self {
    Self {
        router,
        dispatcher,
        tier: LlmTier::Main,
        max_rounds: max_rounds_from_env(),
    }
}
```

Keep `max_rounds` a public field. Several tests construct `AgentLoop { … max_rounds: N }`
directly — verified at `lib.rs:2240`, `:2428`, `:2733`, `:2790`, `:2820`, `:2906`,
`:2940`, `:2989`. The field must stay assignable or those break. (Note `:2790` sets
`max_rounds: 10` as a struct literal, **not** as an assertion on the default — so it
is not evidence that 10 is contractual.)

**Verify**: `cargo test -p pacgate-agent` → all pass **without editing any existing
test**. If existing tests fail here, you changed the field's visibility or type — revert
that and re-run.

### Step 3: Unit tests for the env parsing

Add to the existing test module in `lib.rs`. Use `std::env::set_var` /
`remove_var` and restore the previous value in each test; tests in a crate share
process env, so hold a single `static ENV_LOCK: Mutex<()>` and take it in each test to
avoid interleaving:

1. `fn the_default_round_cap_matches_what_the_skill_asks_for()` — assert
   `DEFAULT_MAX_TOOL_ROUNDS >= 25` (the top of the skill's stated range), and that the
   constant is `40`. Comment why 25 is the floor.
2. `fn a_junk_round_cap_falls_back_to_the_default()` — set the var to `"banana"`,
   assert the function returns the default (not a panic, not 0).
3. `fn zero_falls_back_to_the_default()` — `"0"` is not a usable cap; assert default.
4. `fn a_valid_round_cap_is_honoured()` — `"80"` returns 80.

**Verify**: `cargo test -p pacgate-agent` → all pass, including 4 new tests.

### Step 4: Confirm the suite-level contract still holds

`test-recursion-budget.ps1` asserts recursion-limit behaviour including "junk falls
back to the default". Confirm your change did not disturb it.

**Verify**: `pwsh -NoProfile -File scripts/test-recursion-budget.ps1` →
`RESULT: 27 passed, 0 failed`.

Note: this gate runs against the **released** image, so it is evidence that you broke
nothing, not evidence that the new cap is live. The unit tests are the evidence for
the change itself.

## Test plan

- 4 unit tests in `lib.rs` covering default, junk, zero, and a valid override.
- Existing `AgentLoop { … }` struct-literal tests must pass untouched — they are the
  guard that the field stayed assignable.
- Pattern to follow: the existing tests around `lib.rs:2292` ("The max_rounds defect")
  already document why the cap matters; match their naming style.

## Done criteria

ALL must hold:

- [ ] `cargo check --workspace` (in `pacgate-ai/`) exits 0
- [ ] `cargo test -p pacgate-agent` exits 0 with 4 new tests
- [ ] `grep -n "max_rounds: 10" pacgate-ai/crates/pacgate-agent/src/lib.rs` returns nothing
- [ ] `grep -c "DEFAULT_MAX_TOOL_ROUNDS" pacgate-ai/crates/pacgate-agent/src/lib.rs` ≥ 3
- [ ] No existing test file was modified
- [ ] `git status` shows only the two in-scope files
- [ ] `plans/README.md` updated

## STOP conditions

Stop and report back if:

- The production construction site is not `main.rs:291` — there may be another
  `AgentLoop::new` caller that would get the new default unintentionally.
- Existing tests fail because they assert `max_rounds == 10` for a freshly constructed
  `AgentLoop`. Verified during planning: they do **not** — `:2790` sets it as a struct
  literal without asserting the default. If you nonetheless hit such an assertion,
  that is a real contract; report the test names instead of changing the default.
- You are tempted to also raise `recursion_limit` in the YAML. Do not — that is a
  different engine and a different unit (see Scope).
- Rust 1.94 (the Dockerfile toolchain) rejects `std::env::set_var` in a test context.

## Maintenance notes

- `PACGATE_AGENT_MAX_ROUNDS` is now a machine-level knob. If a client box sets it very
  high, a runaway loop costs wall-clock and tokens until `recursion_limit` /
  `token_budget` stops it. Those two ceilings remain the real guard; this one is a
  per-step anti-thrash bound.
- A reviewer should confirm 40 is justified by the skill text rather than by taste:
  the skill says "past 40 and have no valid file, stop". Setting the cap below the
  point where the guidance says to give up is the defect being fixed.
- Deferred: making the cap per-workflow (a TOC-only step needs fewer rounds than a
  figures-and-TOC step). One global default is enough until a workflow needs both.
