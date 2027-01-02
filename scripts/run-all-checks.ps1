# Run every local verification script and report a single pass/fail.
#
# THREE KINDS OF SCRIPT, and conflating them is a bug I hit on the first run:
#
#   GATES        exit 0 = pass, non-zero = a real failure. Nothing to interpret.
#   LIVE-STACK   exit 0 = pass, 1 = a real failure, 2 = CANNOT CHECK. Same
#   GATES        assertions as a gate, but they need the stack actually up, so 2
#                must NOT be read as a failure of the code. See below.
#   MEASUREMENTS exit code IS the answer. audit-aipc-update-coverage.ps1 exits 1
#                while plan 014 has open work, by design - that is it correctly
#                reporting "gaps remain", not a broken script. A measurement may
#                also exit 2 (CANNOT CHECK) when its own prerequisite is absent -
#                audit-deer-flow-patches.ps1 needs a gitignored deer-flow checkout -
#                and 2 is reported as SKIP, never as "open work remains".
#
# The first version put the measurement in the gate list, so this runner reported
# "1 of 9 SUITES FAILED" on a tree where nothing was broken. A runner that is red
# when nothing is wrong is a runner people learn to ignore - the same failure
# mode as the stale tools fixed earlier in this work. Measurements are now
# reported with their result and never fail the run; only GATES can.
#
# THE EXIT-2 CARVE-OUT, and why it is not a way to hide a failure: 2 specifically
# means "could not check". test-empty-extraction-gate.ps1 needs nginx, the API, the
# OCR service and credentials; on a developer's clean checkout none of that is
# running, and a red suite there teaches people to ignore the suite rather than to
# trust it. So 2 is reported as SKIP CANNOT CHECK and does NOT fail the run, while
# 0 and 1 keep their exact gate meaning - a real assertion failure is still red.
#
# This is a carve-out on the EXIT CODE, not on any assertion: nothing in this
# runner can turn an observed failure green. Both pre-existing scripts that
# already exit 2 (test-workflow-compose-wiring, test-handoff-command-safety) use
# it for the same class of "environment is wrong" error - no compose files found,
# no docs found - so the reading is consistent, and neither loses coverage.
[CmdletBinding()]
param(
    # Several gates build PDF fixtures INSIDE the ocr-service container (it is the
    # container that has PIL), so the release ocr-service image must be present.
    # Nothing ever built the invented `ocr-service:local` tag this used to require -
    # it was a hand-made leftover - so on any other machine those gates exited 2
    # (CANNOT CHECK) and were silently skipped while the suite still reported
    # success. That is the failure mode this header warns about: coverage that
    # quietly disappears.
    #
    # The suite therefore PULLS the release tag and uses that reference DIRECTLY.
    # It no longer invents `:local`: an unversioned tag could not prove which image
    # the gates ran against, which is exactly the property a release test needs.
    # Pass -SkipOcrPull to opt out (e.g. offline, with the image already local).
    [switch]$SkipOcrPull
)
$ErrorActionPreference = 'Continue'

# ── expected-red gates ──────────────────────────────────────────────────────
# EMPTY as of the v0.3.22 release (2026-12-12), and that is the point.
#
# This map held two entries between the fix and the release. Both had a stated
# clearing condition, and both cleared exactly as documented when v0.3.22 shipped:
#
#   test-release-provenance      cleared when the tag described the artifacts
#   test-matter-delete-contract  cleared when the deployed API carried adb61f9
#
# They are REMOVED rather than left in place, because a stale exemption is worse
# than no exemption: it would absorb a genuine regression in the very gate it was
# written to explain, and it would keep exiting 2 (CANNOT CHECK) on a suite whose
# gates all pass. The list is meant to be empty - see the note below on why it
# exists at all.
#
# WHY THE MECHANISM STILL EXISTS. "Accepted red" and "broken" are indistinguishable
# at the exit code: both produce `failed=N` and exit 1, and a red nobody can
# attribute stops being read. So a future exemption is written here EXPLICITLY and
# NARROWLY. A gate listed here still RUNS, still prints its [FAIL] lines, and is
# still reported - it just lands in a third bucket that names its reason and its
# blocker. Anything NOT listed fails exactly as before; the exemption has to be
# written by hand, against a specific gate, and each entry must name what clears it.
$script:ExpectedRed = @{}

Set-Location (Split-Path -Parent $PSScriptRoot)

. (Join-Path $PSScriptRoot 'lib/Release-ImageState.ps1')
$script:OcrImage = Get-ReleaseOcrImage
if (-not $script:OcrImage) {
    Write-Host 'WARN: could not derive the release ocr-service image; fixture-dependent gates may CANNOT CHECK.' -ForegroundColor Yellow
}

# Make the release ocr-service image available for the fixture-building gates.
if (-not $SkipOcrPull -and $script:OcrImage) {
    $ocrState = Test-ReleaseOcrImagePresent -Reference $script:OcrImage
    if ($ocrState -eq 'present') {
        Write-Host "release ocr-service image ready: $script:OcrImage" -ForegroundColor DarkGray
        docker pull $script:OcrImage 2>&1 | Out-Null
    }
    elseif ($ocrState -eq 'absent') {
        # Release window: the bump has landed but the tag is not published yet.
        # Say so explicitly rather than letting a dozen fixture gates each report a
        # confusing CANNOT CHECK.
        Write-Host "WARN: $script:OcrImage is not published yet (release window) - fixture-dependent gates will CANNOT CHECK." -ForegroundColor Yellow
        Write-Host '      Publish the release tag and re-run for full coverage.' -ForegroundColor Yellow
    }
    else {
        Write-Host "WARN: could not confirm $script:OcrImage on GHCR (transport/registry) - continuing." -ForegroundColor Yellow
    }
}

# The release ocr-service image is derived above (Get-ReleaseOcrImage) and used
# directly by the gates - see the param block. No `:local` alias is created: an
# unversioned tag could not prove which image a gate ran against.

$gates = @(    'scripts/test-install-render.ps1'
    # CONNECTOR RENDER SAFETY, registered 2026-10-30. `test-install-render` proves
    # the render is idempotent and reports changes; it does not prove the render
    # cannot DELETE a connector the template does not know about. Measured: a
    # 6-server config lost 2 servers to a 3-server template, and the report named
    # neither because it compared against a hardcoded three-name list. Red-checked
    # against the original installer: 11 of 15 assertions fail.
    'scripts/test-connector-template-safety.ps1'
    'scripts/test-install-repo-pull.ps1'
    'scripts/test-update-end-to-end.ps1'
    # Installer rehearsal proves that the update reaches config and container
    # pins. It does not apply migrations to a populated pre-upgrade database, so
    # this isolated Postgres gate owns that separate upgrade contract.
    'scripts/test-upgrade-migrations.ps1'
    # install.ps1 -Update executes the OLD body after refreshing the repo, because
    # PowerShell parses a whole script before running it. Any step defined BEFORE
    # the repo refresh was therefore undeliverable in a single update - the machine
    # would keep running the previous version's early steps. install.ps1 now hands
    # off once (hash-keyed) to the script the refresh just wrote; this gate proves
    # it, including a control that reproduces the loss.
    'scripts/test-installer-self-update.ps1'
    # Pacgate must NOT reconfigure a shared Ollama server. The machine-wide
    # context setting belongs to the operator (other tools use the same server),
    # so context is pinned per model via a derived tag instead. This gate fails
    # if the installer ever writes the app database again, and fails if the repo
    # defaults start naming a derived tag that no registry can serve.
    'scripts/test-ollama-context-scope.ps1'
    # The "agent runs 36 steps and never answers" defect was NOT a loop bug: the
    # model was on the CPU at ~1-2 tokens/s because Ollama enumerated devices once
    # at start, before it unpacked its ROCm backend (measured 2026-11-04: server
    # 09:12:46, rocm_v7_1 09:13:24). Every other gate stayed green while a single
    # prompt took 377 s. This one asserts the GPU, and names the install-order race
    # as the first thing to check. Restarting Ollama took it to 7.4 s at 100% GPU.
    'scripts/test-ollama-gpu-residency.ps1'
    # tool_search deferral removes ~73% of the bound tool schema from EVERY prompt
    # (measured 10,645 -> 2,823 tokens). It was disabled because the middleware
    # told the model to call tool_search first and retry, which small local models
    # never completed. The patch promotes-and-executes in one turn. The static test
    # proves the code and the mount; the runtime test proves it actually runs.
    'scripts/test-tool-search-deferral.ps1'
    'scripts/test-deferred-tool-runtime.ps1'
    # The per-tool loop guard counted bash calls MONOTONICALLY per thread at
    # v2.0.0, so a productive document run was force-stopped mid-work at 50
    # (measured: 92 calls / 71 bash / 55 distinct commands, thread 6cc8dfae,
    # 2026-10-27). v2.2.0 absorbed the fix upstream (per-run windowed counters),
    # so the patch is gone; this gate asserts the shipped image actually carries
    # the upstream fix and that the config keeps bash headroom.
    'scripts/test-loop-detection.ps1'
    # v2.2.0 owns the client clamp: build_run_config clamps a client-supplied
    # recursion_limit against AppConfig.max_recursion_limit and falls back to
    # recursion_limit on junk input. There is no floor any more. This gate pins
    # the two config values, proves the deleted back-port is really gone, and
    # (when the container is the 2.2.0 build) probes the live clamp. The retired
    # back-port file is retained on disk only because the live container mounts it.
    'scripts/test-recursion-budget.ps1'
    # OfficeCLI is the document-generation binary: it is what makes .docx/.xlsx/
    # .pptx deliverables possible, and document generation is this product's
    # primary job. Measured 2026-12-10: the skill documented 1.0.164 while the
    # image baked 1.0.149, and the binary additionally SELF-UPDATED from
    # github.com on first run, so the shipped version depended on the client
    # network. This gate pins the Dockerfile ARG, the vendored help banner and
    # both compose lanes together, and proves a second invocation does not
    # replace the binary.
    'scripts/test-officecli-version-coherence.ps1'
    # A run killed at the recursion ceiling is RECOVERABLE only because thread
    # outputs land on the /data bind mount and stay downloadable. Nothing asserted
    # that until now, and the property is easy to lose: a mount change or a
    # listing-endpoint regression silently turns a bounded failure into lost work.
    'scripts/test-chat-artifact-durability.ps1'
    # WHY THE DOCUMENT OUTLINE MATTERS ENOUGH TO GATE (measured 2026-11-06).
    #
    # deerflow/utils/file_conversion.py prefers pymupdf4llm and falls back to
    # MarkItDown only when pymupdf4llm is absent or its output looks image-based.
    # pymupdf4llm was NOT installed in the image, so every PDF upload silently took
    # the fallback, and MarkItDown does not reproduce a PDF's typographic hierarchy:
    # on the 65-page CJK tutorial PDF with a clean body-10.4pt / headings-at-11.2-
    # 13.0-19.0-33.0pt structure it produced 0 heading lines and 0 outline entries,
    # where pymupdf4llm produces 51.
    #
    # With no outline, UploadsMiddleware emits "No structural headings detected" and
    # no section map, so the agent got a 141 KB document it could not navigate. On
    # thread b315a961 that produced three consecutive runs of 87-104 bash calls
    # re-reading the same file (103 / 42 / 52 re-touches), 3.2-3.5M tokens each, all
    # three killed by GraphRecursionError with no deliverable. No prompt change can
    # fix a task whose structure the model was never shown - which is why this is a
    # dependency gate and not a copy edit.
    #
    # It asserts the converter imports, that a real structured PDF yields headings
    # and outline entries through the same code path the uploads middleware uses, and
    # it carries a control (>= 10 entries) so a near-empty outline cannot pass. The
    # gate was proven to FAIL (3 assertions red, exit 1) with the package removed.
    'scripts/test-pdf-outline-extraction.ps1'
    'scripts/test-scheduled-update.ps1'
    # The three install tests above all run the installer under `pwsh` with a
    # stub docker that prints NOTHING. A stub that never writes to stderr cannot
    # reproduce a stderr-termination defect, and pwsh does not have the defect.
    # This gate covers the gap: it asserts no unguarded redirection survives in
    # the client scripts, then extracts the REAL helper from install.ps1 by AST
    # and proves it survives stderr under Windows PowerShell 5.1 - with a control
    # that shows the bare form still dies, so the test cannot pass vacuously.
    'scripts/test-ps51-native-stderr.ps1'
    'scripts/test-workflow-namespace.ps1'
    # The workflow LIBRARY must be served, not the 10 built-in Rust definitions.
    # This one is STATIC - it reads compose files, needs no containers, no
    # credentials and no running stack - so it is safe as a gate.
    #
    # It exists because fixing one compose file and forgetting another is a real
    # event in this repo, not a hypothetical: the first fix landed only in
    # compose.prod.yaml, leaving compose.bundle.yaml carrying the ORIGINAL defect
    # (mount on deer-flow, no WORKFLOWS_DIR) with nothing objecting. It also
    # caught a dead workflows mount still sitting on deer-flow in prod.
    #
    # The RUNTIME counterpart (asserting the API actually returns 222) is in the
    # measurements list below, not here: it exits 2 for "cannot check" when the
    # stack is down, and a gate that goes red on a clean machine is the exact
    # failure mode this runner's header warns about.
    'scripts/test-workflow-compose-wiring.ps1'
    # ADAPTER MOUNT PARITY, registered 2026-11-30. The four pacgate_deerflow_adapter
    # modules are bind-mounted from deploy/client-bundle/patches/ over the ones baked
    # into the deer-flow image, so the mounted copy is the code that actually runs.
    # A mounted file that drifts from pacgate-adapters/python/ (an edit to the
    # package that never reaches the mount, or a stale mount left behind) means the
    # tested code and the running code are different files - and NOTHING else in
    # this suite compares them.
    #
    # It was written during the 2.2.0 upgrade and then never added here, so it had
    # been passing on demand and guarding nothing. Same defect this file already
    # documents for test-laya-tools: a working guard that no suite invokes.
    'scripts/test-adapter-mount-parity.ps1'
    # Runs immediately after, and proves the guard above can actually FAIL. The
    # injection harness found two real defects a human review did not: a
    # case-insensitive -match that let a COMMENT satisfy the env check (so the
    # guard passed a file with the key deleted), and a dead workflows mount still
    # on deer-flow. Static and safe - it mutates a throwaway temp copy only.
    'scripts/test-workflow-compose-wiring-mutations.ps1'
    # Client-facing handoff docs must not instruct a deployable-but-wrong action.
    # Three docs told the on-site engineer to clone the FORK, and the AIPC
    # handbook asserted the two repos were "identical ... so either clone works".
    # That was true when written and became FALSE the next day, when 26 commits
    # landed on JZKK720 that the fork did not have - so a machine deployed from
    # the fork silently serves 10 built-in workflows instead of the firm's 222.
    # Static: reads markdown only, no stack required.
    'scripts/test-handoff-command-safety.ps1'
    # Structural validity, separate from the string-match checks above. The
    # 0.1.14 release produced NO images because a job-level `if:` referenced the
    # `env` context, which invalidated the entire workflow file - so every run
    # died before any job started, including the build job that had been working.
    # Grepping for strings cannot catch that: the bad line contains every word the
    # other checks look for. Validity is structural, so it gets its own gate.
    'scripts/check-workflow-validity.ps1'
    'scripts/test-workflow-validity-mutations.ps1'
    # Runs LAST of the workflow checks, and by design it MUTATES the workflow and
    # compose files between runs, restoring each time. Kept in the gate list
    # because a suite whose assertions cannot fail reads as coverage while
    # providing none - which has already happened three times in this work.
    'scripts/test-workflow-mutations.ps1'
    # Same reasoning for the qm checks. The port-coupling assertions guard R1 of
    # deploy/qm-pacgate/INTEGRATION-MAP.md, which was previously an assumption
    # nobody verified.
    'scripts/test-qm-mutations.ps1'
    'scripts/test-qm-restage.ps1'
    'scripts/test-staleness-probe.ps1'
    'scripts/audit-qm-bootstrap.ps1'
    'scripts/test-qm-sandbox-wrapper.ps1'
    'scripts/test-qm-sandbox-fingerprint.ps1'
    # Proves the SQL audit's hand-written mirror of the rule layer has not drifted.
    # That mirror is a second source of truth by necessity (the audit runs as SQL,
    # where Rust cannot reach), and this repo has paid for the drift three times:
    # 2026-10-15 the remediation "fixed" 39 clean documents; 2026-10-25 a `(?!0{17})`
    # guard never matched its own placeholder (37 false leaks per pattern); and
    # 2026-11-02 a placeholder-format change broke the then-correct guard from index
    # 10 onward. Each failure was silent, and two were in the dangerous direction
    # (a clean machine reported as leaking, or a leak reported as clean). Offline:
    # no docker, no database.
    'scripts/test-sanitize-pattern-mirror.ps1'
    # Asserts the GHCR pruner cannot delete a release it means to keep, and cannot
    # misreport its own result. Deletion is irreversible and a digest can carry
    # several tags, so a bug here either destroys a shipped image or reports a
    # clean run as failed. Offline: fixtures only, no credential, no network.
    'scripts/test-prune-ghcr-versions.ps1'
    'scripts/test-version-marker.ps1'
    'scripts/test-version-marker-against-image.ps1'
    # Asserts the release TAG still identifies the PUBLISHED artifacts - that the
    # tag is the recipe for what a client pulls. Nothing else could see this:
    # preflight-release-tag.ps1 only checks BEFORE a release, and
    # smoke-full-stack.ps1 only asserts /version carries some revision. On 0.1.28
    # a workflow_dispatch published the OCR bake under an already-existing version
    # number without moving the tag, so the tag pointed at a commit whose tree had
    # no warm_up.py while every published image reported the bake commit. The
    # published images were correct; the tag was wrong, and re-deriving the
    # release from its own tag would have reproduced the bake-less image.
    # Self-contained: reads the GHCR config blobs and the git history. No docker,
    # no running stack, so it belongs here rather than in $liveStackGates.
    'scripts/test-release-provenance.ps1'
    # The Rust layer was entirely un-gated before 2026-09-26: cargo test and
    # cargo clippy ran nowhere in CI or run-all-checks. That is why a silent
    # recall miss shipped in four detectors. Scope is deliberately -p
    # pacgate-redact, which is clean; the workspace has pre-existing clippy
    # warnings in other crates.
    'scripts/test-rust-workspace.ps1'
    # Asserts NER is enabled in every BASE compose file that defines pacgate-api.
    # An unset PACGATE_NER_MODEL_DIR is not a runtime error - it warns and degrades
    # to 5 of 15 classes while looking healthy - so only a gate catches it.
    # Self-contained: reads files, and its docker check self-skips when the image
    # is absent, so it belongs here rather than in $liveStackGates.
    'scripts/test-ner-enabled.ps1'
    # Asserts the NER memory bound at both layers. Neither is self-enforcing: an
    # unset mem_limit looks like a set one until the container OOMs, and a permit
    # acquired after the detector build passes every behavioural test while
    # bounding nothing. Self-contained (reads files; no docker needed).
    'scripts/test-memory-bound.ps1'
    # Asserts the matter-memory concurrency guard is CONNECTED. It was dead at
    # three layers at once while every unit test passed, because each layer was
    # individually correct - the LINKS between them were missing, and a
    # source-level check is the only thing that sees links. Self-contained.
    'scripts/test-memory-guard.ps1'
    # Asserts the memory SCOPE rule is defined, enforced, and still correctly
    # asymmetric (identifiers gate, prose does not). The second guard in this
    # subsystem, so it gets the same treatment as the first: a source-level check,
    # because per-piece correctness already hid one broken chain here.
    'scripts/test-memory-scope.ps1'
    # Asserts deer-flow's memory lane is the SANITIZED adapter and cannot silently
    # degrade. deer-flow wraps storage instantiation in a bare `except Exception`
    # that substitutes its own FileMemoryStorage - which bypasses all three guards
    # above. It already happened here: native memory.json files hold real matter
    # prose in a schema the adapter never emits. The trip-wire is a missing
    # PACGATE_MATTER_ID, and .env.example shipped it blank. Self-contained.
    'scripts/test-memory-lane.ps1'
    # Asserts the memory lane's prompt is PREFIX-STABLE and BOUNDED. The
    # template put the volatile {current_memory} block ahead of the
    # conversation, so the prefix changed on every update and llama.cpp could
    # never reuse it - measured 68.7 s cold on three consecutive updates vs
    # 1.3 s once the conversation block was moved first (upstream 2.2.0 still
    # orders it that way, so the fork moves it back). Self-contained (reads
    # files; no docker).
    'scripts/test-memory-prompt-stability.ps1'
    # Proves the gate above can REJECT. It went in as a blind gate twice in this
    # subsystem already, so the mutation harness is registered alongside it
    # rather than trusted to a manual run. Breaks each assertion in turn,
    # asserts exit 1, and restores every file byte-identical.
    'scripts/test-memory-lane-mutations.ps1'
    # Asserts every rendered PDF is at least as new as its markdown source, and
    # that the client-delivery copies have not drifted. These are CLIENT-FACING
    # hand-rendered artifacts with no regeneration step, and four had gone stale
    # (one by 12 days) while nothing noticed - an operator reading the PDF gets
    # superseded instructions, which is worse than a missing file.
    'scripts/test-pdf-freshness.ps1'
    # Proves the PDF gate can reject. Registered alongside it because a gate
    # whose only evidence is a green run has not been tested at all.
    'scripts/test-pdf-freshness-mutations.ps1'
    # The three LOCAL-FIRST-LEGAL-AI-STACK-REFERENCE artefacts are GENERATED from
    # one content module, and nothing asserted they agreed. Measured 2026-11-09:
    # the module was corrected and the .md stayed stale until someone re-rendered
    # by hand. test-pdf-freshness above cannot cover it - it compares mtime against
    # a markdown SOURCE, and here the markdown is itself an output. audit-doc-
    # freshness cannot cover it either: that gate asserts a doc MENTIONS the
    # release version, and this reference is deliberately version-free.
    'scripts/test-legal-ai-reference-freshness.ps1'
    # Gates the Python adapter suite, which nothing ran. Same gap
    # test-rust-workspace.ps1 closed for Rust: 8 adapter assertions - including
    # the 409-vs-422 distinction that exists BECAUSE the two were once collapsed -
    # passed only when a human typed the command. Discovery is checked too, so a
    # moved suite fails loudly instead of reporting a vacuous green.
    'scripts/test-adapter-python.ps1'
    # Gates the DeerFlow -> Pacgate run-plane adapter (pacgate-run-plane.py):
    # explicit matter scope from the server-pinned pacgate_run_plane context
    # block (never inferred from thread/project names), deterministic source
    # locators, in-process replay suppression, and registration idempotency.
    # A regression here means a DeerFlow run either binds to the wrong matter or
    # double-publishes events into the run plane - both silent. Stdlib-only
    # unittest, like the adapter suite above.
    'scripts/test-deerflow-run-plane-adapter.ps1'
    # Gates the pacgate-mcp 401-retry behaviour test. Same gap again, and it
    # matters more here: the defect this guards is INVISIBLE until pacgate-api's
    # 24-hour JWT expires. A regression would not appear in any smoke test, any
    # deployment check, or on a freshly restarted machine - it would surface one
    # day later as every agent tool call failing. Nothing else covers it.
    'scripts/test-mcp-401-retry.ps1'
    'scripts/verify-delivery-state.ps1'
    'scripts/verify-surviving-components.ps1'
    'scripts/check-installer-syntax.ps1'
    # Chat-lane default egress. `model_routing` escalated to a CLOUD model at a
    # threshold a single uploaded contract could cross, so an attorney who never
    # touched the model picker had document text sent to ollama.com with no
    # sanitizer and no consent. That is the client's only upload path and the
    # firm's central promise, so it is a gate rather than a config comment.
    #
    # This one is STATIC - it reads deer-flow-config.yaml and the agent patch, and
    # A5 skips itself if ollama is unreachable - so it is safe in the gate list.
    # It was negative-tested: reintroducing the cloud target at the old threshold
    # makes it exit 1. A version of this file that could not fail on its own defect
    # passed the reintroduced bug, which is why the negative test is mandatory here.
    'scripts/test-chat-no-auto-egress.ps1'
    # Workflow tier roster. The Rust defaults, the pre-pull list and the compose
    # overrides each named the tier models, and they had drifted into three
    # different sets. All three Rust tags returned HTTP 404 on a live Ollama, and a
    # tag no local Ollama serves 404s with no fallback -- so every workflow run
    # returned 500. That is all 222 templates down from a value nothing checked.
    #
    # `audit-model-tags.ps1` reported clean throughout because it never opened a
    # Rust file; its exit 0 was a false all-clear, which is worse than no check.
    #
    # STATIC - reads Rust source, two compose files and the prepull list - so it is
    # safe in the gate list. Negative-tested against both the stale tag and a
    # main.rs that bypasses the overrides.
    'scripts/test-model-roster-consistency.ps1'
    # CONNECTOR REGISTRY, registered 2026-10-31. The code reads COURTLISTENER_API_KEY
    # while both compose files and plans/013 told operators to set a differently
    # spelled name with an extra underscore. Nothing read that spelling, so the
    # connector reported available=false forever and the only symptom was a source
    # that never returned results. This asserts every key the code reads is
    # documented, and that no documented connector key is one the code ignores.
    #
    # Also asserts the property that makes per-machine keys safe: a keyed connector is
    # inert without a key, and `search` never propagates an error into the router.
    # STATIC - reads the Rust source, two compose files and .env.example.
    'scripts/test-connector-registry.ps1'
    # FIRECRAWL WIRING, registered 2026-11-05. The QM sandbox tool read the scrape
    # body from the top level while the API returns it at `data.markdown`, so
    # `firecrawl-qm scrape <url>` printed NOTHING and exited 0 - measured on the
    # shipped image. The agent read the empty string as "this page has no content"
    # and reported that to the client. Its `crawl` had the same shape of defect: it
    # printed the job-creation ACK instead of the pages.
    #
    # This also pins the reason Firecrawl is NOT a fourth deer-flow MCP server:
    # `get_mcp_tools()` gathers one load task per server WITHOUT
    # return_exceptions, then returns [] on any exception. One unreachable remote
    # server would silently delete pacgate, openviking and officecli too.
    # STATIC - reads the three Firecrawl clients, the template and both compose
    # files. Red-checked twice: restoring `result.get("markdown")` fails F2, and
    # adding a firecrawl MCP entry fails F4.
    'scripts/test-firecrawl-wiring.ps1'
    # THINKING DEFAULT, registered 2026-10-30. `thinking_enabled: mode !== "flash"`
    # is true for an unset mode, and the mode default is read from local storage on
    # mount - so a fresh profile ran every first turn with thinking on. The config's
    # when_thinking_disabled suppression only fires when thinking is OFF, so it never
    # fired and 12 replies spent the whole 8192-token budget on reasoning, returning
    # an empty message. Static: reads the frontend patch source, which the next image
    # build compiles in. Red-checked by restoring the negation (4 assertions fail).
    'scripts/test-thinking-default.ps1'
    # MODEL TAG AUDIT, registered 2026-10-30. This ran green for months while the
    # Rust tier roster 404'd, because nothing invoked it - it was described in
    # comments here but never added to the list. Its matcher also scanned the whole
    # YAML, so a `subagents:` model name was collected as a local tag and
    # :latest-normalized into a false miss. Scoped to the `models:` block and
    # registered here. Negative-tested: a bogus subagents: model no longer appears.
    'scripts/audit-model-tags.ps1'
    # Baked-weights integrity. 0.1.28 bakes the PP-OCRv4 det/rec/cls weights into
    # the ocr-service image, but both compose files went on mounting a
    # `paddleocr-models` volume over /root/.paddleocr - and a mount point SHADOWS
    # the image's directory, so anything the volume lacks is fetched from
    # paddleocr.bj.bcebos.com again. That is the CDN dependency the bake exists to
    # delete, and the cold path measured 269.9s against a 300s client timeout.
    # The volume was being defended as "harmless", which is true only for a volume
    # Docker has just created; measured on this box, a foreign volume made the
    # baked tree invisible. Both the mount and the now-unused volume declaration
    # were removed, and this gate asserts the PROPERTY that nothing in the tree
    # shadows the baked path. It also pins the two ways the bake could rot
    # silently: a warm_up.py that stops matching app.py's construction, and a
    # smoke lane flipped back to REQUIRING the mount. Red-checked by
    # reintroducing each of the three.
    #
    # STATIC - reads the Dockerfile, every compose in deploy/, and the smoke
    # script - so it needs no containers and is safe in the gate list. The live
    # counterpart is smoke-full-stack.ps1 lane 6.
    'scripts/test-ocr-bake-integrity.ps1'

    # Closes the loop on the two findings AUDIT-2026-10-14-v0.1.29.md recorded as
    # "found and recorded, not fixed", which then shipped for ten days: no compose
    # declared a healthcheck, and nothing armed the /initialize setup-token gate.
    #
    # Both were fixed by hand on 2026-10-14, and this gate is what keeps them fixed.
    # It is static by default (reads the rendered compose config; no containers
    # needed), so it is safe here. Pass -Live to also execute every rendered
    # healthcheck against its container.
    #
    # It earned its place immediately: its first run caught that a `git checkout --`
    # had silently reverted the setup-token edit, leaving a commit whose message
    # claimed a fix it did not contain.
    #
    # ASCII-ONLY by design, because the client AIPC has only Windows PowerShell 5.1
    # and 5.1 cannot parse a BOM-less script holding non-ASCII literals.
    'scripts/test-compose-healthchecks.ps1'

    # PROVES no literal credential value is tracked. Registered 2026-10-15, after
    # this exact script - which existed for a year - failed to notice a LIVE
    # pacgate-api password sitting in a PUBLIC repo. Two reasons it was blind, both
    # fixed before registering it here:
    #
    #   1. Its md-Password rule required a BOLD field name (`| **Password** |`).
    #      deploy/BENCHMARK-REPORT-2026-10-08.md used `| Password |` and a
    #      header-declared table with no per-row label at all. Neither matched.
    #   2. It had NO exit statement, so it always returned 0 and could not have
    #      failed CI even if the rule had fired. A detector that cannot fail is
    #      documentation, not a control.
    #
    # It is now shape-agnostic (bold/plain/labelled/unlabelled), exits 1 on findings,
    # and reads with -Encoding UTF8 - without which PowerShell 5.1 decodes a UTF-8
    # CJK label as mojibake and every CJK rule silently misses (measured: the same
    # planted credential scanned CLEAN, exit 0 on 5.1 and was found after the fix).
    # ASCII-only, so 5.1 can parse it.
    'scripts/detect-literal-credentials.ps1'
    # TRACKED FILE SIZE, registered 2026-10-23. An AIPC reported that a cherry-pick
    # had staged a 42 MB docker CLI binary; a human caught it, nothing in this repo
    # did. A binary that size is PERMANENT in git history - a later commit cannot
    # remove it, only a history rewrite can, and by then every clone carries it.
    #
    # `.gitignore` cannot express "any file over N MB" (it matches names, not
    # sizes), so this is a script. The .gitignore rules added alongside it cover the
    # specific shapes that incident produced; this covers the general case.
    #
    # It also asserts its own ceiling can FAIL, because a guard set to 1 GB would
    # have passed the very binary that motivated it. Mutation-tested by staging a
    # 12 MB file.
    'scripts/check-tracked-file-size.ps1'

    # Summarization must CONVERGE, not treadmill. Registered 2026-10-23, after a
    # live AIPC run ("42 steps and no report") was traced to `trigger` being set
    # BELOW the unremovable per-call token floor.
    #
    # LangChain's `_should_summarize` fires on either the message-token counter
    # OR the provider-REPORTED `usage_metadata.total_tokens`. The reported number
    # is the whole request: system prompt (3,220) + 45 tool schemas (11,508) +
    # messages = a 14,728-token floor that summarization CANNOT remove, because
    # it can only delete messages. With trigger=12000 the lane was over its
    # trigger on every call, including immediately after a pass, so it re-fired
    # forever. Measured on thread d46320fd: six passes at steps
    # 402/410/419/428/437/446, each a full extra LLM call on the SAME single
    # Ollama runner slot as the user's chat. 1,000,467 lead-agent input tokens
    # over 66 calls, no closing message.
    #
    # `keep` was NOT the lever: replaying the real middleware at step 446,
    # keep=12000/8000/6000/4000 all still fire, because reported = counter +
    # floor and the floor alone exceeds 12000.
    #
    # test-auxiliary-model-pins.ps1 checks WHICH model an auxiliary lane uses;
    # this one checks whether the lane can terminate at all. Different failure,
    # different assertion - a correctly pinned summarizer still treadmills.
    #
    # STATIC - reads the tracked configs only, no containers and no YAML module
    # (the AIPCs ship Windows PowerShell 5.1, which has no ConvertFrom-Yaml).
    # Red-checked by restoring trigger: 12000 and by setting keep == trigger.
    #
    # It lives here rather than in $measurements because the measurements loop
    # reports exit codes but never adds to $failed, so a red gate there cannot
    # fail the suite. A config that treadmills must fail it.
    'scripts/test-summarization-treadmill.ps1'
    # FOLDED-RANGE RECOVERY, registered 2026-11-08.
    #
    # The gate above proves summarization DOES NOT treadmill. It says nothing about
    # what survives a pass. Stock `SummarizationMiddleware.before_model` returns
    # `[RemoveMessage(REMOVE_ALL_MESSAGES), *one_summary, *preserved]`, so the folded
    # range is GONE, not hidden, and the prose summary is lossy - on a 65-page
    # document the model loses the only record of which files it already read. That
    # is the measured shape of the re-read loops this repo documents (103 / 42 / 52
    # re-touches of the same file on thread b315a961).
    #
    # The patch keeps a verbatim index of tool names, paths/urls and section
    # headings, and exposes context pressure via pacgate_context_status. Measured
    # cost: 1,318 chars of index against 76,600 chars folded = 1.7% overhead.
    #
    # It matters that this is gated rather than assumed: the patch replaces a
    # THIRD-PARTY module inside the container venv, so a `pip install` that moves
    # the file, or a mount that stops resolving, would keep summarization working
    # while silently dropping the index. Nothing else in this repo would notice.
    'scripts/test-summarization-recovery.ps1'

    # The lead-agent prompt must explain how to READ an uploaded document, and
    # must warn the agent off `pip install`. Registered 2026-10-24, after a live
    # AIPC run died with "stopped producing output" on a 3.0 MB Chinese PDF.
    #
    # The agent HAD the answer: the PDF and a pre-converted `.md` (markitdown,
    # baked into the image) were both listed in <uploaded_files>, and it read the
    # `.md` successfully. Then it decided it needed a "real" PDF parser and spent
    # four consecutive bash calls on pdfinfo (exit 127), `import pypdf`, `import
    # fitz`, and finally `pip install pymupdf`.
    #
    # That last one is fatal on an offline AIPC: pip retries index URLs until the
    # socket gives up, which outlives the 420s stream idle watchdog
    # (worker.py:55) even though the bash tool's own timeout is 600s
    # (local_sandbox.py:355,365). The watchdog fires first and aborts the run.
    #
    # The prompt documented PDF OUTPUT thoroughly (pandoc, weasyprint, officecli,
    # CJK fonts) but said nothing about PDF INPUT beyond "converted Markdown
    # versions (*.md) are available alongside originals" - a fact with no tool and
    # no instruction. Measured before the fix: 'markitdown' mentions = 0,
    # 'pip install' mentions = 0.
    #
    # STATIC - reads the tracked prompt patch only. Red-checked by reverting the
    # wording; 4 of 5 checks fail on the pre-fix file.
    'scripts/test-prompt-document-reading.ps1'
    # OFFICECLI SELECTOR CONTRACT, registered 2026-10-30. officecli's set verb only
    # accepts /body/p[1], while the sandbox rejects any /-prefixed token on a bash
    # command line - so the prompt's own add/get instructions were unrunnable. The
    # prompt now teaches officecli batch --input, which puts the selector in a file.
    # Static, plus a live probe of the real validator.
    'scripts/test-prompt-officecli-selectors.ps1'
    # NO HAND-ASSEMBLED OOXML, registered 2026-12-07. A branded Word deliverable
    # sent one run through 3 x 2,000 tool calls and an empty first draft because
    # the agent built word/document.xml by hand and then wrote one-off probe
    # scripts to inspect its own output. The prompt now forbids that path and
    # names officecli batch / pandoc as the supported ones; this gate keeps it.
    'scripts/test-prompt-ooxml-handassembly.ps1'

    # An empty `kb_search` must say WHY it is empty. Registered 2026-10-24, after
    # a lawyer asked for the firm's 互联网+/电商合规 material and got `[]` eighteen
    # times across one thread.
    #
    # The tool was never broken - it returns hits on matters that have content.
    # The matter being searched ("Firm Knowledge Base") had ZERO documents. But
    # `[]` reads identically to "the firm holds no such authority" and to "the
    # tool is broken", and a lawyer cannot tell which. In a legal product "no
    # results" is a factual claim about the world; returning it when the truth is
    # "nothing has been indexed" invites a wrong conclusion about the firm's own
    # authority.
    #
    # The tool now returns a structured empty response with a machine-readable
    # `empty_reason` of no_documents / nothing_sanitized / no_match, the counts
    # behind it, and a next step. The non-empty path is unchanged, so existing
    # consumers keep the array shape they already parse.
    #
    # STATIC - reads the tracked server.py only. Red-checked by restoring the
    # plain `return json.dumps(results, ...)`; 4 of 5 checks fail on the pre-fix
    # file.
    'scripts/test-kb-search-empty-signal.ps1'
)

# A LIVE-STACK GATE: real assertions against the running system, but its exit 2
# means "cannot check" and must not fail the run. Kept in its own list because
# that exit code is honoured differently from the gates above - not because the
# assertions matter less.
$liveStackGates = @(
    # PROVES an extraction that read nothing cannot pass the sanitization gate.
    # A blank page used to report incomplete=false, so sanitize ran on empty text,
    # got a pass verdict and opened the download gate - a document nobody could
    # read was released. This is the only script that catches that end-to-end,
    # because the defect needed BOTH services to lose the signal: ocr-service set
    # incomplete only when OCR threw, and the API returned a literal false from
    # its cache-hit branch. A unit test on either half passes while the product
    # still leaks. It needs the stack up, so it reports exit 2 when it cannot run.
    'scripts/test-empty-extraction-gate.ps1'
    # PROVES a text-native document (txt/md/html/docx/xlsx/pptx) reaches the direct
    # reader and NEVER the OCR lane. Before Plan B those formats fell through to
    # raster OCR, which returned nothing usable for a text file, so the upload was
    # accepted and then produced an unsanitizable or empty document. The unit tests
    # on extract_text_native cover the reader in isolation; only this script proves
    # the API's routing sends the format there end-to-end. It needs the stack up, so
    # it reports exit 2 when it cannot run.
    'scripts/test-text-native-sanitize.ps1'
    # PROVES a finished deliverable that the agent never copied to `outputs/` is
    # rescued instead of reported as a failed run. This is the single most
    # expensive failure on this stack: measured 2026-12-10 (thread 46be0b39) a
    # complete 561 KB PDF sat in `workspace/` for 14 minutes while the run spent
    # its remaining budget on inspection scripts and died at the ceiling.
    #
    # Registered 2026-12-11: the file existed and passed 29 assertions, but NO
    # runner referenced it, so the worker backstop had zero regression cover. It
    # dispatches itself into the deer-flow container (the worker under test lives
    # in the shipped image) and exits 2 when the container or venv is absent.
    'scripts/test-delivery-backstop.ps1'
    # ONE lane-by-lane verdict over the whole stack: pai, mcp, deer-flow, frontend,
    # openviking, ocr-service, qm. It exists because the three scripts above each
    # prove ONE pipeline deeply, and nothing reported whether every lane is even
    # REACHABLE on the assembled stack - a lane can be silently absent (qm), or
    # configured-but-unbound, with every other gate green. It preflights the
    # containers and exits 2 rather than reporting a false red on a clean machine.
    # It reports qm honestly as CANNOT-CHECK: setup-qm.ps1 is interactive.
    'scripts/smoke-full-stack.ps1'
    # PROVES pacgate-api's account-provisioning surface is closed in both
    # directions: open registration is refused once a user exists, and a created
    # account is NOT a platform admin. Before 2026-10-03 nothing tested these over
    # HTTP at all - the Rust unit tests cover the role DECISION but cannot see the
    # router, so a route moved onto the public router, or dropped entirely, would
    # leave every other gate green. It needs the stack up (exit 2 when not), and it
    # creates and deletes a probe account to prove the boundary end to end.
    'scripts/test-auth-provisioning-gate.ps1'
    # The ONLY end-to-end sanitizer proof: real OCR extraction of a document with a
    # national ID and a phone number, then the full lifecycle - sanitize verdict,
    # redaction, sealed mapping, chunk state, the download egress gate, restore
    # refused to an attorney but allowed to an admin, and the ledger + audit rows.
    # Registered 2026-10-13. The script's own comment records that it was NOT in
    # this list, "which is why the rot went unnoticed": it had hardcoded the compose
    # network 'client-bundle_default', which the `name: pacgate-ai-bundle` pin had
    # renamed, so it died at `docker run` and reported eleven cascading FAILs that
    # looked like sanitizer defects. It now derives the network from the running
    # container, and exits 2 when the stack is not up.
    'scripts/test-sanitizer-e2e.ps1'
    # The picker + generation DELIVERY gate, registered 2026-10-13 alongside the
    # fix it protects. Nothing tested either surface, which is why the 0.1.27
    # defect shipped: Next.js `experimental.proxyTimeout` defaults to 30 s, so
    # every agent run the frontend proxied was cut mid-flight while the run kept
    # executing - and it presented as "the model cannot generate". The static half
    # asserts the timeout chain stays configured (the defect WAS a missing config
    # value) and that the picker roster cannot drift from ollama-models.txt; the
    # live half drives a REAL generation through nginx and requires an actual
    # assistant reply, not just HTTP 200. See deploy/defects/DEFECT-frontend-proxy-timeout.md.
    'scripts/test-model-picker-e2e.ps1'
    # The DOCUMENT GENERATION lane, registered 2026-10-13. The picker gate above
    # proves a generation is DELIVERED; this one proves a workflow actually
    # PRODUCES a document. They are different failures: the picker defect lost the
    # reply in transit, while this lane can break in the workflow loader, the
    # persona composer, the AgentLoop, the LLM gateway, the docx tools, the matter
    # store, or the tenant storage root - and every one of those layers had a
    # separate defect this month.
    #
    # It asserts the whole chain and not the HTTP status: the execute call names
    # the workflow, a step reports generate_docx in tools_used, the run names a
    # document id, that id resolves through the API, the file EXISTS on disk at
    # DATA_DIR/storage_path, it is a real OOXML package with word/document.xml, and
    # the body is non-empty CJK. The last one is not decoration - the 0.1.26 defect
    # was a byte-slicing panic on Chinese text, so "HTTP 200" would have passed
    # while the product was broken.
    #
    # The workflow id is a Chinese overview-table workflow: short, and it
    # exercises the CJK round trip end to end.
    # The FORMAT COVERAGE lane, registered 2026-10-14. This is a legal workspace, so
    # "we can read and write every format we accept" is a compliance property, not a
    # feature. Coverage was previously split three ways with holes between them:
    # text-native-sanitize proved extraction+sanitization, ocr-extraction proved the
    # raster lane, document-generation proved DOCX only - and NOTHING proved
    # conversion for any format, or that the format lists agree with each other.
    #
    # It walks every accepted format through upload -> extract -> sanitize -> convert,
    # and - the part that had never been asserted anywhere - DOWNLOADS the document and
    # inspects the bytes. That last step is how the CRITICAL finding in §EGRESS was
    # made: after a `verdict=pass` sanitization, download still served the ORIGINAL file
    # with the raw identifiers, for all seven formats, because the sanitizer persists a
    # state flag rather than a sanitized artifact. See
    # deploy/defects/DEFECT-sanitized-content-not-served.md.
    #
    # Two PDF kinds are covered deliberately: an image-only scan (which must go through
    # OCR) and a PDF with a real text layer (which the converter can read). They behave
    # differently, and an image-only PDF makes markitdown return ok=true with 0 chars.
    # The DOCUMENT GENERATION lane, registered 2026-10-13. The picker gate above
    # proves a generation is DELIVERED; this one proves a workflow actually
    # PRODUCES a document. They are different failures: the picker defect lost the
    # reply in transit, while this lane can break in the workflow loader, the persona
    # composer, the AgentLoop, the LLM gateway, the docx tools, the matter store, or
    # the tenant storage root - and every one of those layers had a separate defect
    # this month. See the header of that script for the full assertion list, and
    # deploy/defects/DEFECT-agent-loop-max-rounds.md for the round-cap behaviour it pins.
    'scripts/test-document-generation-e2e.ps1'
    # officecli, registered 2026-10-14. It is enabled in deer-flow's extension config
    # and smoke counted it as one of "3 MCP servers enabled" - which was its ENTIRE
    # coverage. Counting a tool is not testing it, and this is the richest document tool
    # in the stack: its own description instructs the model to validate, check for
    # leftover placeholders and screenshot before delivering.
    #
    # This drives the real MCP stdio protocol (initialize -> tools/list -> tools/call)
    # and asserts a document it creates and edits: the tool is advertised WITH its
    # delivery-gate instructions, create/add/save produce a real OOXML file on disk,
    # validate reports zero errors, and the added text reads back out. That last
    # assertion is what separates "save returned success" from "the edit landed".
    #
    # Container-only: officecli exists only in deer-flow-pacgate, so it exits 2 when
    # that image is not present.
    'scripts/test-officecli-mcp.ps1'
    'scripts/test-format-coverage-e2e.ps1'
    # THE DEPLOYED CONTRACT, registered 2026-12-11. The 404 fix for a missing
    # matter was correct in source and compiled clean while the RUNNING image still
    # answered 500, because the image predated the handler change by a day. Nothing
    # saw it: the only other assertion on this behaviour is an `#[ignore]`d Rust
    # test that needs a migrated Postgres and never meets a live stack.
    #
    # A source assertion cannot detect a stale image, and a stale image is the
    # normal state here - the release policy routes builds upstream. So the
    # DEPLOYMENT is asserted directly, against the real ingress.
    'scripts/test-matter-delete-contract.ps1'
    # THE EDGES, registered 2026-10-18. Every other live-stack gate here tests a
    # COMPONENT or a public endpoint. Nothing tested the LANES BETWEEN components,
    # and that is exactly where three separate defects survived a green suite:
    # qm held a pacgate-api password the API rejected; qm's OPENVIKING_API_KEY
    # authenticated with nothing (no per-client key is registered in the service,
    # and OpenViking /health needs no key so the obvious check passed); and the qm
    # bridge ran as the deployment admin instead of a least-privilege account.
    #
    # `smoke-full-stack.ps1` above reports lane REACHABILITY, which is a different
    # question - a lane can be up and the credential on it dead. The decisive
    # difference is that this gate probes from the CALLER's side, inside its own
    # container with its own resident environment (E6, E7). A host-side probe
    # cannot prove those, because host and container do not share an environment -
    # which is precisely how a 401 on qm's copy stayed invisible.
    #
    # It also reports container PROVENANCE, after this box was found running a mix:
    # pacgate-api + openviking from compose.bundle.yaml, the rest from
    # compose.prod.yaml, while both declare `name: pacgate-ai-bundle` (same project).
    # Exits 2 when nothing is reachable, so a clean machine is not a false red.
    'scripts/test-lane-connectivity.ps1'
    # OPENVIKING ROUND TRIP, registered 2026-11-24. Every other gate proves a
    # lane REACHES OpenViking (or that a tool is advertised). None of them
    # wrote a byte and read it back, so a store that answers /health but drops
    # or corrupts writes looked identical to a healthy one - and that is the
    # failure the 0.4.16 -> 0.5.6 migration can produce (snapshot backfill on
    # first boot, QueueFS key persistence). The gate writes one canary file,
    # reads it back, deletes it, and confirms it is gone. It creates no memory,
    # session, or matter data. Exits 2 when OpenViking is down.
    'scripts/test-openviking-roundtrip.ps1'
    # DEER-FLOW CHECKPOINT STORE, registered 2026-11-28. Thread creation began
    # returning 500 with "sqlite3.DatabaseError: database disk image is malformed"
    # raised from LangGraph's checkpoint writer. Nothing in this suite watched the
    # checkpoint store, so the stack reported healthy throughout. The real cause was
    # NOT corruption: a reader held the file, wal_checkpoint returned busy=1, and
    # the WAL grew to 1.17 GB until a writer saw unreadable pages. quick_check said
    # "ok" and plain INSERTs succeeded the whole time, so only a WRITE-path probe
    # catches this. The gate checks the WAL size, quick_check, and that a checkpoint
    # row can actually be written. Exits 2 when deer-flow is down.
    'scripts/test-deer-flow-checkpoints.ps1'
    # LEGAL JOURNEY, registered 2026-10-31. This is the closest thing to a real
    # acceptance test in the repo - matter -> upload -> extract -> sanitize -> review
    # gate -> KB search -> external search -> connector health -> deer-flow auth ->
    # qm -> OpenViking recall - and it was never in this list. It passed 19/19 while
    # unregistered, which means a release could have shipped with the whole journey
    # broken and the suite would still have said "all green".
    #
    # It is a LIVE gate: exit 2 (CANNOT CHECK) when the stack or credentials are
    # absent, exit 1 only on a real broken step. It names the first failing step
    # rather than collecting them, because once step N fails the rest is noise.
    'scripts/test-legal-journey.ps1'
    # REVIEW LOOP, registered 2026-11-30. The gap test-legal-journey.ps1 leaves:
    # convert, clause triage, redline and resolve were each unit-gated but never
    # walked as one loop by any single command.
    #
    # It is a LIVE gate and it is deliberately HONEST about two boundaries it
    # measured rather than assumed:
    #   - the redline comes back in 'text' mode even from two real .docx uploads,
    #     because pacgate-api never releases the original package for a sanitized
    #     document and no route sets the "never" decision that would;
    #   - therefore there is no Word redline for accept/reject to resolve, and the
    #     script asserts the REFUSAL SHAPE and names the skip instead of printing a
    #     green line for a step that did not run.
    # Exit 2 when the stack, credentials or pacgate-mcp are absent; exit 1 only on a
    # real broken step. -RequireLaya turns a missing laya into a failure for
    # deployments that opted in.
    'scripts/test-review-loop-journey.ps1'
    # CLEANUP IS PART OF THE RESULT, registered 2026-12-11. Two `reviewloop-*`
    # matters survived a gate run that reported PASS, because that journey's
    # delete caught its own error and printed a [WARN]. The gate is fixed; this
    # asserts the fix holds, so the swallow cannot come back quietly.
    #
    # It reads the gate's SOURCE rather than running it twice: the invariant is
    # textual (does a failed delete reach a non-zero exit?), and re-running the
    # journey to prove it would need a live stack, a redline round trip and about
    # five minutes per attempt.
    #
    # The residue it exposes is real and was measured: 11 gate-created matters
    # holding 126 documents, with no sweep anywhere in the repo. Removing them is
    # `scripts/sweep-gate-matters.ps1` (dry run by default; -Apply deletes through
    # the API so the cascade and the data directory go with the row).
    'scripts/selftest-review-loop-cleanup.ps1'
    # The sweep's own safety invariants: refuses the pinned matter by ID, honours a
    # grace window so a concurrent run is not gutted, and cannot delete without -Apply.
    'scripts/selftest-sweep-gate-matters.ps1'
    # UPSTREAM FEATURE REACHABILITY, registered 2026-11-30. Every other gate here
    # answers "does what we built still work?". None answers "is what we paid for
    # actually reachable?", which is exactly why v0.3.0 could bump three upstream
    # versions, adopt nothing, and still report a green suite.
    #
    # Each check performs a ROUND TRIP through the product's own surface and
    # asserts an observed result rather than reading a config value. A block that
    # is present but inert is PASS to a grep and nothing to a user.
    #
    # Exits 2 when no opt-in profile is enabled on this machine; the printed
    # reason names the switch. See
    # docs/superpowers/specs/2026-11-30-upstream-feature-adoption-design.md.
    'scripts/test-upstream-features.ps1'
    # AGENT FILE CAPABILITY, registered 2026-11-30 the hard way. A guardrails
    # change used `allowed_tools`, which the provider reads as "permit ONLY
    # these", and silently disabled bash/write_file/read_file/present_files plus
    # every MCP tool. The agent answered "I encountered a guardrail restriction
    # that prevents me from using the `write_file` tool" - and EVERY gate here
    # stayed green, because none of them drove a run that WRITES.
    #
    # A suite with no file-writing run cannot tell a working agent from a
    # crippled one. This one asks the agent to write a nonce-named file and read
    # its own content back, and fails on the refusal shapes (guardrail denial,
    # "not in allowlist", BLOCKED:). Mutation-tested: reintroducing the allowlist
    # makes it fail with the exact message seen in production.
    'scripts/test-agent-file-capability.ps1'
    # AGENT -> MCP END TO END, registered 2026-10-31. smoke-full-stack.ps1 said so
    # itself: "agent->MCP invocation NOT exercised ... there is no committed
    # agent-run E2E". Every other MCP gate proves advertisement or argument
    # translation; none proves the agent can start and CALL. The cost of that gap was
    # measured: one unescaped brace in the prompt made EVERY run die at construction
    # (KeyError: '"command"') and the full suite stayed green.
    #
    # This gate starts a run whose prompt cannot be answered without a tool call and
    # asserts a real advertised tool name appears in the payload, with a result.
    # Red-checked by reintroducing the brace: E3 and E4 fail, and the container log
    # shows the same KeyError.
    'scripts/test-agent-mcp-e2e.ps1'
    # qm CURRENTNESS, registered 2026-10-18. `install.ps1 -Update` deliberately does
    # NOT restart the qm stack - "a restart of the co-working stack is user-visible
    # (qm is where staff work)" - which is the right call, and which means qm can sit
    # on stale definitions or a stale .env indefinitely while -Update reports success.
    # That is exactly what happened: qm held a pacgate-api password the API rejected,
    # through every update and a fully green suite.
    #
    # The answer is not to auto-restart a staff-facing stack. It is to make staleness
    # visible so the operator restarts when nobody is mid-session. This gate is
    # read-only - it starts nothing and restarts nothing.
    #
    # Q1 compares the staged deploy against tracked source (the -Update re-stage), by
    # content, so a silently-failed stage that leaves last release's definitions is
    # caught. Q3 compares each running container's LIVE env against its .env, which is
    # the check that catches a corrected file the container never picked up.
    # Exits 2 when qm is not deployed, since that is normal on a box without it.
    'scripts/test-qm-currentness.ps1'
    # THE SANDBOX IMAGE'S OWNER, registered 2026-12-12. `audit-qm-bootstrap` already
    # asserts the image is PRESENT - it caught the 5.0 GB image vanishing - but a
    # detector is not a keeper, and nothing put it back.
    #
    # The absence had no enemy: no script in this repo prunes. The image simply had
    # no owner, because SANDBOX_BACKEND=local destroys its container between turns and
    # an unreferenced image is what any disk reclaim collects. A stopped holder makes
    # it unattractive to `docker image prune -a`; proven with a positive control, where
    # an unreferenced test image was deleted by the same prune that spared this one.
    #
    # -Verify only reads. Establishing the holder is the installer's job.
    'scripts/selftest-qm-sandbox-keeper.ps1'
    # THE TOKEN THAT KEEPS EXPIRING, registered 2026-12-12. Expired twice; both
    # times every container reported healthy while the /api/pacgate proxy and the
    # sanitizer review panel returned 401/503.
    #
    # It cannot be made non-expiring: `pacgate_auth` asserts SERVICE_TOKEN_TTL_HOURS
    # <= 12, and pacgate-api has no refresh endpoint. The supported path is a re-mint
    # with the token's own scope, which the Python adapters already do and the
    # frontend proxy did not. This asserts the renewer preserves scope, refuses
    # without companion credentials, and recreates the consumer.
    'scripts/selftest-frontend-token-renewer.ps1'
    # THE TWO CEILING THAT DISAGREED, registered 2026-12-12. recursion_limit was
    # raised to 2000 while the token budget stayed at 2M, so the budget bound at ~65
    # agent turns against recursion's ~125 and every document build died at the
    # budget with steps left. A raise that cannot move the binding constraint is the
    # defect this asserts against.
    'scripts/selftest-budget-vs-recursion.ps1'
    # A CAPPED RUN MUST STILL DELIVER. The token budget strips tool_calls and takes
    # the NORMAL completion path, but the last-mile rescue lived only in the
    # GraphRecursionError handler, so budget-capped runs reported "no produced output
    # artifact was presented" next to a finished .docx.
    'scripts/selftest-capped-delivery.ps1'
    # UPSTREAM DRIFT, registered 2026-11-23 - the gate that was missing.
    #
    # The qm pin sat 14 releases behind upstream stable and NOTHING in this repo ever
    # asked upstream what the current version was. Every gate asked a local question
    # (staged copy matches tracked, config agrees with the pin's manifest, container is
    # healthy) and all of them stayed green while the dependency aged.
    #
    # This reports the drift and, crucially, whether the bump is CONFIG-COMPATIBLE - the
    # only thing that decides the cost. `qm check` against our config is the honest test
    # because it is the same command setup-qm.ps1 runs, and it aborts the client install
    # when it fails.
    #
    # It exits 0 by design. A newer upstream release must not turn the suite red: that
    # would be a gate failing on someone else's release schedule, which is how red stops
    # meaning anything. The suite makes the drift VISIBLE; choosing when to move is a
    # decision for the team.
    'scripts/test-qm-upstream-drift.ps1'
    # BROWSER-ORIGIN and OAuth reachability, registered 2026-10-19.
    #
    # This is the gate whose ABSENCE let a client-facing auth breakage ship through
    # a fully green 40-gate suite. test-lane-connectivity.ps1 probes from INSIDE
    # containers, so it proves service-to-service lanes; it never sends a browser
    # Origin header. The auth gates therefore all passed while every sign-in from
    # another computer returned 403 - refused BEFORE authentication, so it read as
    # "blocked from OAuth" rather than as a wrong password.
    #
    # O1  every origin this machine advertises is not 403 (422/400/401 = reached auth)
    # O2  the frontend port :8090 is represented, not just the ingress port
    # O3  DEER_FLOW_TRUSTED_ORIGINS covers the machine and matches GATEWAY_CORS_ORIGINS
    # O4  both allowlists are substitution-derived from one value
    # O5  the OIDC discovery document advertises a browser-reachable issuer
    #
    # O5 exists because OAuth is a BROWSER redirect: the issuer is resolved on the
    # user's machine, so a localhost issuer sends every remote user to their own
    # loopback and sign-in can never complete - with no server-side error at all.
    # Token exchange keeps working via the in-cluster OIDC_TOKEN_ENDPOINT, which is
    # why a server-side probe passed while browser sign-in was dead.
    #
    # It sends a deliberately WRONG credential (creates no state) and exits 2 when
    # the stack is down, so a clean machine is not a false red.
    'scripts/test-origin-coherence.ps1'
    # STACK VERSION COHERENCE, registered 2026-10-23 from the AIPC field reports.
    #
    # Two machines deployed 0.2.2, both reported "all gates passed", and both were
    # running broken stacks. The same state was reproducible here: four of five
    # services executing 0.2.1 images while pacgate-api had been recreated on 0.2.3,
    # and this runner printed ALL 47 GATES PASSED.
    #
    # Nothing was lying - every existing version gate looks at ONE service.
    # test-staleness-probe and test-version-marker-against-image both inspect
    # pacgate-api only; test-release-provenance reads the REGISTRY, not running
    # containers; test-compose-healthchecks asserts healthcheck presence, not image
    # identity. So a stack can be arbitrarily mixed and all of them stay green.
    #
    # It matters because a PARTIAL recreate leaves the rest behind. `docker compose
    # up -d` DOES recreate a container whose image TAG changed (proved with a
    # throwaway project), so a full `install.ps1 -Update` moves every service - but
    # recreating one service to verify a release leaves the others on the previous
    # one, which is exactly what happened here: pacgate-api was recreated 21 minutes
    # after the v0.2.3 tag while the other four still carried 0.2.1 images from the
    # previous day. Most services bind-mount their code, which hides the gap - but
    # ocr-service has NO bind mounts, so it really did run the old app.py. Verified:
    # the 0.2.1 container still carried the unguarded
    # `box, (text, _conf) = line[0], line[1]`, so one malformed OCR line marked the
    # whole page incomplete; 0.2.2 skips the bad line and keeps the rest.
    #
    # It compares EVERY pinned release service at once, and exits 2 when the stack
    # is down so a clean machine is not a false red.
    'scripts/test-stack-version-coherence.ps1'
    # Proves the gate above can REJECT, which it demonstrably could not before.
    #
    # It asserted `.Config.Image` - the create-time tag string - against the compose
    # pin. Both come from the same compose file, so it was a tautology that survived
    # the 2026-11-22 incident it exists for: `ocr-service` ran locally-built bytes
    # under the release tag while this gate reported PASS. Reproduced on this box by
    # re-pointing `pacgate-api:0.2.37` at `alpine:3.20`.
    #
    # Registered alongside the gate rather than left to a manual run, for the reason
    # test-pdf-freshness-mutations.ps1 records: a gate whose only evidence is a green
    # run has not been tested at all.
    'scripts/test-coherence-mutations.ps1'
    # THE MUTATION-HARNESS RECOVERY, registered 2026-12-29.
    #
    # scripts/lib/mutation-harness.ps1 auto-recovers from an interrupted run by
    # restoring `.git/mutation-guard-backup`. The backup is a byte snapshot of the
    # tree as it was WHEN THAT RUN STARTED, so a leftover backup from an earlier
    # session "restored" old bytes over every legitimate edit made since. It
    # happened on 2026-12-29: the coherence mutation suite restored a stale
    # install.ps1 and erased the installer dirty-guard fix. The harness now
    # journals the mutated bytes and refuses unless disk still matches; this
    # gate asserts the four recovery cases against the REAL harness.
    'scripts/test-mutation-harness-recovery.ps1'
    # THE STALE-LITERAL GUARD, registered 2026-11-23 while fixing exactly this class.
    #
    # Plan 035 §7.2 said this was "worth adding when someone next touches the gate
    # harness". Then four gates were found probing the qm PORTAL port after the
    # 0.1.18 topology deleted it - benchmark-round-trips, smoke-full-stack,
    # test-lane-connectivity, test-legal-journey - each reporting a healthy stack as
    # down. The guard caught two of those four that a manual sweep had missed, and
    # fixing them turned test-legal-journey from "some lanes were NOT verified" into
    # "all lanes verified".
    'scripts/test-stale-literal-guard.ps1'
    # THE MCP TOOL SURFACE, registered 2026-10-23 from the same field reports.
    #
    # One AIPC lost ALL of its MCP tools and the 47-gate suite stayed green. The
    # trigger there was fork-local, but the gap it exposed is real here: nothing
    # asserted that pacgate-mcp still ADVERTISES its tools.
    #   test-mcp-401-retry.ps1 -> the retry path, SDK stubbed, no server
    #   test-officecli-mcp.ps1 -> officecli's stdio surface, not pacgate's
    #   smoke-full-stack.ps1   -> counts "3 MCP servers enabled"; counting a server
    #                             is not testing its tools
    #
    # A tool that disappears - a decorator lost in a refactor, an import that
    # silently fails, a server that starts but registers nothing - is invisible to
    # all three and presents to a lawyer as "the assistant cannot do that any more".
    #
    # It asserts the SET of names, not the count: a count passes when one tool is
    # swapped for another. The expected set is derived from server.py, so adding a
    # tool needs no edit here while REMOVING one still fails - the source and the
    # deployed surface cannot drift. Mutation-tested by renaming a decorator.
    'scripts/test-mcp-tool-surface.ps1'
    # DOCX REDLINE contract, registered 2026-11-22 with pacgate_redline_*. The
    # surface gate above proves the three redline tools are ADVERTISED; this proves
    # the engine behind them still emits Word tracked changes that round-trip. The
    # load-bearing assertions are that ACCEPTING every revision reproduces the
    # revised document exactly and REJECTING every revision reproduces the original
    # - a redline that fails either is silently wrong, because the reviewer sees a
    # plausible diff and approves text neither document contains. It also asserts
    # CJK granularity by SPAN (no single revision covering >=50% of the document),
    # because the alternative engine replaced whole Chinese sentences for lack of
    # whitespace to tokenise on. Mutation-tested: the engine's default author
    # "Docxodus" and a whole-sentence replacement both fail it.
    'scripts/test-docx-redline.ps1'
    # ERROR RESULTS MUST BE ACTIONABLE, registered 2026-11-22 (plan 035 P1, idea
    # taken from OpenDCAI/DataFlow-WebUI's `PipelineValidationIssue`, which carries
    # `suggested_fields` + `repair_hint`). A failure that only DESCRIBES the fault
    # leaves an agent nothing to change, so it re-issues the same call - and the
    # measured signal here is 1,303 model calls for 16 user messages. Three shapes
    # are locked: unconfigured service (retry is pointless -> say so), truncated
    # clause (emit the COMPUTED split size from laya's own read/dropped numbers),
    # and language-withheld verdict (name the substitute tool AND its arguments).
    # Mutation-tested: renaming `"repair_hint":` to `"repair_tip":` fails it. The
    # first version of this gate passed that mutation because the function's comment
    # mentions the key - the assertion now strips comments and requires the JSON key.
    'scripts/test-mcp-repair-hints.ps1'
    # MCP ARGUMENT path translation, registered 2026-10-30. `test-mcp-tool-surface`
    # proves the tools are ADVERTISED; this proves they can accept a path. The
    # measured failure was officecli returning "Could not find a part of the path"
    # for /mnt/user-data/outputs/x.docx, because MCP arguments were the one input
    # the sandbox never translated. The subtler half is that a naive patch no-ops:
    # without InjectedToolArg the injected ToolRuntime never reaches the tool
    # closure, so the rewrite has no thread context. Static checks plus a live
    # mount assertion and a real import of the tool surface.
    'scripts/test-mcp-argument-paths.ps1'
    # BAKED PATCH PARITY, registered 2026-10-30. Two patches are both COPYed into
    # the deer-flow image and bind-mounted over the same destination. The Dockerfile
    # claimed they "cannot diverge" because they point at the same file - false as
    # soon as the source changes without a rebuild. Measured: the 0.2.7 image's baked
    # copy still defaults the recursion budget to 100. The mount masks it today, so
    # the gate does not fail on drift; it fails when a baked patch has NO mount
    # (which would make the stale bake live) and warns when the bake is stale.
    'scripts/test-baked-patch-parity.ps1'
    # PROVES the /initialize setup-token gate actually discriminates. Registered
    # 2026-11-11: an audit of the setup-token surface found this gate existed,
    # passed, and was wired into no suite, so nothing would have noticed it
    # breaking. That is the failure mode test-mcp-401-retry.ps1 was created for.
    #
    # It matters more here. POST /api/v1/auth/initialize creates the FIRST admin
    # and is necessarily unauthenticated; if the token check regressed, a fresh
    # install would be claimable by anyone who can reach it, and every other gate
    # would stay green. It starts its own throwaway container because env cannot be
    # injected into a running one, and exits 2 - never 0 - when it cannot resolve a
    # network, so "cannot check" is not reported as a pass.
    'scripts/test-initialize-gate.ps1'
    # PROVES self-registration is refused on BOTH ports - through nginx and directly
    # against the frontend - so a bypass cannot hide behind the proxied path.
    # Registered 2026-11-11 for the same reason as the gate above. It asserts the
    # user count is UNCHANGED, so it proves nothing was created rather than only
    # that the response looked like a refusal. Needs the stack up.
    'scripts/test-auth-registration-gate.ps1'
)


$measurements = @(
    # RETRIEVAL QUALITY, registered 2026-11-30. The bundle review calls this "the
    # weakest link in the plan": every other gate proves plumbing, and none asked
    # whether the chunk that came back is the chunk that answers the question. So
    # a retrieval change had no way to be judged and a regression no way to be
    # caught.
    #
    # It lives in MEASUREMENTS, not $gates, on purpose: it reports a quality
    # score, and a score is a baseline to compare against, not a pass/fail line
    # that should block a build. Its FIRST baseline is 1/6 - which is the point.
    # The failure it catches is real and currently shipping: a query whose answer
    # sits in one chunk of 119 returns the neighbouring contract's boilerplate.
    #
    # Cases are frozen in scripts/eval/kb-retrieval-cases.json, derived from the
    # corpus by `-Derive`. Deriving them at run time from what search returns
    # would make the eval agree with the thing it grades.
    'scripts/test-kb-retrieval-quality.ps1'
    'scripts/audit-aipc-update-coverage.ps1'

    # IS THE CONTEXT-PRESSURE HINT ACTUALLY HELPING? Registered 2026-11-08.
    #
    # The hint is advisory text, so it cannot be asserted the way a clamp can.
    # MEASURED: that judgement had NO SENSOR - runs.total_input_tokens is
    # cumulative, token_usage_by_model is an aggregate, and middleware_tokens is 0,
    # so neither per-call pressure nor a re-read count was answerable.
    #
    # The recovery patch now writes one JSONL row per summarization pass and
    # scripts/fold_telemetry_report.py turns it into tokens_at_fold and
    # retouch_ratio (tool_calls / distinct_payloads). It belongs in $measurements,
    # NOT $gates: exit 2 ("no fold recorded yet") is the normal state on a quiet
    # box and must never fail the suite. A green result here means the sensor
    # works, not that the hint works - the ratio is read per run against that
    # run's own work, never against a fixed threshold.
    'scripts/fold-telemetry-report.ps1'

    # IS THE 0.85 BAND DERIVED OR GUESSED? Registered 2026-11-08.
    #
    # The band was an estimate. This reads the LangGraph checkpoint database -
    # every recorded conversation state - because the fold log is empty until a
    # fold happens, and on this workload none has. Measured 2026-11-08, 15 busiest
    # threads: peak tokens median 16,847 / max 24,910 against a 36,000 trigger, so
    # 0 of 15 reach it and the band fires on 0 of 15. Retouch ratio median 1.0.
    #
    # That output is the point: it proves the hint is silent because there is no
    # pressure, not because it is broken, and it warns against lowering the band
    # to manufacture a firing. A measurement, not a gate - a workload with no long
    # runs is healthy, not failing.
    'scripts/calibrate-context-band.ps1'

    # Is the convergence prompt actually holding? Six runs were killed by
    # "Recursion limit of 1000 reached" at 115-118 LLM calls. The fix is a PROMPT
    # change, which cannot be asserted the way a clamp can: only a run long enough
    # to approach that wall can demonstrate it, and every gate here uses short
    # probes. This reports the deepest post-fix run and any recursion error since
    # the baseline, and exits 2 while nothing has gone deep enough - so "not
    # exercised" can never be misread as "verified". A measurement, not a gate,
    # for exactly that reason.
    'scripts/audit-recursion-regressions.ps1'

    # Can Docker actually pull and install anything right now? Runs the probe a
    # build would need and, on failure, names the CAUSE (dead system proxy vs a
    # genuine outage) instead of leaving an SSL EOF to be interpreted. Added after
    # a full wrapper-image rebuild failed at `pip install` with
    # SSLEOFError against pypi.org from INSIDE the daemon while the host reached
    # pypi fine. Exit 2 when the daemon is down; exit 1 when egress is genuinely
    # broken, which is real work to fix rather than a code defect.
    'scripts/preflight-docker-egress.ps1'
    # Runtime counterpart of test-workflow-compose-wiring.ps1: asserts the API
    # actually SERVES the firm's library (222 workflows / 46 categories) rather
    # than the 10 built-ins. A measurement, not a gate, because it needs the
    # stack up and credentials - it exits 2 for "could not check" when either is
    # missing, and exit 2 must never be read as a failure of the CODE.
    'scripts/test-workflow-library-served.ps1'
    # Counts rows already mislabeled `sanitized` that still carry raw PII, and
    # names the affected documents. A MEASUREMENT rather than a gate because the
    # code fix is forward-only: an affected row needs a human to re-sanitize or
    # delete it, and no commit can turn this green. See
    # deploy/defects/DEFECT-sanitized-content-not-served.md.
    'scripts/audit-sanitized-chunk-egress.ps1'

    # Is our deer-flow patch stack still coherent against upstream? The ONLY gate
    # that compares the patches to the revisions they patch, and the rebase at
    # 2.1.0 cannot be planned safely without it. It lives under MEASUREMENTS rather
    # than GATES because it needs a gitignored working checkout of bytedance/deer-flow
    # at deploy/deer-flow-src, which a clean clone does not have - it now exits 2
    # (CANNOT CHECK) in that case instead of throwing, which is what makes it safe
    # to register at all. When the checkout IS present it is a real check: exit 0
    # requires every patched upstream path to still exist at the target revision.
    'scripts/audit-deer-flow-patches.ps1'

    # THE WAL CEILING, not just the WAL's current size.
    #
    # test-deer-flow-checkpoints already asserts the WAL is under 512 MB right now,
    # but nothing kept it there. Measured 2026-12-13: the WAL reached 680.8 MB and
    # STAYED there across restarts, and SQLite documents the consequence precisely -
    # "read performance deteriorates as the WAL file grows in size since each reader
    # must check the WAL file, and the time needed to check the WAL file is
    # proportional to the size of the WAL file."
    #
    # That is the mechanism behind the 647 chat-page 500s: the page fans out ~15
    # concurrent reads (scheduled-tasks, subagent-batches, features, skills,
    # messages/page, token-usage) and every one of them pays the WAL scan. A 681 MB
    # WAL across fifteen simultaneous readers against a 15.9 GB store is how short
    # queries turn into 500s.
    #
    # This runs as a MEASUREMENT because it is a capacity/tuning signal with a real
    # remedy (truncate, then set the ceiling) rather than a hard pass/fail on a build.
    'scripts/test-wal-ceiling.ps1'

    # Auxiliary model lanes must be pinned BY NAME. Registered 2026-10-17, after
    # `title.model_name` was found unset in BOTH shipped configs - which sent title
    # generation to `models[0]`, a 25 GB `ollama ps` resident, on EVERY new thread.
    # On the 16 GB AIPC dGPUs that model does not fit, so it either OOMs or evicts
    # the model the user's chat is already on; the following call pays a full reload
    # and the 420 s stream idle watchdog eventually kills it.
    #
    # The memory lane was pinned for the SAME class of bug on 2026-10-07 (a 43k-token
    # loop on the single Ollama runner slot). The title lane was missed, and
    # `summarization` was missed too - measured the same day to fall back to
    # models[0] as well, because the middleware builds its own model and never
    # receives the chat model. Nothing in the repo asserted what an auxiliary lane
    # resolves to, so all three could regress silently.
    #
    # STATIC - reads the two tracked configs only, no containers and no YAML module
    # (the AIPCs ship Windows PowerShell 5.1, which has no ConvertFrom-Yaml).
    # Red-checked by reintroducing each pin's removal and by pinning a non-existent
    # model name; the summarization assertions correctly SKIP when that lane is
    # disabled, since deer-flow defaults `enabled` to false.
    'scripts/test-auxiliary-model-pins.ps1'

    # Capacity fitness, registered 2026-10-17. `audit-model-tags.ps1` already gates
    # tag OBTAINABILITY (HTTP 404 at runtime); nothing gated whether a tag can
    # actually RUN on the smallest supported client GPU, and those are different
    # failures - an un-fittable model pulls fine, lists fine, then spills to CPU or
    # evicts the chat model.
    #
    # The dev box for this project has a 96 GiB iGPU carve-out, so every over-cap
    # model runs there happily and the defect is invisible until it reaches a 16 GB
    # AIPC. That is precisely why this needs a gate rather than a review.
    #
    # PROMOTED TO A GATE 2026-10-19. It was registered here because "which models
    # the SHIPPED roster offers is a product decision that is still open". That
    # call is now made: a model larger than the target card cannot ship as a
    # default - on a 16 GB AIPC it does not error, it spills to CPU and presents
    # as a hang, which is the symptom that made these machines look broken.
    #
    # It is enforced through scripts/test-aipc-capacity-fit-strict.ps1 (registered
    # in $gates), not from here. This loop ignores exit codes by design, and the
    # script only fails under -Strict - so registering it here would have kept
    # reporting green while the 17 GB mid tier shipped. Kept in the measurements
    # list so the full size table is still printed on every suite run.
    'scripts/test-aipc-capacity-fit.ps1'
)

# Cross-stack credential agreement, registered 2026-10-17. This is the gate
# whose ABSENCE let a real divergence survive: the deployment has TWO .env files
# (client-bundle/.env and client-bundle/qm-pacgate/.env, separate compose projects
# at separate directories), and four keys are shared BY VALUE with nothing
# synchronising them. PACGATE_API_PASSWORD diverged, so qm-pacgate-core held a value
# that returns 401 against pacgate-api - proved by login probe, 200 vs 401.
#
# The whole 39-gate suite stayed green through it, because every existing test
# drives pacgate-api using client-bundle/.env and NOTHING crossed the stack
# boundary. Registered as a GATE, not a measurement: there is no judgement call
# here, shared secrets agreeing is a hard requirement.
#
# It exits 2 (CANNOT CHECK) on a fresh clone where neither .env exists - those
# files are gitignored and per-machine by design.
$gates += 'scripts/test-cross-stack-credentials.ps1'
# E2E CREDENTIAL VALIDITY, registered 2026-11-05.
#
# The gate above answers "do the two env files AGREE?"; this one answers "is each
# credential this lane depends on still VALID right now?". Different failure
# shapes: disagreement 401s one side, staleness 401s every side at once.
# Exits 2 when the stack is down, so it is a normal skip on a dev box.
$gates += 'scripts/audit-e2e-credentials.ps1'
# CROSS-MACHINE TRANSFER, registered 2026-10-19.
#
# The question "how do Matters, skills, tools, templates and recorded matters
# reach the other AIPC?" had NO answer in this repository - no export route, no
# import route, no replication script, no documentation. It was not broken, it
# had never been built, and a capability that does not exist passes every gate
# because nothing asserts that it should.
#
# This gate asserts the capability exists and stays coherent: the tool parses,
# every API route it calls is actually served by pacgate-api, it is keyed on the
# natural keys that exist (tenant slug, user email, matters.external_key) rather
# than on per-machine uuids, it never deletes a matter, and it moves no password
# hashes. Those are exactly the ways a sync tool fails destructively.
#
# It is static (no live stack needed), so it runs everywhere.
$gates += 'scripts/test-sync-capability.ps1'
# AIPC CAPACITY, promoted from a measurement to a gate 2026-10-19.
#
# The model roster decision was left open on purpose ("which models the SHIPPED
# roster offers is a product decision"). It is now made: a model larger than the
# target card cannot ship as a default. On a 16 GB AIPC an over-cap tag does not
# error - Ollama spills to CPU and the run presents as a hang, which is the exact
# symptom that made the AIPCs look broken.
#
# The capacity SCRIPT is still listed in $measurements so its full size table is
# printed on every run, but that loop ignores exit codes by design. This wrapper
# supplies -Strict and is what actually blocks.
$gates += 'scripts/test-aipc-capacity-fit-strict.ps1'
# THE INSTALL-TIME STOP FOR AN UNRUNNABLE DEFAULT, registered 2026-11-23.
#
# The two entries above judge the ROSTER against the 16 GB reference card. That is
# a review-time question, and it is the wrong one at the point of install: measured
# 2026-10-05 on a 4 GB Radeon 8060S, every active entry was over-cap while the
# suite reported FITS, because it was judging a card that was not present.
#
# `models[0]` is also not a roster preference. It is the default a new session
# starts with, so an over-cap default is a stack that cannot answer its first
# question - and it fails three stages later as an agent crash, not as a capacity
# error. deploy/client-bundle/install.ps1 now STOPS on that host unless the
# operator passes -AllowCloudDefault (options C, then B opt-in; verified report
# 7.1).
#
# This gate proves that stop actually stops, and that the opt-in stays opt-in - a
# client must never start sending prompts to ollama.com because an installer
# decided its GPU was small.
$gates += 'scripts/test-model-default-capacity.ps1'
# SKILLS AND WORKFLOW TEMPLATES, registered 2026-10-19.
#
# These are declared must-haves on every machine, and NOTHING asserted them. The
# suite had gates for MCP (2) and workflows (7) but zero for skills, and zero that
# treated the template lane as an artifact set with a tracked source and a shipped
# copy that must agree.
#
# The trap it closes: the skills do NOT ship inside the digest-pinned sandbox
# image. Inspecting ghcr.io/jzkk720/pacgate-sandboxes at its pinned digest shows
# tools (pacgate-qm, firecrawl-qm, claude, codex) and not one SKILL.md. Skills
# arrive only through the compose bind-mount plus the tracked directory, so
# deleting or renaming that directory breaks every machine at once with no build
# failure and no error - the agent simply stops discovering a capability.
#
# K1 every tracked skill has SKILL.md with usable frontmatter (name+description)
# K2 the bind mount is present, since the image carries no skills
# K3 the tracked template set matches the shipped client-bundle copy
# K4 every template declares id, name and steps
#
# Static, so it runs everywhere. Red-checked two ways: deleting a SKILL.md and
# stripping another's frontmatter each make it exit 1.
$gates += 'scripts/test-skills-and-templates.ps1'

# SKILL EVOLUTION, registered 2026-10-30.
#
# Self-evolving legal skills were entirely config-gated and nothing asserted the
# gate: on 0.2.7 the live container loaded ZERO skills, `skill_manage` was not
# bound, and the skills root defaulted to a path that is neither in the image nor
# on a volume. Turning it on is two keys and one path, and a future edit could
# silently revert any of them.
#
# The second half is the one worth a gate. On the 0.2.x stack a skill's
# `allowed_tools` was unioned across loaded skills and could amputate the tool
# surface; 2.2.0 made it non-enforced compatibility metadata. What still breaks
# silently in 2.2.0 is a seed whose `allowed-tools` fails to parse - the loader
# drops the skill with a single log line and the agent ships without a playbook
# the firm relies on. This asserts the seeds load and the playbooks' tools bind.
#
# E1 skill_evolution.enabled is true                (else skill_manage is unbound)
# E2 skills.path is on the persistent .deer-flow volume
# E3 both compose lanes mount the seed corpus read-only
# E4 every seed's name matches its directory and has a matchable description
# E5 any declared allowed-tools parses (a parse failure silently drops the skill)
# E6 live: the running stack loads the seeds and the playbooks' tools are bound
$gates += 'scripts/test-skill-evolution.ps1'

# BUNDLED DEFAULT LEGAL SKILLS, registered 2026-12-27 (plan 043).
#
# The 百宸 dual-skill v1.1.0 archives and the repacked IMA 1.1.10 seed are now
# vendored read-only under deploy/client-bundle/deer-flow-skills/. A client
# previously installed a partial text-only copy (4-byte test logo). This gate
# pins EVERY file sha256 so a Windows CRLF checkout, a partial copy or a stray
# edit cannot ship bytes that differ from the reviewed release.
$gates += 'scripts/test-bundled-legal-skills.ps1'
# The live SkillScan over the same seeds with the reviewed waiver list
# (deer-flow-skills/skillscan-waivers.json). Exit 2 when deer-flow is not
# running (the scanner lives in the image).
$gates += 'scripts/test-bundled-skill-scan.ps1'

# LAYA DECISION ENGINE, registered 2026-11-29.
#
# This gate existed and worked - 43 assertions covering the baked weights, the
# dual-form abstention handling, the truncation guard, and a live English
# round-trip - but it was in NO suite array, so the runner never invoked it. A
# working guard nobody calls is the same as no guard: the laya service could
# regress, or lose the profile wiring entirely, and the suite would stay green.
#
# Safe to run on a machine that never opted in: with no laya container at all it
# SKIPs the live block and exits 0. An existing-but-stopped container is a FAIL,
# which is correct - that means the profile was enabled and the service died,
# most often a cache missing a checkpoint LAYA_MODELS names.
#
# L1-L10 static: the tools ship, the profile is declared, the weights are baked
#               and no mount shadows them, every configured checkpoint loads
# L11 abstention survives the round trip; a partial read is never presented as a
#               verdict
# live: an English clause actually comes back graded
$gates += 'scripts/test-laya-tools.ps1'
$gates += 'scripts/test-stage-laya-models.ps1'
# Offline unit test for the live test-legal-journey.ps1 OpenViking recall probe
# (collision-proof fused-hex matter name + match predicate + timeout wiring).
$gates += 'scripts/test-legal-journey-recall-probe.ps1'

$failed = @()
$registeredPasses = 0
$registeredSkips = 0
$registeredMissing = 0
$measurementCompletes = 0
$measurementOpen = 0
$measurementSkips = 0

# Suite launcher. Windows PowerShell 5.1 machines have no `pwsh`; hardcoding the
# launcher made the runner "pass" 34 suites it never ran (each invocation failed
# "command not found" and the stale $LASTEXITCODE read as 0). Prefer pwsh 7 when
# installed, fall back to powershell.exe, and record which one ran.
$psLauncher = if (Get-Command pwsh -ErrorAction SilentlyContinue) { 'pwsh' } else { 'powershell' }
Write-Host "suite launcher: $psLauncher" -ForegroundColor DarkGray

Write-Host '=== Gates (non-zero exit = FAILURE) ===' -ForegroundColor Cyan
foreach ($s in $gates) {
    if (-not (Test-Path $s)) {
        Write-Host ("  SKIP {0} (missing)" -f (Split-Path $s -Leaf)) -ForegroundColor Yellow
        $registeredMissing++
        continue
    }
    $out = & $psLauncher -NoProfile -ExecutionPolicy Bypass -File $s 2>&1
    $code = $LASTEXITCODE
    $tail = (($out | Where-Object { $_ -match '\d+ passed|ALL .*PASSED|RESULT|members present' } | Select-Object -Last 2) -join ' ; ')
    if ($code -eq 0) {
        Write-Host ("  PASS {0,-46} {1}" -f (Split-Path $s -Leaf), $tail) -ForegroundColor Green
        $registeredPasses++
    }
    elseif ($code -eq 2) {
        # Exit 2 = CANNOT CHECK, the same contract the live-stack loop below
        # honours. This loop did NOT honour it, which contradicted this file's own
        # header: it already documents that test-workflow-compose-wiring.ps1 and
        # test-handoff-command-safety.ps1 exit 2 for "environment is wrong", yet a
        # red run was produced anyway. That is red-for-the-wrong-reason on a clean
        # machine, the exact thing the header warns teaches people to ignore the
        # suite.
        #
        # It is also required by the release window. A version bump names an image
        # that does not exist until the tag finishes building, so
        # test-version-marker-against-image.ps1 has nothing to assert and exits 2
        # (see scripts/lib/Release-ImageState.ps1). Counted as a failure, that
        # turned five gates red on 0.1.28 with messages that all read as product
        # faults; none of them were one.
        #
        # This is a carve-out on the EXIT CODE only, never on an assertion: a real
        # failure still exits 1 and is still red, and a skip is always printed
        # rather than absorbed.
        Write-Host ("  SKIP {0,-46} CANNOT CHECK (exit 2) {1}" -f (Split-Path $s -Leaf), $tail) -ForegroundColor Yellow
        $registeredSkips++
    }
    else {
        Write-Host ("  FAIL {0,-46} exit={1} {2}" -f (Split-Path $s -Leaf), $code, $tail) -ForegroundColor Red
        $failed += $s
    }
}

Write-Output ''
Write-Host '=== Measurements (exit code is the RESULT, not a failure) ===' -ForegroundColor Cyan
foreach ($s in $measurements) {
    if (-not (Test-Path $s)) {
        Write-Host ("  SKIP {0} (missing)" -f (Split-Path $s -Leaf)) -ForegroundColor Yellow
        $measurementSkips++
        continue
    }
    $out = & $psLauncher -NoProfile -ExecutionPolicy Bypass -File $s 2>&1
    $code = $LASTEXITCODE
    $gaps = (($out | Where-Object { $_ -match 'covered by -Update|still needing a human' }) -join ' ; ')
    if ($code -eq 2) {
        # CANNOT CHECK. Reported as SKIP, never as "open work remains": a missing
        # prerequisite (no deer-flow checkout, stack down, no credentials) is not
        # evidence that the work is unfinished, and labelling it that way would
        # quietly turn every measurement into a permanent yellow.
        $why = (($out | Where-Object { $_ -match 'CANNOT CHECK' } | Select-Object -Last 1) -join ' ')
        if (-not $why) { $why = 'CANNOT CHECK' }
        Write-Host ("  {0,-46} {1}" -f (Split-Path $s -Leaf), $why) -ForegroundColor Yellow
        $measurementSkips++
        continue
    }
    $label = if ($code -eq 0) { 'complete' } else { 'open work remains' }
    $c = if ($code -eq 0) { 'Green' } else { 'Yellow' }
    $clean = ($gaps -replace '\s+', ' ').Trim()
    Write-Host ("  {0,-46} {1}  [{2}]" -f (Split-Path $s -Leaf), $label, $clean) -ForegroundColor $c
    if ($code -eq 0) {
        $measurementCompletes++
    }
    else {
        $measurementOpen++
    }
}

Write-Output ''
Write-Host '=== Live-stack gates (exit 2 = CANNOT CHECK, not a failure) ===' -ForegroundColor Cyan
foreach ($s in $liveStackGates) {
    if (-not (Test-Path $s)) {
        Write-Host ("  SKIP {0} (missing)" -f (Split-Path $s -Leaf)) -ForegroundColor Yellow
        $registeredMissing++
        continue
    }
    $out = & $psLauncher -NoProfile -ExecutionPolicy Bypass -File $s 2>&1
    $code = $LASTEXITCODE
    $tail = (($out | Where-Object { $_ -match '\d+ passed|ALL .*PASSED|RESULT|CANNOT CHECK|members present' } | Select-Object -Last 2) -join ' ; ')
    if ($code -eq 0) {
        Write-Host ("  PASS   {0,-44} {1}" -f (Split-Path $s -Leaf), $tail) -ForegroundColor Green
        $registeredPasses++
    }
    elseif ($code -eq 2) {
        # Reported, never silently absorbed: a "cannot check" must never be read
        # as a pass, and this label says so. Stack unreachable is not a code bug.
        Write-Host ("  SKIP   {0,-44} CANNOT CHECK (exit 2) {1}" -f (Split-Path $s -Leaf), $tail) -ForegroundColor Yellow
        $registeredSkips++
    }
    else {
        Write-Host ("  FAIL   {0,-44} exit={1} {2}" -f (Split-Path $s -Leaf), $code, $tail) -ForegroundColor Red
        $failed += $s
    }
}

Write-Output ''
$registered = $gates.Count + $liveStackGates.Count
Write-Host (
    "RESULT: registered={0} passed={1} skipped={2} missing={3} failed={4}; measurements complete={5} open={6} skipped={7}" -f
    $registered, $registeredPasses, $registeredSkips, $registeredMissing, $failed.Count,
    $measurementCompletes, $measurementOpen, $measurementSkips
) -ForegroundColor Cyan

# Split the failures into EXPECTED (named above, with a stated blocker) and REAL.
# Anything not in the map is real, so a new breakage can never be absorbed by
# accident - the exemption has to be written by hand, against a specific gate.
$expectedFailures = @($failed | Where-Object { $script:ExpectedRed.ContainsKey($_) })
$realFailures     = @($failed | Where-Object { -not $script:ExpectedRed.ContainsKey($_) })

if ($expectedFailures.Count -gt 0) {
    Write-Host ("{0} gate(s) failing as EXPECTED - blocked on an upstream release, not on code:" -f $expectedFailures.Count) -ForegroundColor Yellow
    foreach ($g in $expectedFailures) {
        $e = $script:ExpectedRed[$g]
        Write-Host ("  {0}" -f $g) -ForegroundColor Yellow
        Write-Host ("      because: {0}" -f $e.Why) -ForegroundColor DarkGray
        Write-Host ("      clears : {0}" -f $e.Clear) -ForegroundColor DarkGray
        Write-Host ("      see    : {0}" -f $e.Ref) -ForegroundColor DarkGray
    }
    Write-Host ''
}

if ($realFailures.Count -eq 0) {
    if ($registeredSkips -eq 0 -and $registeredMissing -eq 0) {
        Write-Host ("ALL {0} GATES PASSED ({1} live-stack gate(s) checked separately)" -f $registered, $liveStackGates.Count) -ForegroundColor Green
    }
    else {
        Write-Host (
            "NO GATE FAILURES: {0} passed, {1} skipped, {2} missing ({3} live-stack gates registered)" -f
            $registeredPasses, $registeredSkips, $registeredMissing, $liveStackGates.Count
        ) -ForegroundColor Green
    }
    if ($expectedFailures.Count -gt 0) {
        # Exit 0 because every remaining failure is a documented release gap. The
        # count is printed so a rising number stays visible rather than comfortable.
        Write-Host ("  ({0} expected failure(s) above are release-blocked, not code)" -f $expectedFailures.Count) -ForegroundColor Yellow
    }
    exit 0
}
Write-Host ("{0} GATE(S) FAILED:" -f $realFailures.Count) -ForegroundColor Red
$realFailures | ForEach-Object { Write-Host ("  {0}" -f $_) -ForegroundColor Red }
exit 1
