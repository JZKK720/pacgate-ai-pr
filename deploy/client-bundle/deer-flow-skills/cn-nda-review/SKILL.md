---
name: cn-nda-review
description: Review a confidentiality agreement (NDA / 保密协议) clause by clause from a Chinese-law perspective, flag unbalanced terms, and propose redlines. Use when a client asks whether an NDA is safe to sign, or when one party's template needs marking up.
---

<!-- Pacgate 2026-12-04: this skill deliberately declares NO `allowed-tools`.

     What the pinned runtime (deer-flow 2.2.0, deer-flow-pacgate:0.3.10) actually
     does with it, verified on the running container 2026-12-04:

     - parser.py splits a SCALAR into a list, so `allowed-tools: pacgate` loads
       as ('pacgate',) instead of being rejected. The earlier "rejected as
       non-string" claim was true of an older build and is no longer true here.
     - describe.py and the lead-agent prompt both say explicitly that
       `allowed-tools` is compatibility metadata and never restricts or grants
       tools: agent assembly and execution authorization own the ceiling.
     - No call site in the shipped code filters the model's tool list by a
       skill's `allowed_tools` (grep of packages/harness confirms no such read).

     History for the next person who reads an old note: on 0.2.x builds the
     loader had no `_split_portable_allowed_tools`, and an earlier revision
     wired skills into the tool assembly; the union semantics documented in
     docs/ideas/2026-10-30-deerflow-skill-evolution.md were measured there,
     against that build. They do not describe 2.2.0. Gate
     scripts/test-skill-evolution.ps1 E5 now asserts what 2.2.0 actually
     guarantees instead of the obsolete union rule. -->

# NDA review - Chinese law

Reviewing an NDA is a **form-and-balance** exercise, not a research one. Most
defects are visible on the page; the rest need the firm's own precedent.

## Before you start

- Confirm **which side you act for**. An NDA that is fine for a recipient is
  unacceptable for a discloser, and vice versa. If the user has not said, ask
  with `ask_clarification` - do not assume.
- Identify whether this is **one-way** (unilateral) or **mutual** (双向). Mutual
  NDAs that read like a one-way agreement with a swapped preamble are a common
  template defect.

## Read the document

Use `pacgate_pacgate_get_workspace` to find the document, then
`pacgate_pacgate_read_document`. If the document is binary and comes back as
base64, use `pacgate_pacgate_convert_document` first - it returns Markdown that
is directly readable.

Do **not** use `bash` to read the file. The sandbox cannot write under the
skills path, and `read_document` is the supported path for matter documents.

## The checklist

Work through these in order and report **every** item as present, absent, or
one-sided. Do not silently drop a line you find nothing wrong with - "clause 4
is balanced" is a finding.

1. **Definition of Confidential Information** - is it enumerated (narrow) or
   "all information disclosed in any form" (broad)? Broad definitions are normal
   between sophisticated parties and dangerous for an employee or a supplier.
2. **Exclusions / carve-outs** - the standard five: (a) already public, (b)
   already known to the recipient without duty, (c) independently developed, (d)
   received from a third party without duty, (e) required by law or regulator to
   be disclosed. **A missing (e) is a hard blocker** - the recipient cannot
   comply with a court order without breaching.
3. **Term of confidentiality** - perpetual is acceptable for trade secrets,
   aggressive for ordinary commercial information. Flag anything over 5 years
   for ordinary information.
4. **Residual knowledge** - absent clause means the recipient's staff may reuse
   what they remember. For a discloser (employer, licensor) this is a real leak.
5. **Permitted recipients** - employees, affiliates, professional advisers,
   financing parties. Is onward flow conditioned on written back-to-back
   obligations?
6. **Return / destruction** - obligation, deadline, certification, and whether
   one archival copy may be retained for legal/compliance purposes.
7. **Indemnity and liability** - is it one-way? Is there a cap? An uncapped
   one-way indemnity against the recipient is the single most common trap.
8. **Non-solicit / non-compete hidden in an NDA** - check for clauses that
   restrict hiring or competing. These need separate consideration and often
   separate advice under 劳动合同法 if the counterparty is an individual.
9. **Governing law and dispute forum** - foreign law or foreign arbitration in a
   purely domestic deal should be questioned, not just noted.
10. **Breach remedy** - injunctive relief clauses are standard; punitive
    liquidated damages are not enforceable as drafted in PRC practice and should
    be reframed as actual-loss compensation.

## Verifying authority

When a conclusion depends on a statute - for example the 民法典 provisions on
confidentiality and pre-contractual liability, or the 反不正当竞争法 provisions on
trade secrets - search the firm's corpus first:

```
pacgate_pacgate_kb_search(query="<statute or issue>", matter_id="<matter>")
```

Cite only what it returns. If it returns an `empty_reason`, say so plainly
("the firm corpus has no material on this point") rather than filling the gap
from memory.

**Do not state article numbers you have not seen in a retrieved source.** Article
numbering shifts with amendments, and a wrong article in a client-facing memo is
worse than no citation. Name the statute and the rule; let the lawyer add the
article, or retrieve it first.

Do **not** claim you checked 国家法律法规数据库, 北大法宝, or 元典法务. On this
deployment those connectors are unconfigured, and
`pacgate_pacgate_connector_search` returns an empty array. See "Research reality"
below.

## Output

Deliver a table, then a redline list:

| # | Clause | Position | Risk | Proposed change |
|---|--------|----------|------|-----------------|

Risk levels: **高** (must change before signing), **中** (negotiate), **低**
(acceptable, note for the file).

Then list the specific replacement wording for each 高 and 中 item. Draft in
Chinese for a Chinese-law agreement; keep defined terms consistent with the
original.

## 条款风险的第二意见

在自行判定风险等级之前，可以请本地决策引擎给出一个概率。它不写作，只回答有类型的
问题并返回概率——因此它是你自己判断的复核，不是替代。

对每个要进表的条款调用一次 `pacgate_pacgate_clause_risk`：

```
pacgate_pacgate_clause_risk(clause: "<单个条款正文>")
```

- `available: false`——该部署没有 laya 服务。照常继续，不要重试；返回值里已写明启用
  命令。
- 中文文本走**独立验证过的中文通路**（`routing.model` 报 `multilingual`），因为英文
  的三个是非问题在中文上实测为空——7 条高风险条款一条也没标出。所以中文返回的是
  `uncapped` / `unilateral` / `ambiguous` 三个问题的概率，另加 `verdict_withheld`。
- **`verdict_withheld: true` 不是"低风险"，是"引擎拒绝判断"。** 风险栏写"需律师复核"。
- `measured` 会给出该通路的实测值：召回率 0.86-1.00，精确率约 0.4。约每 2.5-3 个被
  升级的条款里只有 1 个真有问题——**误报是刻意的取向**，因为漏掉一个不公平条款的代价
  远高于多复核一次。所以 "high" 是"去读这一条"的提示，不是结论。

保密协议条款短、结构规整，适合这种逐条判断。但引擎只读一个有限长度的条款，不理解商业
背景和双方议价能力；它判为低风险的条款对你的客户仍可能不可接受。

**不要在给客户的表格里写原始概率。** 概率高且置信度足 → 高；不足以判断 → "需律师复核"。

## Research reality - read this before promising anything

The external legal connectors are **not available on this deployment**.
`pacgate_pacgate_connector_search` fans out across 元典, 北大法宝, 企查查,
法源开, CourtListener, SEC EDGAR, GLEIF, EUR-Lex and OpenCorporates, but only the
international free ones can answer, and this box has no outbound TLS, so it
returns `[]`. `pacgate_pacgate_list_connectors` shows the live availability
flags - check it rather than assuming.

Therefore:
- Ground conclusions in **the firm's own documents** via `pacgate_pacgate_kb_search`.
- Where the corpus is silent, say so and mark the point **"需律师核验"**.
- Never present recalled statutory text as verified. Never invent a citation.

## Boundaries

- This output is a **draft for lawyer review**, not legal advice to the client.
- Do not sign off, send, or promise a position to the counterparty.
- If the NDA touches employment, equity, or a transaction with its own
  indemnities, flag that it needs the responsible lawyer, not just this review.

## Improving this skill

If you find a defect pattern this checklist does not cover, patch this skill
with `skill_manage` (action `patch`) so the next review catches it. Prefer
patching over rewriting, and confirm with the user before changing a shared
skill.
