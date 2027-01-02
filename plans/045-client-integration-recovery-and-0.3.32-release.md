# Plan 045: client integration recovery and 0.3.32 release proof

**Priority:** P0
**Status:** `0.3.32` PUBLISHED ON GHCR AND VERIFIED ON THE DEV STACK - AIPC1 and AIPC2 upgrades PENDING local-agent execution and returned attestation (both last probed live on `0.3.31` / `3c4e46a7`). Published `0.3.31` and `0.3.32` tags remain immutable and must never be overwritten.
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
- [x] No unrelated work or stale local-only image reference is in the diff.
- [x] Every new guard is invoked by the release path.
- [x] GStack/testing/maintainability review is complete (LLM Council 5-advisor review + peer review 2027-01-01; review caught uncommitted-tree release risk, AIPC1-only OpenViking snowflake drift, and CI partial-push/manifest-verification blind spots before landing).
- [x] Candidate commit contains no secret values.

**Verification:**
- [x] focused gate set passes (Rust CI gate, upgrade migrations 5/5, QM local Windows 3/3, wrapper 11/11, Laya 50 pass / 3 skip, Laya stager 49/49, Firecrawl 25/25, connector registry 33/33, model/capacity/no-egress gates)
- [x] `git diff --check`
- [x] staged-secret and credential scans pass (pre-commit credential audit + no `.env` or key material staged)

Landed commits: `c50b14f2` (Kimi K3.2 Flash roster + ModelScope Laya staging),
`d71a3688` (Plan 045 sourcefix + shared OpenViking Nemotron VLM + DeepSeek 1214
completeness), then release bump to `21bdf027a79052523d11c02050ddff93954b499f`.

**Dependencies:** Tasks 1-7

### Task 9: cut `0.3.32`

**Description:** Bump to a new release and publish all first-party images. Do not
retag `0.3.31`.

**Acceptance criteria:**
- [x] Cargo, Compose and release pins agree on `0.3.32`.
- [x] `qm-pacgate-sandbox-local:0.3.32` builds from the new tracked-tool context.
- [x] All required images publish under the `jzkk720` namespace.
- [x] Published wrapper tool hashes match tracked source.
- [x] Anonymous manifest pulls return 200.
- [x] CI refuses a tag that disagrees with Cargo/Compose pins or already exists
      in GHCR, and verifies the wrapper candidate before the first push.

**Verification:**
- [x] `bump-release-version.ps1 -To 0.3.32` + `scripts/preflight-release-tag.ps1`
- [x] release-tag workflow builds: run `53108902453` failed PRE-PUSH (zero images pushed) on a Laya stager bug where a relative `-OutDir` made `$dir.FullName -ne $snapDir` true and deleted the just-staged snapshot. Fixed with canonical full-path comparison plus a relative-`OutDir` regression test (mutation-verified: buggy code fails 3 checks, fixed passes 49/49). Because zero `0.3.32` images existed yet, the never-published tag was recreated once on fix commit `21bdf027a79052523d11c02050ddff93954b499f`. It has NOT been moved since.
- [x] Run `53110654189` (on `21bdf027`) staged Laya, verified the wrapper candidate before push, and published all 8 images. Its FINAL manifest-inspection step exited red with a false 404 on `laya-serve` and `qm-pacgate-sandbox-local`: `docker push` produced single OCI image manifests for those two while the CI Accept header admitted only OCI indexes / Docker lists. Fixed on `main` (`ae147108`) by adding `application/vnd.oci.image.manifest.v1+json` across all GHCR Accept-header consumers. Tag commit left immutable per policy.
- [x] `test-release-provenance.ps1 -Version 0.3.32` passes independently from `main` (exit 0 under both PS 5.1 and PS 7): all 8 published images carry revision `21bdf027a790` and version `0.3.32`, matching annotated tag `v0.3.32`.
- [x] `python scripts/check-ghcr-anon.py 0.3.32 pacgate-api pacgate-mcp ocr-service laya-serve deer-flow-pacgate deer-flow-frontend-pacgate openviking-postgres qm-pacgate-sandbox-local` - all 8 public (`200` on anonymous HEAD).
- [x] `test-qm-sandbox-wrapper.ps1 -Image ghcr.io/jzkk720/qm-pacgate-sandbox-local:0.3.32` - 11/11 passed on the published wrapper (PS 5.1).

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

**Dependencies:** Task 9 (VLM decision settled 2027-01-01: shared Nemotron `nemotron-3.5-bolt:e4b-q8_0` and identical Aipc32 DeerFlow YAML on both AIPCs; the earlier "AIPC1-only override" wording is superseded by Architecture decision 5).

**Current status (2027-01-02 live probe):** AIPC1 (`100.107.211.51:8089/version`)
still reports `{"version":"0.3.31","revision":"3c4e46a76142113bc7d06af3390e1683f70e4eae"}`.
Ports `8089` and `8182` are reachable over Tailscale; SSH, WinRM and RDP are not
available, and this dev machine's API/OpenViking credentials are not valid on
AIPC1. Upgrade and verification must be executed on AIPC1 by its local agent
using the prepared non-destructive prompt (`git bundle` + local backup branch +
`.env` backup -> clean `origin/main` containing `21bdf027` -> `install.ps1 -Update
-SkipRepoPull -ModelProfile Aipc32` so Aipc32 YAML and Nemotron VLM pin are forced
explicitly, with explicit pre-pull of `nemotron-3.5-bolt:e4b-q8_0`, `qwen4:35b-a3b`,
`inkling-2-mini:26b-a5b` -> QM core force-recreate -> `collect-client-attestation.ps1`
+ Step 8 proofs -> POST to `http://100.124.82.112:18765/aipc1`).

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

**Current status (2027-01-02 live probe):** AIPC2 (`100.125.239.97:8089/version`)
still reports `{"version":"0.3.31","revision":"3c4e46a76142113bc7d06af3390e1683f70e4eae"}`.
Same access boundary as AIPC1 (only `8089`/`8182` open, no SSH/WinRM/RDP). Local
agent runs the AIPC2 prompt (same flow, POSTs to
`http://100.124.82.112:18765/aipc2`) and additionally proves the QCC live query
returns >= 3 results on `腾讯` with `QCC_API_KEY` preserved.

### Task 12: publish the release attestation

**Description:** Record the artifact, topology, connector and model evidence in a
single release record for both clients.

**Acceptance criteria:**
- [ ] Source commit and each image digest are recorded.
- [ ] Each client records model/VLM, connector state, live test output and
      generated artifact hash.
- [ ] Rollback digest and known limitations are recorded.
- [ ] `plans/README.md` marks 045 released.

**Dependencies:** Tasks 10-11 (artifact/digest/rollback record below is complete; final both-client attestation still pending real AIPC1/AIPC2 uploads)

#### Recorded artifact matrix (`0.3.32` vs rollback `0.3.31`)

Source commit: `21bdf027a79052523d11c02050ddff93954b499f` (`v0.3.32` annotated tag).
All 8 published images share revision `21bdf027a790` and version `0.3.32`.

| Image (`ghcr.io/jzkk720/...`) | `0.3.32` manifest digest | Rollback `0.3.31` manifest digest |
| --- | --- | --- |
| `pacgate-api` | `sha256:2e83d1fd424e0c96e8e941a8158f5b2dc6ca35e465ae1b0228aff345f0f6e9a5` | `sha256:78e69f246ae18a3d81dd00d54458ebddc8fba84b1cd7d68bc295db20147015e5` |
| `pacgate-mcp` | `sha256:fcb66cbfff7c965e9c43bc2f0fd6b7c142ada792f4db56d8672ca35e02ae9e47` | `sha256:7763e6b903cffb3d9875359ccbb78def30afa4b6fdc31b1fb3b697f84d78678b` |
| `ocr-service` | `sha256:4738d5e1ae5e99d6ae250f09f870818825c40f3fcee0689213a9eee5b96b35ae` | `sha256:f43f520276aebfb456fa55c704c1766558a06bda8383f6ff2918ac2d07c17082` |
| `laya-serve` | `sha256:fec11e7cab8333bdf8c4cb3dbd5c04dd24601efc7f9a2cf04a5805beb640f559` | `sha256:aa63e2ac6a38af7492468a8f93e63990fb02ddbdeb2fba2989cb61d3da0ca050` |
| `deer-flow-pacgate` | `sha256:f1a1f2dbc7c7bbf37b79f8bc8b956976563a58b827d1c24b6898635794ee2b74` | `sha256:9ad70926a090234c626e7c7dfd7397c4dda83fb1e6f710d5e66d6b01303a819a` |
| `deer-flow-frontend-pacgate` | `sha256:e76eb15f9d1dd976feb96d1720d443442402f295af50f26f1a6c8272f0f6a553` | `sha256:0d0fa79081021fb41d793db68573b20ae915c3b84b197c78da190582a83fcb7c` |
| `openviking-postgres` | `sha256:dc39e9fcdad0b4b76d985577e3a9178a52017eca408777d3c56c1707aeed6db8` | `sha256:0a1dbf2956c2f84fc1fc9a2425fa5679cd493f2c93ba4cb473764f66a81f64d7` |
| `qm-pacgate-sandbox-local` | `sha256:e5b0728b7e83fc824e086e424f8ee5b7301aadcbe9d549b4f232e0840b74fbb5` | `sha256:b78e750deb8ebd0c366ff2569b2a30ff52bdb4a933bcd704bfa9e44ec7e14f3b` |

Rollback procedure (never rewrite tags): back up `.env` and volumes, set compose
pins and `LOCAL_SANDBOX_IMAGE` back to `0.3.31` (or re-pull the recorded `0.3.31`
digests above), run `docker compose -f compose.prod.yaml up -d` and
`docker compose -f qm-pacgate/compose.qm.yaml up -d --force-recreate --no-deps core`.
Note that rolling back to `0.3.31` restores the known Firecrawl v1 (HTTP 410) and
stale QM sandbox wrapper defects documented in this plan; do not roll back to
`0.3.31` without a specific reason.

**Known limitations and non-blocking caveats recorded honestly:**
- Tag CI run `53110654189` conclusion is `failure` solely at its final
  manifest-inspection step (single-manifest OCI Accept header gap); all 8 images
  were already pushed from `21bdf027` and pass independent provenance and
  anonymous-pull checks from `main`. The tag was deliberately NOT moved.
- Post-tag `origin/main` commits (`ae147108`..HEAD) touch only non-image-affecting
  files (installer/PS 5.1 helpers, GHCR Accept headers, test scripts, docs, plan
  records), verified by `test-release-provenance.ps1 -Version 0.3.32`. AIPC
  checkouts use clean `origin/main` (`21bdf027` ancestry + identical compose pins
  + release revision label `21bdf027...`), which `collect-client-attestation.ps1`
  checks explicitly.
- OpenViking entity dedup and top-10 crowding: the old legal-journey recall probe
  drew from 12x10 fixed matter names and 10 fixed partners, so on a long-lived
  store new writes merged into old entities (retaining old partners) or were
  crowded out of `find()`'s top 10. Fixed in `scripts/test-legal-journey.ps1`
  with fused-hex matter stems (hex inside the entity title word, non-grid stem
  and partner) plus offline regression test
  `scripts/test-legal-journey-recall-probe.ps1` (16 checks, PS 5.1 + PS 7).
- Dev-machine full attestation (2027-01-02, clean committed `HEAD` `9babc065`,
  `pass=true`, exit 0, `dirty_tracked=0`, `/version` = `0.3.32` / revision
  `21bdf027a79052523d11c02050ddff93954b499f`, DeerFlow YAML LF SHA256 =
  `a2c96913949b8f39e792edc977ef8883bb1fb5114ba63d7f7f3acef46ff6787e`): all 9 gates
  exit 0 (`qm_currentness`, `qm_local_windows`, `qm_sandbox_live` 4/4,
  `lane_connectivity` 12/12, `connector_registry` 33/33, `credential_audit`,
  `agent_mcp_soak` 3/3, `legal_journey` 30/30 `-RequireAllLanes` with live OpenViking
  recall, `docgen_e2e_soak8` 20/20 + 8/8 delivered). File sha256 of saved report
  `dev-attestation-clean.json`: `709ca5c14c311523f6df0754a71aa72c094700d1a65f7800124126f205d3966c`.
- AIPC2 Ollama pre-check (read-only `GET http://100.125.239.97:11434/api/tags`,
  Ollama `0.40.26`): all 5 cloud tags (`kimi-k3.2-flash:cloud`,
  `deepseek-v4.1-flash:1214-cloud`, `glm-5.4:cloud`, `minimax-m3.1-flash:cloud`,
  `inkling-2-small:cloud`) plus `qwen4:35b-a3b`, `inkling-2-mini:26b-a5b`,
  `nemotron-3.5-bolt:e4b-q8_0`, and `nomic-embed-text:latest` are ALREADY pulled,
  so `install.ps1` model preflight on AIPC2 should reconcile in seconds without
  re-downloading ~42 GB of weights.
- Client upload channel verified locally: Tailscale HTTP receiver on
  `100.124.82.112:18765` (token-authenticated, rejects wrong token with 403,
  verified 225 KB round-trip and exact CJK Unicode codepoints over Tailscale IP;
  logs to file rather than closed detached stdout, which previously caused an
  empty-reply response bug).
- Model policy (owner decision 2026-08-30): cloud chat tags (`deepseek-v4.1-flash:1214-cloud`,
  `kimi-k3.2-flash:cloud`, etc.) intentionally route inference through
  ollama.com with firm-accepted prompt egress (`ollama signin` precondition).
  RAG embeddings (`nomic-embed-text`), OpenViking VLM (`nemotron-3.5-bolt:e4b-q8_0`)
  and local Postgres stay on-device. DeerFlow chat master remains local
  `qwen4:35b-a3b` under Aipc32.

## Checkpoints

### Checkpoint A: sourcefix

- [x] Windows QM wrapper fixed
- [x] Firecrawl v2 implemented
- [x] QM rerun fixed
- [x] QM wrapper built from tracked tools
- [x] Candidate journey, MCP and document gates pass

### Checkpoint B: published candidate

- [x] Fresh `0.3.32` build (all 8 images built from `21bdf027` in run `53110654189`; final CI manifest check false-404 documented above and verified independently green)
- [x] Anonymous GHCR pulls (all 8 return 200 anonymously via `check-ghcr-anon.py`)
- [x] Artifact hashes match source (`test-release-provenance.ps1` exit 0; published wrapper tool hashes match tracked source 11/11)
- [x] No local/sourcefix image remains in the install proof (dev machine upgraded via `install.ps1 -Update` to published `0.3.32` images; QM `LOCAL_SANDBOX_IMAGE=ghcr.io/jzkk720/qm-pacgate-sandbox-local:0.3.32`)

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
- [x] Applied on dev machine via `install.ps1 -Update` (`.env` `OPENVIKING_VLM_MODEL`, `openviking/ov.conf` `vlm.model`, and running container `/app/.openviking/ov.conf` `vlm.model` all equal `nemotron-3.5-bolt:e4b-q8_0`; `deer-flow-config.aipc-32g.yaml` LF-normalized SHA256 = `a2c96913949b8f39e792edc977ef8883bb1fb5114ba63d7f7f3acef46ff6787e`).
- [ ] Apply during Task 10 on AIPC1 and Task 11 on AIPC2 and record OpenViking latency proof on each (requires local-agent execution on each client machine).
