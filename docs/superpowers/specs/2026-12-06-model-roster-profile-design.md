# Pacgate model roster rollout (2026-12-06) - design

## Intent

Move the Pacgate Ollama roster to the user-selected 2026-12 master/sub model set
without making 16 GB and lower-memory installs fail silently:

- Cloud master: `inkling-2-small:cloud`
- Cloud utility/sub roles: `minimax-m3.1-flash:cloud` and
  `deepseek-v4.1-flash:1017-cloud`
- Local master: `qwen4:35b-a3b`
- Local sub: `inkling-2-mini:26b-a5b`
- Compact/quick local fallback: `nemotron-3.5-bolt:e4b-q8_0`
- Dedicated embeddings: `nomic-embed-text:latest`

The corrected target AIPC has 32 GB system RAM, a small m890-class iGPU, and a
16 GB RX 7600 XT dGPU. `qwen4:35b-a3b` is a 36 GB Ollama model and cannot be
100% dGPU-resident. It is viable only as an offload-capable profile whose memory
budget includes system RAM plus dGPU VRAM. `inkling-2-mini:26b-a5b` is 19 GB and
also requires partial offload on that card.

## Goals

1. Make Qwen4 the local master and Inkling Mini the local sub in the DeerFlow
   model picker for the AIPC 32/16 profile.
2. Make Inkling Small the cloud master, MiniMax Flash the fast cloud utility
   model, and DeepSeek 1017 the specialist fallback.
3. Keep one dedicated embedding tag, `nomic-embed-text`, shared by Pacgate RAG
   and OpenViking.
4. Retain Nemotron as the compact profile, the existing pacgate-api Mid/Low
   workflow model, and the explicit low-memory picker fallback.
5. Keep the high-memory local tags out of the compact profile's unconditional
   downloads and runtime defaults.
6. Pin model roles across DeerFlow, QM, pacgate-api, and OpenViking instead of
   leaving any lane to fall through to whichever model happens to be first.
7. Add capacity and roster regression checks that distinguish:
   - local on-disk weight size,
   - total dGPU residency,
   - total host-memory offload,
   - cloud tags with no local weights.

## Non-goals

- Fine-tuning or training model weights.
- Replacing `nomic-embed-text` with a generative chat model.
- Changing Pacgate RAG chunk boundaries as part of the model-roster rollout.
- Claiming that Qwen4 or Inkling Mini run entirely on the 16 GB dGPU.
- Loading Qwen4 and Inkling Mini simultaneously on an unattended default path.

## Anti-goals

- A picker entry that produces a fresh-install 404 because it is not pre-pulled
  by its selected profile.
- A utility lane silently evicting the user's foreground model.
- Automatic cloud egress caused by a size or tool-count trigger.
- Treating retrieval `top_k` as the same control as generation sampling.
- A capacity gate that counts only VRAM or only system RAM.

## Constraints

- DeerFlow's first active model is its default, and several auxiliary lanes can
  fall through to it unless explicitly pinned.
- The Qwen4 36 GB tag and Inkling Mini 19 GB tag cannot coexist comfortably in
  the 16 GB dGPU resident set. The AIPC profile must treat them as mutually
  exclusive foreground choices, not a resident pool.
- Ollama may offload part of a model to system RAM, but mixed residency has a
  throughput cost and must be measured on the AIPC before release sign-off.
- All cloud-tag prompts leave the AIPC. Cloud use remains an explicit user
  choice or an explicitly accepted QM/chat role; automatic escalation remains on
  a local target.
- OpenViking's dense embedding and VLM are separate roles. Its VLM can share a
  vision-capable local chat tag, while `nomic-embed-text` remains the embedding
  model because it is not a generative model.
- The AIPC's 2 GB iGPU does not change the 36 GB Qwen4 disk-size requirement and
  should not be counted as another 16 GB residency pool.

## Approaches considered

### A. Global replacement

Replace every Nemotron pin with Qwen4 and pre-pull both large locals for every
client.

Rejected: simplest, but it removes the compact install path, increases fresh
install transfer by about 55 GB, and makes a 16 GB-only machine unusable.

### B. Profiled rollout

Keep the compact profile and add an AIPC 32/16 profile. The high-memory profile
pre-pulls Qwen4 and Inkling Mini, promotes Qwen4 to the local master, and exposes
Inkling Mini as an explicit sub. Shared pins use Qwen4 so the default path keeps
one local generation tag resident.

Selected: it fulfills the new master/sub roster and preserves an honest fallback.

### C. Picker-only addition

Add the two local models to the picker but leave all defaults and auxiliary pins
unchanged.

Rejected: it would look like a model upgrade while utility calls continued to
evict the selected model, and it would not establish the requested master.

## Selected design

### Model profiles

| Surface | Compact profile | AIPC 32/16 profile |
| --- | --- | --- |
| Local chat master | `nemotron-3.5-bolt:e4b-q8_0` | `qwen4:35b-a3b` |
| Local chat sub | none | `inkling-2-mini:26b-a5b` |
| Quick/compact fallback | `nemotron-3.5-bolt:e4b-q8_0` | `nemotron-3.5-bolt:e4b-q8_0` |
| Cloud master | `inkling-2-small:cloud` | same |
| Cloud utility | `minimax-m3.1-flash:cloud` | same |
| Cloud specialist fallback | `deepseek-v4.1-flash:1017-cloud` | same |
| Embedding | `nomic-embed-text:latest` | same |
| OpenViking VLM | compact local model | Qwen4 |
| DeerFlow memory/title/summary | local master | Qwen4 |
| pacgate-api Mid/Low workflows | Nemotron | Nemotron |

The compact profile remains available for a host that cannot use the offload
profile. The AIPC 32/16 profile is explicit in installer and verification
commands, so the product never guesses that 16 GB dGPU residency is sufficient.

### Role assignment

- **pacgate-api Main**: Inkling Small cloud, replacing DeepSeek 1017 as the
  default cloud master.
- **QM primary generation**: Inkling Small cloud.
- **QM detection/title/judge utilities**: MiniMax Flash cloud.
- **DeepSeek 1017**: registered and visible as a cloud specialist fallback for
  long tool or code-heavy work, not an auxiliary default.
- **DeerFlow local master and default auxiliary lane anchor**: Qwen4.
- **DeerFlow local sub**: Inkling Mini, selected explicitly. Switching to it is
  permitted; auxiliary pinning remains on Qwen4 to avoid multiple automatic
  loads, so the switch has a documented eviction trade-off.
- **Nemotron 9.8 GB**: retained as the compact profile default, the existing
  pacgate-api Mid/Low workflow tag, and the AIPC picker's quick/low-memory
  fallback. The AIPC profile does not run Nemotron and Qwen4 concurrently on
  automatic lanes because their combined resident/offload footprint is not a
  performance improvement.
- **OpenViking VLM/extraction**: Qwen4 in the AIPC 32/16 profile because it is
  vision/tool capable and already anchors the foreground generation path.
- **OpenViking and Pacgate embeddings**: `nomic-embed-text`, with existing
  768-dimensional vector stores unchanged.

### Sampling and chunking policy

Use per-role generation settings, not model-weight fine-tuning:

- Utility, memory extraction, title, and structured JSON:
  `temperature: 0.1`, `top_p: 0.9`, reasoning disabled when supported.
- Legal research and document generation:
  `temperature: 0.1` through `0.2`, `top_p: 0.9`, bounded `max_tokens`.
- Do not add generation `top_k` until an A/B regression proves it improves
  structured legal output. It is not a substitute for tool, retrieval, or grammar
  fixes.
- Keep retrieval `top_k` separate from generation sampling and do not tune it in
  this change.
- Keep RAG/OpenViking chunking algorithmic. Embedding inputs must stay within the
  embedding model's 2K context. A later chunk-size experiment requires a separate
  retrieval regression suite.

OpenViking can chunk and perform semantic extraction with the same surface, but
it still uses two model roles: deterministic chunking/parsing plus an optional
VLM call, followed by dedicated embedding generation. It does not require a
standalone generative model if Qwen4 already owns that role, but a separate
embedding model is required.

The local tags may already exist on the AIPC. Profile updates are idempotent:
the installer compares `ollama list` with the selected union and pulls only a
missing tag. This keeps the fresh-install contract complete without downloading
55 GB again on machines that already hold the models.

## Regression gates

Before the high-memory profile is promoted:

1. Verify all active local tags are present in the profile's pre-pull list.
2. Verify `models[0]`, memory, title, summarization, OpenViking VLM, QM,
   pacgate-api Main, and provider registration agree with the selected profile.
3. Verify cloud roster order and that no automatic escalation points to cloud.
4. Verify Qwen4 and Inkling Mini can complete:
   - a structured `json_schema` call,
   - a tool-calling turn,
   - reasoning-disabled generation without an empty response.
5. Measure on the AIPC:
   - cold load time,
   - `ollama ps` residency and processor split,
   - available system RAM during Docker + Ollama load,
   - decode/prefill speed,
   - switch cost in both directions.
6. Prove installer/package behavior from a fresh clone.

## What's left to implementation

The implementation plan must decide the smallest repo-native profile mechanism,
update all role-bearing config surfaces, add the profile-specific pre-pull and
capacity assertions, and refresh only the directly affected operator docs and
tests. No model weight pull is part of the design approval; runtime validation
may perform it on the verification AIPC.
