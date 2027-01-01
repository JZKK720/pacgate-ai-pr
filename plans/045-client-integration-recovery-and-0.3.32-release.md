# Plan 045: client integration recovery and 0.3.32 release proof

**Priority:** P0
**Status:** SOURCE FIX IMPLEMENTED - candidate proof green; `0.3.32` publish and both-client rerun pending. Published `0.3.31` remains stale and must not be overwritten.
**Written against:** `main` @ `3c4e46a` plus the 2026-12-31 sourcefix work in this plan
**Depends on:** plans 043, 044 and the release engineering gates owned by plans 011-015
**Risk:** HIGH before release - this plan changes the Windows QM wrapper, three Firecrawl clients, the published QM sandbox wrapper build and client acceptance gates

## Why this plan exists

Both clients reported that Pacgate integrations were not reachable. Re-measurement
shows that "healthy containers" conflated several distinct states:

- DeerFlow and QM do not use the same Pacgate topology.
  DeerFlow reaches `pacgate-api` and `pacgate-mcp` by Compose service DNS. A QM
  sandbox reaches `pacgate-api` and OpenViking through
  `host.docker.internal:8089/pacgate` and `host.docker.internal:1933`.
- `pacgate-mcp` health was false-green on one check because the script accepted
  port `8090`, which is the DeerFlow frontend.
- The legal journey checked the QM portal and mounted `/layer` files, not a real
  QM sandbox command.
- The published QM sandbox wrapper inherited a fixed tooling base and did not copy
  the tracked `pacgate-qm` or `firecrawl-qm` sources. Its `0.3.31` image lacked the
  tracked `skills` command and retained old Firecrawl tooling.
- Firecrawl v1 became 410 for search/scrape. The repository still had v1 in Rust,
  pacgate-mcp and the QM sandbox tool.
- `qm-local.ps1` failed on Windows because a CRLF checkout was compared byte-for-byte
  with LF `util.js`.
- `setup-qm.ps1` re-staged tracked files but then prompted for first-install
  credentials before reading the preserved `.env`, so its documented rerun path
  was not headless.
- QCC itself was not broken. AIPC2 provisioned `QCC_API_KEY` and returned three live
  results. The product gap was key visibility and real-query proof.
- The AIPC1 OpenViking delay is capacity/policy, not a stuck queue. Its
  `qwen4:35b-a3b` VLM is 36 GB on a 16 GB dGPU and the host permits mixed
  residency. That decision remains machine-specific.

## Architecture decisions

1. **Never overwrite an existing release tag.** Published `0.3.31` remains a
   historical artifact. The fix ships under a new `0.3.32` tag.
2. **The tracked `sandbox/tools` tree is the source of truth.** CI and the local
   fallback must copy it into `qm-pacgate-sandbox-local`; an inherited fixed base
   cannot silently preserve old tools.
3. **A container health check is not a legal-journey proof.** Readiness requires a
   real MCP handshake, real agent tool calls, a real QM sandbox call, OpenViking
   access, and a delivered document.
4. **Connector status is three-state.**
   - `unconfigured`: key absent by design
   - `unhealthy`: configured but the upstream call fails
   - `working`: a known live query succeeds
5. **OpenViking VLM is shared across profiles (superseded 2027-01-01 by owner).**
   Owner explicitly instructed that AIPC2 should have identical yaml and
   configurations as well - replacing the AIPC1-only snowflake with Nemotron
   (`nemotron-3.5-bolt:e4b-q8_0`) as the OpenViking VLM on Compact, Aipc32, and
   `ov.conf.template` alike, migrating legacy `qwen4:35b-a3b` pins in `.env` on
   `-Update` while preserving other custom operator VLM tags on non-explicit runs.
6. **Client data and secrets remain per-machine.** No release, sync script or plan
   may copy `.env`, Postgres volumes, matter data or OpenViking state as part of
   the patch.

## Sourcefix work completed in the working tree

### Task 1: repair the Windows QM wrapper

**Description:** Make `qm-local.ps1` compare LF-normalized text and detect Windows
under both PowerShell 7 and Windows PowerShell 5.1.

**Acceptance criteria:**
- [x] A CRLF checkout of `qm-local.ps1` patches an LF `util.js`.
- [x] The patched `util.js` is LF and idempotent.
- [x] `qm-local.ps1 version` runs under Windows PowerShell 5.1.

**Verification:**
- [x] `scripts/test-qm-local-windows.ps1` - 3/3
- [x] `powershell.exe -File scripts/qm-local.ps1 version` - `0.1.20`
- [x] `scripts/qm-local.ps1 status` runs without the expected-snippet exception

**Files:**
- `scripts/qm-local.ps1`
- `scripts/test-qm-local-windows.ps1`

### Task 2: make QM setup rerunnable

**Description:** Reuse preserved admin and bridge values before any first-install
prompt, while preserving `.env` bytes and the existing bridge identity.

**Acceptance criteria:**
- [x] Existing `.env` values are read before `Read-Host`.
- [x] A rerun does not regenerate QM secrets.
- [x] The bridge account is verified.
- [x] The current sandbox image is pulled and held.

**Verification:**
- [x] Headless `setup-qm.ps1` completed against the existing runtime.
- [x] `audit-qm-bootstrap.ps1` - 53/53
- [x] `test-qm-currentness.ps1` - current

**Files:**
- `deploy/client-bundle/setup-qm.ps1`
- `scripts/audit-qm-bootstrap.ps1`

### Task 3: migrate Firecrawl to v2

**Description:** Move all three Firecrawl consumers to the supported v2 endpoint
and parse `data.web`, while retaining `data.markdown` for scrape.

**Acceptance criteria:**
- [x] Rust pacgate-search targets v2.
- [x] pacgate-mcp targets v2 and unwraps `data.web`.
- [x] `firecrawl-qm` targets v2 for search, scrape and crawl.
- [x] The guard asserts v2, not just agreement among three stale clients.

**Verification:**
- [x] `test-firecrawl-wiring.ps1` - 22/22
- [x] `cargo test -p pacgate-search firecrawl --lib` - 8 passed, 1 network test ignored
- [x] Python compile check passed

**Files:**
- `pacgate-ai/crates/pacgate-search/src/lib.rs`
- `deploy/pacgate-mcp/server.py`
- `deploy/qm-pacgate/sandbox/tools/firecrawl-qm/firecrawl_qm.py`
- `scripts/test-firecrawl-wiring.ps1`

### Task 4: complete connector-key truth

**Description:** Document and audit every keyed connector, and normalize blank
values as absent for all connector routers.

**Acceptance criteria:**
- [x] QCC, Yuandian and FyOpen are present in the live credential audit.
- [x] Client `.env.example` names the missing YuanDian/FyOpen keys.
- [x] Blank values do not report `available=true`.
- [x] QCC remains a correctly implemented connector, not a code "fix" by
      assumption.

**Verification:**
- [x] `test-connector-registry.ps1` - 33/33
- [x] `audit-e2e-credentials.ps1` reports all seven optional key states
- [x] AIPC2 evidence: QCC `腾讯` returned three live companies

**Files:**
- `pacgate-ai/crates/pacgate-search/src/lib.rs`
- `deploy/client-bundle/.env.example`
- `scripts/audit-e2e-credentials.ps1`
- `scripts/test-connector-registry.ps1`

### Task 5: rebuild the QM wrapper from tracked tools

**Description:** Stop treating the fixed `pacgate-sandboxes` base as the source of
truth for the Pacgate Python tools. Copy the tracked tool sources in the wrapper
image and use the same build context in CI and the offline fallback.

**Acceptance criteria:**
- [x] CI context can see `sandbox/tools`.
- [x] Local fallback uses the same Dockerfile and context.
- [x] Image `pacgate-qm` advertises `skills`/`skill`.
- [x] Image tool hashes match tracked source.
- [x] Image Firecrawl tool targets v2.

**Verification:**
- [x] Local `sourcefix` image built.
- [x] `test-qm-sandbox-wrapper.ps1 -Image ...:sourcefix` - 9/9
- [x] Published `0.3.31` fails the new gate, proving the detector is real

**Files:**
- `deploy/qm-pacgate/sandbox-local/Dockerfile`
- `.github/workflows/build-ghcr.yml`
- `deploy/client-bundle/setup-qm.ps1`
- `scripts/test-qm-sandbox-wrapper.ps1`
- `scripts/run-all-checks.ps1`

### Task 6: require real lane execution

**Description:** Replace false liveness checks with real protocol and tool calls.

**Acceptance criteria:**
- [x] `pacgate-mcp` is proved by in-network initialize/tools-list.
- [x] A QM sandbox is provisioned through the running `local-sandbox.ts`.
- [x] Resident Pacgate/OpenViking environment reaches the sandbox.
- [x] `pacgate-qm skills` reaches pacgate-api.
- [x] `pacgate-qm ov-search` reaches OpenViking.
- [x] The legal journey cannot claim QM complete after only portal/mount checks.

**Verification:**
- [x] Candidate lane connectivity - 12/12
- [x] Candidate legal journey - 30/30

**Files:**
- `scripts/test-qm-sandbox-live.ps1`
- `scripts/test-lane-connectivity.ps1`
- `scripts/test-legal-journey.ps1`
- `scripts/audit-post-deploy.ps1`

### Task 7: catch stochastic MCP routing

**Description:** Require three consecutive real agent runs to invoke a Pacgate MCP
tool. A shell workaround or text reply does not count.

**Acceptance criteria:**
- [x] Three consecutive structured tool-call records are required.
- [x] Post-deploy uses the soak instead of a single run.

**Verification:**
- [x] `test-agent-mcp-e2e-soak.ps1` - 3/3

**Files:**
- `scripts/test-agent-mcp-e2e-soak.ps1`
- `scripts/audit-post-deploy.ps1`

## Current candidate proof

The proof image is local-only:
`ghcr.io/jzkk720/qm-pacgate-sandbox-local:sourcefix`.

It is not a release and must not be represented as published `0.3.31`.

| Gate | Candidate result |
| --- | --- |
| QM wrapper source/image parity | 10/10 |
| QM live sandbox API + OpenViking | 4/4 |
| Cross-component lane connectivity | 12/12 |
| Full legal journey | 30/30 |
| Agent MCP calls | 3/3 consecutive |
| Document generation | 20/20 plus 8/8 consecutive delivered |
| Connector registry | 33/33 |
| Firecrawl v2 wiring | 25/25 |
| Integrated post-deploy, non-generative | 13 stages passed, 0 failed, 3 generative lanes skipped and verified separately |
| QM bootstrap | 53/53 |
| Windows QM wrapper | 3/3 |

## Release tasks

### Task 8: freeze and review the sourcefix

**Description:** Perform a pre-landing review of the full diff, fix mechanical
issues, and freeze one release candidate commit.

**Acceptance criteria:**
- [ ] No unrelated work or stale local-only image reference is in the diff.
- [ ] Every new guard is invoked by the release path.
- [ ] GStack/testing/maintainability review is complete.
- [ ] Candidate commit contains no secret values.

**Verification:**
- [ ] focused gate set passes
- [ ] `git diff --check`
- [ ] staged-secret and credential scans pass

**Dependencies:** Tasks 1-7

### Task 9: cut `0.3.32`

**Description:** Bump to a new release and publish all first-party images. Do not
retag `0.3.31`.

**Acceptance criteria:**
- [ ] Cargo, Compose and release pins agree on `0.3.32`.
- [ ] `qm-pacgate-sandbox-local:0.3.32` builds from the new tracked-tool context.
- [ ] All required images publish under the `jzkk720` namespace.
- [ ] Published wrapper tool hashes match tracked source.
- [ ] Anonymous manifest pulls return 200.
- [ ] CI refuses a tag that disagrees with Cargo/Compose pins or already exists
      in GHCR, and verifies the wrapper candidate before the first push.

**Verification:**
- [ ] `bump-release-version.ps1 0.3.32`
- [ ] fresh release-tag workflow
- [ ] `test-release-provenance.ps1 -Version 0.3.32`
- [ ] `check-ghcr-anon.py 0.3.32 ...` for all 8 images

**Dependencies:** Task 8

### Task 10: validate AIPC1

**Description:** Prove the published candidate on AIPC1 from a clean/controlled
update path, including the explicit VLM decision.

**Acceptance criteria:**
- [ ] Published `0.3.32` images are pulled; no local `sourcefix` image is used.
- [ ] QM staged/running/source definitions agree.
- [ ] Real QM sandbox API/OpenViking proof passes.
- [ ] `qm-local.ps1` works on the Windows checkout.
- [ ] QCC/Firecrawl and every sold connector have recorded three-state status.
- [ ] OpenViking VLM choice and latency are recorded.
- [ ] Legal journey, MCP soak and document soak pass.

**Verification:**
- [ ] `test-qm-currentness.ps1`
- [ ] `test-qm-sandbox-live.ps1`
- [ ] `test-agent-mcp-e2e-soak.ps1 -Attempts 3`
- [ ] `test-legal-journey.ps1 -RequireAllLanes`
- [ ] `test-document-generation-e2e.ps1 -FailureRateRuns 8 -MaxFailures 0`

**Dependencies:** Task 9 and the AIPC1 VLM decision

### Task 11: validate AIPC2

**Description:** Re-prove the same published digest matrix on AIPC2 and preserve
QCC's successful credentialed evidence.

**Acceptance criteria:**
- [ ] No sourcefix or local wrapper image is required.
- [ ] QCC still returns the known three-result live query.
- [ ] Firecrawl uses v2 from the published Rust API and QM sandbox image.
- [ ] Real QM sandbox API/OpenViking proof passes.
- [ ] Legal journey and document generation pass.

**Verification:**
- [ ] same commands as Task 10
- [ ] connector-specific QCC query evidence
- [ ] wrapper and API hashes match the published manifest

**Dependencies:** Task 9

### Task 12: publish the release attestation

**Description:** Record the artifact, topology, connector and model evidence in a
single release record for both clients.

**Acceptance criteria:**
- [ ] Source commit and each image digest are recorded.
- [ ] Each client records model/VLM, connector state, live test output and
      generated artifact hash.
- [ ] Rollback digest and known limitations are recorded.
- [ ] `plans/README.md` marks 045 released.

**Dependencies:** Tasks 10-11

## Checkpoints

### Checkpoint A: sourcefix

- [x] Windows QM wrapper fixed
- [x] Firecrawl v2 implemented
- [x] QM rerun fixed
- [x] QM wrapper built from tracked tools
- [x] Candidate journey, MCP and document gates pass

### Checkpoint B: published candidate

- [ ] Fresh `0.3.32` build
- [ ] Anonymous GHCR pulls
- [ ] Artifact hashes match source
- [ ] No local/sourcefix image remains in the install proof

### Checkpoint C: both clients

- [ ] AIPC1 model choice recorded
- [ ] AIPC1 acceptance matrix passes
- [ ] AIPC2 acceptance matrix passes
- [ ] Release attestation complete

## Risks and mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| CI publishes a stale wrapper again | Critical | Copy tracked tool sources and hash them inside the image |
| A sourcefix passes while the published image fails | Critical | Require anonymous clean pull and rerun all live gates on the published digest |
| `0.3.31` is reused/retagged | High | New `0.3.32` tag and tag provenance gate |
| QM update leaves an old core running | High | Test staged/current/running image and force-recreate core only after secrets are preserved |
| QCC appears unavailable on a missing or rejected key | Medium | Three-state connector result and known live query |
| AIPC1 Qwen4 VLM stalls legal recall | High | Explicit per-machine Nemotron decision and latency proof before acceptance |
| Agent bypasses MCP with shell calls | High | Three consecutive structured tool-call records; no shell fallback accepted |
| Document generation regresses while connectivity stays green | P1 | 8-run live delivery soak and printable artifact validation |

## Selected plan decision: shared OpenViking Nemotron VLM on both AIPCs (owner decision 2027-01-01)

Owner reopened the global model-policy decision on 2027-01-01 and instructed:
"keeping the tracked Aipc32 policy and AIPC2 should have identical yaml and
configurations as well". Interpreted and verified per LLM Council + live evidence:

- OpenViking's extraction VLM is `nemotron-3.5-bolt:e4b-q8_0` on BOTH AIPC1 and
  AIPC2 (and this dev box), driven by `ov.conf.template` and `install.ps1`
  `Get-ModelProfileEnvValues` (legacy `qwen4:35b-a3b` pins migrate automatically
  on `-Update`; other custom VLM pins are preserved on non-explicit runs).
- `deer-flow-config.aipc-32g.yaml` is rendered identically on both AIPCs from
  tracked `deer-flow-config.yaml` by `render-model-profile.ps1` (Aipc32 deer-flow
  chat master stays Qwen4 on both; OpenViking VLM is decoupled from it).

- [x] Plan selects shared Nemotron OpenViking VLM + identical Aipc32 DeerFlow YAML on both AIPCs (no AIPC1-only drift).
- [ ] Apply during Task 10 on AIPC1 and Task 11 on AIPC2 and record OpenViking latency proof on each.
