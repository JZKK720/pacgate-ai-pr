# Model Roster Profile Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship an explicit AIPC 32 GB RAM / 16 GB dGPU model profile with Qwen4 local master, Inkling Mini local sub, Inkling Small cloud master, and dedicated Nomic embeddings while preserving the compact profile.

**Architecture:** Keep the tracked DeerFlow config as the compact contract, render an ignored AIPC-specific config through a packaged PowerShell helper, and select that config plus role overrides from `install.ps1 -ModelProfile Aipc32`. Cloud master roles and provider registration are updated globally; mixed-memory capacity is evaluated separately from full dGPU residency.

**Tech Stack:** PowerShell 5.1+, Docker Compose variable interpolation, YAML/JSON line-oriented parsing, Rust constants, Ollama OpenAI-compatible endpoints, existing repository regression scripts.

**Spec:** `docs/superpowers/specs/2026-12-06-model-roster-profile-design.md`

## Global Constraints

- Cloud master: `inkling-2-small:cloud`.
- Cloud utility: `minimax-m3.1-flash:cloud`.
- Cloud specialist fallback: `deepseek-v4.1-flash:1017-cloud`.
- Local master for the AIPC profile: `qwen4:35b-a3b` (36 GB, mixed residency required).
- Local sub for the AIPC profile: `inkling-2-mini:26b-a5b` (19 GB).
- Dedicated embedding model: `nomic-embed-text:latest`, 768 dimensions.
- Compact/quick local fallback and pacgate-api Mid/Low: `nemotron-3.5-bolt:e4b-q8_0`.
- The 32 GB RAM + 16 GB RX 7600 XT AIPC may offload model layers, but neither large local model is 100% dGPU resident.
- Automatic escalation must remain local; cloud selection is explicit or an accepted QM/chat role.
- Existing `.env` and machine-specific model choices survive ordinary `-Update` runs unless the operator explicitly selects a profile.
- The installer reads `ollama list` and pulls only tags missing from the selected profile union; existing AIPC model stores are not re-downloaded.
- Do not tune RAG/OpenViking chunk sizes in this rollout.
- Use `temperature: 0.1`, `top_p: 0.9`, and reasoning suppression for utility/structured lanes unless a task-specific regression changes that.

## Review Focus

1. A fresh AIPC profile must never expose Qwen4 or Inkling Mini without also pre-pulling both tags. The profile-render/install tests must fail on a missing tag or a missing package file.
2. A 16 GB VRAM host with too little system RAM must be refused for Qwen4 instead of being reported "fit" by summing memory without a reserve. The capacity task must cover `16 GB RAM + 16 GB VRAM` as over-cap and `32 GB RAM + 16 GB VRAM` as offload-fit.
3. A normal `install.ps1 -Update` must preserve an existing explicit profile and `.env` model overrides. The installer task must test an unspecified `ModelProfile` separately from explicit `Compact` and `Aipc32`.
4. OpenViking's existing `ov.conf` must not retain the old VLM after a profile change. The installer/OpenViking test must prove both fresh render and existing-runtime merge use Qwen4.
5. Selecting Inkling Mini must not cause a 404, but it can intentionally evict Qwen4. Nemotron must remain the compact/quick fallback, while automatic AIPC auxiliary lanes stay on Qwen4.

---

## File Structure

- `deploy/client-bundle/deer-flow-config.yaml`
  - Compact tracked roster plus commented large-local model blocks consumed by the profile renderer.
- `deploy/client-bundle/render-model-profile.ps1`
  - One responsibility: render the selected DeerFlow YAML variant without mutating the source.
- `deploy/client-bundle/ollama-models.aipc-32g.txt`
  - AIPC-only local tags appended to the compact pre-pull contract.
- `deploy/client-bundle/install.ps1`
  - Resolve/persist the selected profile, pull its tag union, render the config, and write role overrides.
- `deploy/client-bundle/compose.prod.yaml` and `compose.bundle.yaml`
  - Select `DEER_FLOW_CONFIG_FILE` with the tracked compact config as fallback.
- Cloud role files:
  - `pacgate-ai/crates/pacgate-core/src/lib.rs`
  - `deploy/client-bundle/compose.prod.yaml`
  - `deploy/client-bundle/compose.bundle.yaml`
  - `deploy/qm-pacgate/qm.config.jsonc`
  - `deploy/qm-pacgate/compose.qm.yaml`
  - `deploy/qm-pacgate/register-ollama-provider.ps1`
- Capacity/test files:
  - `scripts/test-aipc-capacity-fit.ps1`
  - `scripts/test-model-default-capacity.ps1`
  - `scripts/test-model-profile-render.ps1`
  - `scripts/test-model-profile-install.ps1`
  - `scripts/test-model-role-roster.ps1`

### Task 1: Render the AIPC model profile

**Files:**
- Modify: `deploy/client-bundle/deer-flow-config.yaml`
- Create: `deploy/client-bundle/render-model-profile.ps1`
- Create: `scripts/test-model-profile-render.ps1`
- Test: `scripts/test-model-profile-render.ps1`

**Interfaces:**
- Consumes: `-Profile Aipc32`, a source `deer-flow-config.yaml`, and an output path.
- Produces: a valid YAML file whose first two active models are Qwen4 and Inkling Mini, whose existing Nemotron entry remains available as a compact/quick fallback, and whose local automatic pins all name Qwen4.

- [ ] **Step 1: Add the failing profile renderer test**

Create `scripts/test-model-profile-render.ps1` with a temporary output path. Assert:

```powershell
$firstModels -join '|' -eq 'qwen4-35b-a3b-local|inkling-2-mini-local'
$pins['memory.backend_config.model'] -eq 'qwen4:35b-a3b'
$pins['title.model_name'] -eq 'qwen4-35b-a3b-local'
$pins['summarization.model_name'] -eq 'qwen4-35b-a3b-local'
$pins['model_routing.local_model'] -eq 'qwen4-35b-a3b-local'
$pins['model_routing.cloud_model'] -eq 'qwen4-35b-a3b-local'
```

Also assert the cloud trio remains active and ordered Inkling, MiniMax, DeepSeek.
Assert Nemotron remains an active third local picker option rather than being
removed or silently retargeted.

- [ ] **Step 2: Run the test and confirm it fails**

Run:

```powershell
pwsh -NoProfile -File scripts\test-model-profile-render.ps1
```

Expected: FAIL because `render-model-profile.ps1` or the commented Qwen block is missing.

- [ ] **Step 3: Add the Qwen4 source block to the compact DeerFlow config**

Add a **commented** `qwen4-35b-a3b-local` roster block near the existing large-local entries with:

```yaml
model: qwen4:35b-a3b
max_tokens: 8192
temperature: 0.1
top_p: 0.9
supports_thinking: true
supports_vision: true
supports_reasoning_effort: true
when_thinking_disabled:
  reasoning_effort: none
```

Keep the entry inactive in the compact tracked config. Preserve the existing Inkling Mini commented block as the second profile entry.

- [ ] **Step 4: Implement `render-model-profile.ps1`**

Implement the fixed interface:

```powershell
param(
    [ValidateSet('Aipc32')]
    [string]$Profile = 'Aipc32',
    [string]$SourceConfig = '<bundle>\deer-flow-config.yaml',
    [Parameter(Mandatory)]
    [string]$OutputPath
)
```

The renderer must activate the two commented entries, move Qwen4 first and Inkling Mini second, remove any duplicate active blocks, rewrite the five automatic pins above, and leave the source file byte-for-byte unchanged. Refuse to write invalid or incomplete output instead of silently skipping a missing block.

- [ ] **Step 5: Run the renderer regression**

Run:

```powershell
pwsh -NoProfile -File scripts\test-model-profile-render.ps1
```

Expected: PASS with a valid YAML render, correct model order, converged local pins, and unchanged cloud order.

- [ ] **Step 6: Commit the profile renderer**

Commit only:

```text
deploy/client-bundle/deer-flow-config.yaml
deploy/client-bundle/render-model-profile.ps1
scripts/test-model-profile-render.ps1
```

with a message following `feat(models): render AIPC 32GB profile`.

### Task 2: Wire the profile into install and packaging

**Files:**
- Create: `deploy/client-bundle/ollama-models.aipc-32g.txt`
- Modify: `deploy/client-bundle/install.ps1`
- Modify: `deploy/client-bundle/compose.prod.yaml`
- Modify: `deploy/client-bundle/compose.bundle.yaml`
- Modify: `deploy/client-bundle/.env.example`
- Modify: `scripts/package-bundle.ps1`
- Modify: `.gitignore`
- Create: `scripts/test-model-profile-install.ps1`
- Test: `scripts/test-model-profile-install.ps1`

**Interfaces:**
- Consumes: the Task 1 renderer and compact/AIPC profile extra tag list.
- Produces: persisted `.env` role values, an ignored generated config, a parameterized compose mount, and a client bundle containing every new profile asset.

- [ ] **Step 1: Write failing installer/profile packaging assertions**

Create `scripts/test-model-profile-install.ps1`. Assert:

```powershell
$install -match '\$ModelProfile'
$install -match 'ollama-models\.aipc-32g\.txt'
$prodCompose -match '\$\{DEER_FLOW_CONFIG_FILE:-\./deer-flow-config\.yaml\}'
$bundleCompose -match '\$\{DEER_FLOW_CONFIG_FILE:-\./deer-flow-config\.yaml\}'
$packageAllowlist -contains 'render-model-profile.ps1'
$packageAllowlist -contains 'ollama-models.aipc-32g.txt'
```

Assert the installer has separate `Compact` and `Aipc32` role maps and does not set AIPC values when `ModelProfile` is omitted on an existing install.
Also assert AIPC `PACGATE_MODEL_MID` and `PACGATE_MODEL_LOW` remain the existing
Nemotron tag instead of adding Qwen4 to automatic pacgate-api workflow lanes.

- [ ] **Step 2: Run the installer test and confirm it fails**

Run:

```powershell
pwsh -NoProfile -File scripts\test-model-profile-install.ps1
```

Expected: FAIL on the missing profile parameter, assets, and compose interpolation.

- [ ] **Step 3: Add the AIPC pre-pull list and ignored generated config**

Create `deploy/client-bundle/ollama-models.aipc-32g.txt` containing exactly:

```text
qwen4:35b-a3b
inkling-2-mini:26b-a5b
```

Add `deer-flow-config.aipc-32g.yaml` to `.gitignore`; generated config is deployment state, not source.

- [ ] **Step 4: Add `ModelProfile` resolution to `install.ps1`**

Add:

```powershell
[ValidateSet('Compact', 'Aipc32')]
[string]$ModelProfile
```

Resolve the effective profile as:

1. Explicit parameter wins.
2. If omitted and `.env` already names the AIPC config, preserve `Aipc32`.
3. Otherwise use `Compact`.

For `Aipc32`, combine `ollama-models.txt` and `ollama-models.aipc-32g.txt`, invoke the Task 1 renderer, and persist:

```text
DEER_FLOW_CONFIG_FILE=./deer-flow-config.aipc-32g.yaml
OPENVIKING_VLM_MODEL=qwen4:35b-a3b
```

Leave the compact/default pacgate-api Mid/Low role on
`nemotron-3.5-bolt:e4b-q8_0`; that is the Nemotron use case in the AIPC profile
and avoids turning the large Qwen4 download into an automatic workflow tier.

For `Compact`, do not overwrite nonempty existing profile overrides unless the operator passed `-ModelProfile Compact` explicitly.

- [ ] **Step 5: Parameterize the DeerFlow bind mount**

Replace the hardcoded source config in both compose files with:

```yaml
- ${DEER_FLOW_CONFIG_FILE:-./deer-flow-config.yaml}:/app/backend/config.yaml:ro
```

Add `DEER_FLOW_CONFIG_FILE` and the profile role comments to `.env.example`.

- [ ] **Step 6: Package every profile dependency**

Add the renderer and AIPC pre-pull list to `scripts/package-bundle.ps1`'s allowlist. Do not package `deer-flow-config.aipc-32g.yaml`, `.env`, or local overrides.

- [ ] **Step 7: Run profile install and package tests**

Run:

```powershell
pwsh -NoProfile -File scripts\test-model-profile-install.ps1
pwsh -NoProfile -File scripts\test-model-profile-render.ps1
pwsh -NoProfile -File scripts\package-bundle.ps1 -WhatIf
```

Expected: both tests PASS, and the dry-run bundle lists the renderer and AIPC tag list without any secret or generated config.

- [ ] **Step 8: Commit installer/profile packaging**

Commit only the files owned by this task with `feat(models): install AIPC model profile`.

### Task 3: Promote Inkling Small to cloud master

**Files:**
- Modify: `pacgate-ai/crates/pacgate-core/src/lib.rs`
- Modify: `deploy/client-bundle/compose.prod.yaml`
- Modify: `deploy/client-bundle/compose.bundle.yaml`
- Modify: `deploy/qm-pacgate/qm.config.jsonc`
- Modify: `deploy/qm-pacgate/compose.qm.yaml`
- Modify: `deploy/qm-pacgate/register-ollama-provider.ps1`
- Create: `scripts/test-model-role-roster.ps1`
- Test: `scripts/test-model-role-roster.ps1`
- Test: `scripts/test-model-roster-consistency.ps1`
- Test: `scripts/audit-model-tags.ps1`

**Interfaces:**
- Consumes: the cloud roster already present in `ollama-models.txt`.
- Produces: Inkling Small as pacgate-api Main and QM primary, MiniMax as QM utility, and DeepSeek as registered fallback.

- [ ] **Step 1: Add failing cloud-role assertions**

Create `scripts/test-model-role-roster.ps1` asserting exact values:

```powershell
DEFAULT_MAIN_TAG -eq 'inkling-2-small:cloud'
PI_MODEL -eq 'inkling-2-small:cloud'
PI_DETECT_MODEL -eq 'minimax-m3.1-flash:cloud'
PI_TITLE_MODEL -eq 'minimax-m3.1-flash:cloud'
PI_JUDGE_MODEL -eq 'minimax-m3.1-flash:cloud'
```

Assert all three cloud tags remain registered by `register-ollama-provider.ps1`.

- [ ] **Step 2: Run the role test and confirm it fails**

Run:

```powershell
pwsh -NoProfile -File scripts\test-model-role-roster.ps1
```

Expected: FAIL because Main and QM still point at DeepSeek/MiniMax.

- [ ] **Step 3: Update Rust and compose Main defaults**

Set `ModelConfig::DEFAULT_MAIN_TAG` and both client compose `PACGATE_MODEL_MAIN` fallbacks to `inkling-2-small:cloud`. Keep MID/LOW compact defaults unchanged for the global fallback path.

- [ ] **Step 4: Split QM primary and utility roles**

In both tracked QM trees set:

- `PI_MODEL`: Inkling Small
- `PI_DETECT_MODEL`, `PI_TITLE_MODEL`, `PI_JUDGE_MODEL`: MiniMax Flash

Change the provider script's default/base model to Inkling Small while retaining all three registered models and the `-Model/-Models` controls.

- [ ] **Step 5: Run cloud-role and existing roster gates**

Run:

```powershell
pwsh -NoProfile -File scripts\test-model-role-roster.ps1
pwsh -NoProfile -File scripts\test-model-roster-consistency.ps1
pwsh -NoProfile -File scripts\audit-model-tags.ps1
```

Expected: role test PASS, roster consistency PASS, and audit PASS.

- [ ] **Step 6: Commit cloud role promotion**

Commit only this task's files with `feat(models): promote Inkling cloud master`.

### Task 4: Measure mixed-residency capacity correctly

**Files:**
- Modify: `scripts/test-aipc-capacity-fit.ps1`
- Modify: `scripts/test-model-default-capacity.ps1`
- Modify: `deploy/client-bundle/install.ps1`
- Test: `scripts/test-aipc-capacity-fit.ps1`
- Test: `scripts/test-model-default-capacity.ps1`

**Interfaces:**
- Consumes: `-Config`, `-VramGB`, `-SystemRamGB`, `-ReservedSystemRamGB`, and `-AllowMixedResidency`.
- Produces: `FITS_VRAM`, `FITS_WITH_OFFLOAD`, or `OVER_CAP`; B0 uses the selected config's `models[0]`.

- [ ] **Step 1: Add failing capacity scenarios**

Extend `scripts/test-model-default-capacity.ps1` to cover:

```powershell
Vram=16; Ram=32; Reserve=8; AllowMixed=$true;  Model=qwen4 -> PASS
Vram=16; Ram=16; Reserve=8; AllowMixed=$true;  Model=qwen4 -> FAIL
Vram=16; Ram=32; Reserve=8; AllowMixed=$false; Model=qwen4 -> FAIL
```

Also assert `inkling-2-mini:26b-a5b` is 19 GB and `qwen4:35b-a3b` is 36 GB in the known-size table.

- [ ] **Step 2: Run capacity tests and confirm they fail**

Run:

```powershell
pwsh -NoProfile -File scripts\test-model-default-capacity.ps1
```

Expected: FAIL because mixed residency is not modeled and Qwen4 has no known size.

- [ ] **Step 3: Add mixed-residency analysis to the capacity gate**

Implement the budget:

```text
offload_budget = vram_gb + max(0, system_ram_gb - reserved_system_ram_gb)
```

Use a default `reserved_system_ram_gb` of 8. A tag fits with offload only when `-AllowMixedResidency` is present and its measured size is at or below that budget. Never report offload fit when the caller supplies only VRAM.

- [ ] **Step 4: Read an explicit profile config for B0/B2**

Add `-Config` with the compact tracked config as default. In AIPC profile mode, the installer passes the generated config path. Parsing must still distinguish active versus commented model entries.

- [ ] **Step 5: Connect installer hardware detection**

In `install.ps1`, resolve discrete dGPU VRAM and total physical RAM. For `Aipc32`, call the capacity gate with:

```text
-Config deer-flow-config.aipc-32g.yaml
-VramGB <detected>
-SystemRamGB <detected>
-AllowMixedResidency
```

Stop when Qwen4 is `OVER_CAP`; do not substitute a cloud default automatically. Compact mode retains the existing dGPU-only policy.

- [ ] **Step 6: Run capacity regressions**

Run:

```powershell
pwsh -NoProfile -File scripts\test-model-default-capacity.ps1
pwsh -NoProfile -File scripts\test-aipc-capacity-fit.ps1 -VramGB 16 -SystemRamGB 32 -AllowMixedResidency -Report
```

Expected: installer scenarios PASS, and the generated AIPC profile is reported as offload-fit rather than falsely full-resident.

- [ ] **Step 7: Commit mixed-residency gate**

Commit only the capacity and installer-integration files with `fix(models): model AIPC mixed residency`.

### Task 5: Prove OpenViking VLM and embedding roles

**Files:**
- Modify: `deploy/client-bundle/install.ps1`
- Modify: `deploy/client-bundle/.env.example`
- Modify: `scripts/test-model-profile-install.ps1`
- Create: `scripts/test-openviking-memory-model.ps1`
- Test: `scripts/test-openviking-memory-model.ps1`

**Interfaces:**
- Consumes: `OPENVIKING_VLM_MODEL` persisted by the AIPC installer profile.
- Produces: fresh `OPENVIKING_CONF_CONTENT` and existing `openviking/ov.conf` with Qwen4 VLM plus unchanged `nomic-embed-text` embedding.

- [ ] **Step 1: Add the OpenViking profile assertions**

Assert these two independent outcomes:

```powershell
$rendered.vlm.model -eq 'qwen4:35b-a3b'
$rendered.embedding.dense.model -eq 'nomic-embed-text'
$merged.vlm.model -eq 'qwen4:35b-a3b'
$merged.embedding.dense.dimension -eq 768
```

Also assert compact installs retain the template's Nemotron VLM unless explicitly switched.

- [ ] **Step 2: Run the OpenViking profile test and confirm any stale path fails**

Run:

```powershell
pwsh -NoProfile -File scripts\test-openviking-memory-model.ps1
```

Expected: FAIL before the installer profile override exists.

- [ ] **Step 3: Persist and render the profile VLM override**

Use the existing installer render-and-merge code; do not add a second OpenViking config writer. Ensure the AIPC profile writes `OPENVIKING_VLM_MODEL=qwen4:35b-a3b` before either render site reads `.env`, and that the same value reaches the host `ov.conf` merge.

- [ ] **Step 4: Document role separation in `.env.example`**

Describe:

- Nomic is the required embedding model and is not a chat fallback.
- Qwen4 is the AIPC VLM/extraction model.
- Chunking itself is algorithmic; no third generative model is required.
- `top_k` here is not retrieval `top_k`.

- [ ] **Step 5: Run OpenViking and profile tests**

Run:

```powershell
pwsh -NoProfile -File scripts\test-openviking-memory-model.ps1
pwsh -NoProfile -File scripts\test-model-profile-install.ps1
pwsh -NoProfile -File scripts\test-openviking-roundtrip.ps1
```

Expected: profile tests PASS. The round-trip may return CANNOT CHECK if the local stack is not running, and that result must not be converted to PASS.

- [ ] **Step 6: Commit OpenViking profile wiring**

Commit only the installer, env template, and test files with `feat(models): pin OpenViking extraction profile`.

### Task 6: Refresh operator guidance and architecture

**Files:**
- Modify: `deploy/client-bundle/README-client.md`
- Modify: `deploy/AIPC-DEPLOYMENT-HANDBOOK.md`
- Modify: `deploy/AIPC-DEPLOYMENT-HANDBOOK-ZH.md`
- Modify: `deploy/ARCHITECTURE-DIAGRAMS.md`
- Modify: `README.md`
- Modify: `README-ZH.md`
- Test: no documentation test required beyond Mermaid validation for the architecture diagram

**Interfaces:**
- Consumes: the finalized profile command, role matrix, sampling guidance, and measured capacity semantics from Tasks 1-5.
- Produces: operator instructions that distinguish full dGPU residency from mixed RAM/dGPU residency and explain embeddings.

- [ ] **Step 1: Write the client install command**

Document:

```powershell
.\install.ps1 -ModelProfile Aipc32
.\install.ps1 -Update -ModelProfile Aipc32
```

Explain that omitting the parameter on an existing install preserves the selected profile, while Compact remains the fallback.

- [ ] **Step 2: Add the model-role table**

Publish one table across the relevant docs:

| Role | Model |
| --- | --- |
| Cloud master | `inkling-2-small:cloud` |
| Cloud utility | `minimax-m3.1-flash:cloud` |
| Cloud specialist | `deepseek-v4.1-flash:1017-cloud` |
| Local master | `qwen4:35b-a3b` |
| Local sub | `inkling-2-mini:26b-a5b` |
| Compact/quick fallback | `nemotron-3.5-bolt:e4b-q8_0` |
| Embeddings | `nomic-embed-text:latest` |

- [ ] **Step 3: Add the sampling guidance**

State that temperature/top_p are per-lane runtime controls, true fine-tuning is out of scope, and any future change to chunk size, retrieval `top_k`, or sampling requires a fixed regression corpus and before/after evidence.

- [ ] **Step 4: Update the architecture diagram**

Before editing the Mermaid block, load `get_syntax_docs` for the applicable graph type. Label the Ollama node with:

```text
Qwen4 local master / Inkling Mini local sub
Inkling Small cloud master / MiniMax utility
Nomic embeddings
```

Keep cloud egress and local RAG/embedding boundaries visually distinct.

- [ ] **Step 5: Validate the Mermaid diagram**

Run the Mermaid validator immediately after editing and preview the updated document with the Mermaid preview tool. Fix validation failures before proceeding.

- [ ] **Step 6: Check documentation copy**

Review English/Chinese model terms for parity and verify no visible em dash was introduced into proposal copy. These operator docs may use hyphens.

- [ ] **Step 7: Commit documentation**

Commit only the model-roster/operator docs with `docs(models): document 2026-12 roster`.

### Task 7: Validate the full rollout

**Files:**
- No new production files unless a focused test reveals a missing assertion.
- Test: the test files and scripts listed below.

**Interfaces:**
- Consumes: the complete Tasks 1-6 tree.
- Produces: static gate evidence, a fresh-clone/package proof, and measured Qwen4/Inkling Mini runtime evidence.

- [ ] **Step 1: Run focused static gates**

Run:

```powershell
pwsh -NoProfile -File scripts\test-model-profile-render.ps1
pwsh -NoProfile -File scripts\test-model-profile-install.ps1
pwsh -NoProfile -File scripts\test-model-role-roster.ps1
pwsh -NoProfile -File scripts\test-model-roster-consistency.ps1
pwsh -NoProfile -File scripts\audit-model-tags.ps1
pwsh -NoProfile -File scripts\test-model-default-capacity.ps1
pwsh -NoProfile -File scripts\test-openviking-memory-model.ps1
```

Expected: all static checks PASS.

- [ ] **Step 2: Build and inspect the client bundle from a clean clone**

Create a fresh temporary clone, package the client bundle, inspect the archive allowlist, and assert it contains:

```text
render-model-profile.ps1
ollama-models.aipc-32g.txt
deer-flow-config.yaml
compose.prod.yaml
```

Assert it does not contain `.env`, `ov.conf`, `workspace/`, or a generated AIPC config.

- [ ] **Step 3: Reconcile Qwen4 and Inkling Mini on the verification AIPC**

Run:

```powershell
ollama list
ollama pull qwen4:35b-a3b  # only if missing
ollama pull inkling-2-mini:26b-a5b  # only if missing
ollama show qwen4:35b-a3b
ollama show inkling-2-mini:26b-a5b
```

Expected: already-installed tags are not downloaded again. Both models are obtainable and advertise vision/tools/thinking. Record actual on-disk sizes rather than relying only on the official page.

- [ ] **Step 4: Verify structured and reasoning-suppressed generation**

Run:

```powershell
pwsh -NoProfile -File scripts\probe-thinking-suppression.ps1 `
  -Models qwen4:35b-a3b,inkling-2-mini:26b-a5b
```

Expected: every `/v1` case with `reasoning_effort: none` returns nonempty content and does not finish with `length`.

- [ ] **Step 5: Measure mixed residency**

Capture for Qwen4 and then Inkling Mini:

```powershell
ollama ps
Get-CimInstance Win32_OperatingSystem
```

Record processor split, resident size, context, cold-load time, warm decode, and switch time. A result that uses system-RAM offload is acceptable; a result that saturates RAM to an unusable desktop or stalls is a release blocker.

- [ ] **Step 6: Run the picker delivery gate through the AIPC profile**

Start the generated profile stack and run:

```powershell
pwsh -NoProfile -File scripts\test-model-picker-e2e.ps1 -Model qwen4-35b-a3b-local
pwsh -NoProfile -File scripts\test-model-picker-e2e.ps1 -Model inkling-2-mini-local
```

Expected: both picker entries generate a reply through nginx. Exit 2 means CANNOT CHECK and requires a reported blocker, not a false green.

- [ ] **Step 7: Run the relevant Rust unit slice**

Run:

```powershell
cargo test -p pacgate-core model_config --manifest-path pacgate-ai\Cargo.toml
```

Expected: all model-roster/core tests PASS.

- [ ] **Step 8: Final diff and status verification**

Run:

```powershell
git --no-pager diff --check
git --no-pager status --short
git --no-pager diff --stat
```

Review the diff for unrelated files and do not stage or commit pre-existing user changes.
