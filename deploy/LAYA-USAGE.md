# Using laya as a decision model — operating guide

**Audience:** whoever is running a contract review and wants a second opinion, or
an engineer wiring it into a pipeline. Everything here was measured on the
0.3.0 stack, 2026-11-29. Where a number is quoted, it names the dataset it came
from; nothing here is a marketing claim.

`laya` is **not** a chat model. It does not write, summarise, or explain. You ask
it typed questions about a bounded piece of text and it returns a probability
with an explicit abstention. That shape decides where it belongs.

---

## 1. What it is for, in one sentence

**Judging clauses your pipeline has already extracted** — not reading a contract.

The tempting use is "analyse this contract". It cannot: the engine judges a
bounded state, and a whole agreement exceeds its window. It refuses rather than
grading a prefix, which is honest but not what you wanted.

What it buys you is **scale at a price where per-clause judgement is otherwise
unaffordable**. Measured cost on this box (CPU torch, no CUDA):

| operation | measured |
| --- | --- |
| resident memory, both checkpoints idle | 4.437 GiB |
| 1 English question, warm | 288 ms median |
| 1 Chinese question, warm | 109 ms median |
| 4 English flags, one call | 707–1150 ms (~177 ms/question) |
| batch endpoint, 8 clauses × 4 flags | 795 ms/clause |
| batch endpoint, 32 clauses × 4 flags | 920 ms/clause |

Two corrections to earlier claims, both measured rather than argued: batching
does **not** amortise at clause level (it is slower per clause than one call per
clause), and "0.3 s per English clause" was a one-question call — the shipped
tool asks four and costs ~1 s.

`device: cpu` is a preference, not a constraint: the image pins the CPU wheel, so
this box's GPU is unreachable without a different image, not without a flag.

---

## 2. The two tools, and which to call

### `pacgate_clause_risk` — the graded triage signal

Call once per clause you intend to review. Returns `risk` (high/medium/low) with
probabilities, plus `favored_party`.

```
pacgate_clause_risk(clause: "The Customer shall indemnify the Supplier
  against all losses, claims and damages of any kind without limitation.")
```

Measured on that clause:

```
risk.choice        = high
answer_confidence  = 0.9038
routing.model      = english
```

### `pacgate_clause_flags` — four narrower yes/no questions

Returns a probability per flag. Use when one of these four is the specific thing
you are checking.

| flag | meaning |
| --- | --- |
| `uncapped_liability` | no cap on what one side can be made to pay |
| `unilateral_termination` | one party may end it, the other may not |
| `auto_renewal` | renews unless notice is given |
| `dispute_waiver` | waives or restricts the right to litigate/arbitrate |

**Read the response shape correctly** — the probability is `noul`, not a
top-level field, and it sits under `answers`:

```json
{ "available": true,
  "answers": {
    "uncapped_liability": { "type": "noul", "noul": 0.9387,
                            "answer_confidence": 0.9387,
                            "abstention": "passed",
                            "abstention_threshold": 0.55 } } }
```

### `pacgate_route_language` — which checkpoint would be used

No inference, no model load. Useful before trusting a batch: it tells you whether
the English-tuned or the Chinese-capable checkpoint will judge the text.

---

## 3. How much weight to give each number

This is the part that decides whether you are using it or misusing it.

### English — CUAD, 25 contracts, 80 predictions

| flag | AUC | P | R |
| --- | --- | --- | --- |
| `uncapped_liability` | 0.931 | 0.83 | 0.83 |
| `termination_for_convenience` | 0.988 | 1.00 | 0.81 |
| `auto_renewal` | 0.942 | 0.90 | 0.82 |
| `dispute_waiver` | 1.000 | 1.00 | 0.71 |

**One row is not the question this tool asks.** The 0.988 belongs to
`termination_for_convenience` ("may a party end this without cause?"). The shipped
flag is `unilateral_termination`, which adds an asymmetry CUAD does not annotate —
and on identical clauses the asymmetry question scores **0.600**, not 0.988.

I reproduced exactly that on this stack: a **mutual** termination clause (both
parties, 30 days' notice) came back **0.607** — flagged. The clause is balanced;
the flag is the weakest of the four. Treat a high `unilateral_termination` as
**"go read the termination clause"**, never as a finding.

`uncapped_liability` and `auto_renewal` did separate cleanly in the same test
(0.96 vs 0.17, 0.97 vs 0.51).

### Chinese — a different path, and not a translation of the English one

The English three-way question was measured at **chance** on Chinese, recall
**0.00** — it flagged none of 7 high-risk clauses. So Chinese uses three dedicated
yes/no questions on the multilingual checkpoint:

| metric | CCL-DRR, 6794 Chinese contract clauses, MIT |
| --- | --- |
| recall, high-risk class | **0.86–1.00** across four seeds |
| precision | 0.35–0.43 |
| accuracy | 0.38–0.57 (chance 0.333) |

**Recall is the point, and over-flagging is deliberate:** roughly **2.5–3 clauses
are escalated per genuinely risky one**. A missed unfair term is expensive; an
unnecessary review is not. A `high` is therefore "put a human on this clause".

Reproduce with `scripts/bench-laya-chinese-risk.ps1` (gates on recall) and
`scripts/bench-laya-clause-flags.ps1`.

---

## 4. The abstention rule — the single thing most likely to be got wrong

`min_confidence` defaults to **0.55**. An answer below it is **not an answer**.

- **English:** comes back with `low_confidence: true`. It is not hidden — treat it
  as "a human should read this clause".
- **`favored_party`:** abstains often. Measured `client 0.297 / counterparty 0.227 /
  neutral 0.476` on a clause that plainly favoured the counterparty. An abstention
  is information (the wording is not clearly asymmetric), not a gap to fill in.
- **Chinese:** the grade is **withheld outright** — `verdict_withheld: true`. A
  clause the engine declined to judge is **not** a low-risk clause. This is the
  sharpest edge: writing "低" where the engine said "I decline" turns a refusal
  into clearance.

Never put a raw probability in a client-facing document. Translate it: confident
high → High; uncertain → "requires lawyer review".

---

## 5. Where it fits in a real review

```
document
  └─ upload ─ extract ─ sanitize ─┐
                                  │
        per clause ───────────────┘
              ↓
     pacgate_clause_risk / _flags        ← laya (calibrated second opinion)
              ↓
       your own analysis               ← the one that decides
              ↓
        clause table + redlines
```

Recommended use, in order of value:

1. **Catch what you missed.** Run every extracted clause. At ~1 s/clause a 60-clause
   agreement costs a minute of CPU and no API spend.
2. **Give the table a consistent baseline.** Your own level calls drift across 40
   rows; the engine's do not. Where you disagree, look again — both directions.
3. **Screen long-tailed matters.** A portfolio triage pass that escalates 2–3×
   more than necessary is still cheaper than a first-year read of everything.
4. **Route by language.** `pacgate_route_language` tells you which checkpoint and
   which measured reliability applies, before you trust a batch.

What it must **not** become: a replacement for the reasoning model. It answers
typed questions; it does not write. The review narrative stays with the large
local model.

---

## 6. Operating it

**Enable it** (it is a profile, because of the 1.2 GB checkpoint):

```powershell
docker compose -f compose.prod.yaml --profile laya up -d laya
# or, on a fresh install:
.\install.ps1 -WithLaya
```

**It degrades honestly when absent.** Both tools return `available: false` plus
the exact command to enable it, and nothing else in the stack changes. Treat that
field as the capability check — do not retry.

**Reaching it**

| from | how |
| --- | --- |
| deer-flow agent | MCP tools `pacgate_pacgate_clause_risk`, `pacgate_pacgate_clause_flags` |
| pacgate-mcp / any HTTP client | `POST http://laya:8000/v1/systemone` |
| qm sandbox | **not reachable** — its CLI has no clause subcommand; hand the clause to a deer-flow reviewer |
| host shell | no published port by design; use `docker exec` |

The model-facing names carry a **double prefix** because deer-flow's adapter
prepends the server name; the wire name is `pacgate_clause_risk`. Call the wire
name against MCP and you get `Unknown tool`.

**Health**

```bash
docker exec pacgate-mcp python -c "import urllib.request;print(urllib.request.urlopen('http://laya:8000/health',timeout=6).status)"
```

A container that exists but is stopped is a failure, not a skip — it usually means
`LAYA_MODELS` names a checkpoint the cache lacks. `scripts/test-laya-tools.ps1`
(43 assertions, now in the suite) checks exactly that, including a live English
round-trip.

---

## 7. Cost and provenance

- **Apache-2.0** — GitHub API `license.spdx_id`, ModelScope card, README footer.
  Redistribution is permitted, which is why the weights ship inside the image.
- **No network at runtime.** `HF_HUB_OFFLINE=1` and baked weights; a lookup failure
  is loud rather than silently reaching out.
- **Local only.** Prompts never leave the machine for this lane, unlike the
  deliberate `:cloud` decision for deer-flow's chat models.
- **CPU.** ~4.4 GiB resident with both checkpoints. Enabling it on an AIPC with a
  large local model already resident can push the host into swap — that is why it
  is opt-in, not automatic.
