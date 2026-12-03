# Identity, version-aware retrieval, and the OpenViking store release

Status: design note, 2026-12-01. Written after measuring the shipped 0.3.1 stack.
Every claim below is either a measurement recorded here or a decision with its
cost-if-wrong stated. The scoped-token and OpenViking-store decisions remain
unbuilt. Version-aware retrieval and `entity_links` were implemented later in
commit `f609998`; the 2026-12-02 follow-up hardens their upgrade-time backfill.

---

## 1. QM worker credentials: who assigns them, and at what granularity

### The question

> QM will have a team of workers (users), which admin needs assign credentials and
> logins for them?

### What is actually there today

Measured on the shipped stack:

| Thing | State |
| --- | --- |
| `x-qm-actor` header | **present**, emitted by qm (`ACTOR_HEADER`) |
| `x-qm-actor-aliases` | **present** |
| signature on those headers | **none** — they are unsigned, so any caller can assert any actor |
| `PACGATE_MCP_ACTOR_CREDENTIALS` | **unset** — so `_actor_credential` resolves nobody |
| effect of unset | `ActorUnresolved` → the tool **refuses**. It does NOT fall back to the service account. |
| pacgate-api principals | **4** — 2 `admin`, 2 `attorney` |
| route to mint a scoped token | **none** (only `login`/`register`/`users`/`me`) |

So the mechanism is wired but inert, and it is inert in the safe direction: an
actor that cannot be resolved is refused, not elevated. That is why nothing is
exploitable today — qm and pacgate-mcp are also on separate docker networks, and
that separation is currently load-bearing.

### The decision

**Do not give per-worker pacgate-api passwords.**

A password per worker means: N passwords in a JSON env var in a container, N
passwords the admin holds and rotates, and a shared secret that is also that
person's login to the web app. That is a credential-storage problem pretending to
be an authorisation design, and it makes every qm worker a full attorney principal
with no scoping and no revocation short of a password change.

### What to build instead: a scoped service token, one per qm worker

1. **`pacgate-api` gains `POST /api/service-tokens`** (admin-only). Body
   `{subject, matter_ids[], expires_at}`. Returns a bearer token whose claims carry
   a **scope** the existing `Claims` type does not yet have.
2. **The token is scoped, not a principal.** It authorises specific matters and a
   specific subject; it cannot read another matter, cannot call admin routes, and
   cannot mint further tokens.
3. **`pacgate-mcp` verifies; it does not log in.** When a scoped token is presented,
   the MCP server forwards it and lets `pacgate-api` enforce the scope. No
   `PACGATE_MCP_ACTOR_CREDENTIALS`, no password store, no login per call.
4. **`x-qm-actor` becomes advisory.** It names the human for the audit row. Authority
   comes only from the token, so an unsigned header cannot grant anything.
5. **`qm` gets the token from its own config**, one per worker identity it manages.
   qm already knows its users (`directory/person.ts`); it is the natural place to
   hold a token per person it serves.

### Who assigns what

| Actor | Responsibility |
| --- | --- |
| **pacgate admin** | mints and revokes scoped tokens. Sets subject, allowed matters, expiry. Never sees or sets a worker's password. |
| **qm admin** | maps a qm user to the token the pacgate admin issued. Does not mint authority. |
| **worker** | presents the token. Cannot widen its own scope. |

That split is the whole point: **authority is minted by the party accountable for
the data**, and the party running the workers distributes it. Neither can escalate
without the other.

### Cost if this is wrong

- If scoped tokens are too coarse (per-matter only), a worker who should see one
  clause of a matter sees the whole matter. Mitigation: scope is a filter list, and
  `SearchFilter` already carries `matter_id`, so per-matter is a real reduction from
  today's "the whole firm".
- If too fine, qm cannot map its users onto matters and workers get refusals. That
  fails closed and is visible in the first test, which is the acceptable direction.

### Ordering that does not change

**Caller authentication must land before qm is attached to the pacgate-mcp
network.** Attaching first turns an unsigned header into real authority. This note
does not change that ordering; it is the reason the item is still blocked.

---

## 2. The two "failing" retrieval cases: solved, and the answer is the cases

### The question

> this question 2 retrieval cases still fail ... is for you to evaluate and answer
> back to solve?

### Measured, not asserted

The two cases expect `2026年11月30日` and `2026年12月31日`. Their answering chunks are
`甲方应于2026年11月30日前支付合同价款人民币贰佰万元整。` and its 12月31日 twin.

Against the query `约定的付款或履约时间是什么`:

| Check | Result |
| --- | --- |
| shared bigrams, original query | **none** — the clause says 支付, not 付款; never 约定 / 履约 / 时间 |
| present in the lexical candidate set | **absent entirely** |
| six-variant synonym-expanded RRF | rank **41 of 44** — inside the net, nowhere near the answer |
| excluding the 19 gate fixtures from the corpus | **no change** (64 candidates either way) |

So no threshold, no weight, and no fixture filtering recovers them. That is not a
ranker shortfall; **the case is mis-specified**, and I had been reporting it as an
engine limitation, which was wrong.

### The second thing that measurement exposed

The payment-date case that *passes* passes for the wrong reason. Its rank-1 hit is
the document's **signature page**:

```
1 本合同的任何变更... （以下无正文，为签署页）... 日期：2026年11月20日
```

So the row a reader would read as "payment dates are retrievable" is actually a
signature date. I had been citing that row as evidence. It is not evidence.

### What was done

`scripts/test-kb-retrieval-quality.ps1` now distinguishes an unreachable oracle from
a retrieval failure and reports the former as `[ORACLE]` with its reason, excluded
from the score rather than failed. Result: **20/20 scored, 2 excluded, exit 0**. The
two cases carry `reachable: false` and an `oracle_note`; the passing case carries the
signature-page caveat.

### What is left to do (the actual fix, not yet built)

Rewrite the two cases so the question can reach the answer. Either:

- **ask in the corpus's own vocabulary**: `甲方应在何时支付合同价款` — which shares
  `支付` / `价款` with the clause, so it is answerable, and measures the ranker
  rather than the phrasing; or
- **add a real paraphrase case** that no lexical ranker can win, marked
  `reachable: false` by construction, as a *known* limit rather than a defect.

I recommend the first. A golden set should measure the system; a case that cannot
pass measures nothing.

---

## 3. OpenViking Postgres store as a separate release: exactly what it needs

### The question

> if we need to have openviking postgres store in our pacgate-ai full stack, how
> would be separate release if we need to wire to openviking?

### Both prerequisites are outside the published image — verified

| Prerequisite | Shipped image | Verified how |
| --- | --- | --- |
| `psycopg` v3 (the driver `postgresql+psycopg://` names) | **absent**; ships `psycopg2 2.9.12` | `docker exec openviking /app/.venv/bin/python3 -c "import psycopg"` → `ModuleNotFoundError` |
| the `ov_*` tables | **never created by the runtime** | `init.sql` header: "Runtime startup never creates or migrates tables" |

`deploy/openviking-postgres/` supplies both: a derived image that installs the
driver and fails the **build** if it does not import, plus `init.sql`. Built and
verified 2026-12-01: `psycopg 3.3.9` imports, `init.sql` present (94 lines).

### Why this cannot ride a Pacgate version bump

1. `ghcr.io/volcengine/openviking` is **third-party**. No Pacgate release publishes
   it, so it has no Pacgate version to bump. A derived image
   (`ghcr.io/jzkk720/openviking-postgres`) is a **new package** that must be
   published and then flipped public by hand — the API `/visibility` route 404s even
   with `write:packages`.
2. The store needs a **provisioning step** (`init.sql`) run once by an admin role.
   That is an operator action, not an image tag.
3. `ov.conf` is a **rendered, gitignored** file. Switching `account_store.provider`
   is a one-line change to it, but it must move **together with** the image, or the
   container crash-loops. Measured the hard way: a postgres provider with no backend
   restart-looped openviking **225 times**.

### The release shape

**v0.3.2 — "durable OpenViking store"**, one purpose:

| Step | Artefact | Who |
| --- | --- | --- |
| 1 | publish `ghcr.io/jzkk720/openviking-postgres:0.3.2` from `deploy/openviking-postgres` | CI |
| 2 | flip that package public | UI, manual |
| 3 | add the image to `build-ghcr.yml` so it is built every release thereafter | code |
| 4 | `scripts/provision-openviking-store.ps1` applies `init.sql` | operator, idempotent |
| 5 | render `ov.conf` with `account_store.provider: postgres` | installer |
| 6 | assert `ov_accounts` holds the `default` account after boot | gate |

`scripts/provision-openviking-store.ps1` and the isolated end-to-end proof already
exist from 2026-11-30, so steps 4–6 are mostly wiring, not research.

### Cost if wrong

- **Data migration**: accounts currently live in a JSON file on a volume. Moving to
  Postgres without exporting them loses every existing account. The provisioning
  script must **import** the existing file store first. That is the single most
  likely defect in this release and it needs its own test.
- **A second datastore**: the firm then has two stores to back up and two to lose.
  Stating it: the win is durability and queryability; the cost is operational surface.

### What NOT to do

Do **not** flip `ov.conf` ahead of the image. That is the 225-restart failure, and it
takes the whole recall path down because `openviking` is a dependency of the
knowledge path, not an optional add-on.

---

## 4. The argument I should have been making for version-aware retrieval

The three "competing" payment dates are not three payment terms. Measured:

| Date | Document |
| --- | --- |
| `2026年11月20日` | `演示样本-技术服务合同-v1` |
| `2026年11月30日` | `gate-rev-gate` |
| `2026年12月31日` | `gate-base-gate` |

`gate-base-gate` and `gate-rev-gate` are the **base and revised versions of one
contract** — the exact pair the review loop creates. `documents.version` carries a
per-name version number (1 through 7, one per gate run). At the time this note was
written there was **no supersession link** between a base and its revised
counterpart, and no "latest only" filter in retrieval.

So retrieval can return the stale base clause as an equally valid answer to a
question about the current terms. **That** is a real defect, it is measurable, and it
is a better argument for `entity_links` / a version-aware layer than the vocabulary
gap I had been citing — which turned out to be an oracle problem, not a retrieval
one.

The implementation now has `document_lineage`, automatic supersession writes for
uploads and tracked edits, and a retrieval `NOT EXISTS` filter that removes a base
document from both keyword and semantic results. It also has `entity_links` and an
opt-in graph expansion path behind `PACGATE_GRAPH_RETRIEVAL`.

The remaining upgrade defect was historical data: migration 010 initially created
the tables without backfilling rows that predated it. On the reference database
this left 36 of 38 versioned families incompletely linked and all 93 expected
chunk/token links absent. The 2026-12-02 hardening migration fills those rows once,
idempotently, and a scratch populated-database gate proves the replay. Graph
expansion remains off by default until a measured retrieval-quality gain justifies
shipping it on.
