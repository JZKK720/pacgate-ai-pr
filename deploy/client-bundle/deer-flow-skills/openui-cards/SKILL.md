---
name: openui-cards
description: Render a structured, interactive card inside the chat reply using a fenced ```openui block - use when the user asks to "show", "display", "summarise as a card/table/chart", or when a tool result is a set of records that prose would bury (matter facts, matter list, document inventory, search hits, citation lists, comparisons). Not for prose questions, and never for inventing data.
---

<!-- Pacgate 2026-12-04: no `allowed-tools` on purpose - see cn-nda-review.
     deer-flow 2.2.0 treats it as non-enforced compatibility metadata. -->

# OpenUI cards in chat

The deer-flow chat renders ```` ```openui ```` fenced blocks in your reply as a
live React card (the `@openuidev/react-ui` `openuiChatLibrary`). Everything
outside the fence is ordinary markdown and renders as normal. This is the ONLY
OpenUI path - there is no separate console page, no second stream, and no
`CUSTOM` AG-UI event to emit from here.

## When to use it

- The user asked to **see** something structured: a matter summary, a document
  list with versions and sizes, comparison of N candidates, a chart of counts,
  a fill-in form.
- You already have the values from a tool call this turn. Never fabricate them
  to fill a card.
- More than ~6 parallel facts that would read as a wall of prose.

## When NOT to use it

- A single fact, a yes/no, or a short sentence. Prose wins.
- The answer depends on data you have not fetched yet. Fetch first, then render.
- Anything legal-substantive that needs citation context around it - keep the
  analysis in prose and use the card only for the fact table.

## How to write the block

````
Here is what is on the matter:

```openui
root = Card([hdr, body])
hdr = CardHeader("Matter summary", "default - 12 documents")
body = EntityList([
  {left: "Matter ID", right: "4e1d30cc-649f-482a-8ad1-7e7b91b47733"},
  {left: "Documents", right: "12", rightVariant: "number"},
  {left: "Sanitization", right: "9 sanitized, 3 pending"}
])
```
````

Rules that are not negotiable:

1. `root = Card([...])` is the FIRST line. Not optional - the renderer keys off
   `root`.
2. Plain snake_case identifiers, `=` assignments, one per line. No imports, no
   `function`, no `const`, no semicolons.
3. Strings are double-quoted and on ONE line. Escape `\"` and `\\`. Flatten
   newlines to a space.
4. Arguments are POSITIONAL, not named. `EntityList([...], "small")`, never
   `EntityList(items=..., size=...)`. A colon inside a call is a parse error.
5. Every identifier you define must be referenced by something reachable from
   `root`, or it is silently dropped. Define children, then list them in the
   parent.
6. Components are PascalCase; they must exist in `openuiChatLibrary`.
   If you are unsure a component or its argument order exists, say so in prose
   instead of guessing - a wrong guess renders an error box in the chat.
7. Keep the fence to ONE card per reply. The renderer streams it; a second
   fence in the same message is legal but confusing.
8. Do not wrap the block in a code fence of another language, and do not put
   prose inside the fence.

## Components worth knowing

Signatures below are copied from `openuiChatLibrary.toSpec()` on the pinned
`@openuidev/react-ui`, not from memory. If you need a component not listed,
dump the library's own prompt before guessing:

```text
Card(children: ...[], sources?)            - root container, one per fence
CardHeader(title?: string, subtitle?: string)
EntityList(rows?: {left: string, right: string, rightVariant?: "text" | "number"}[], size?: "small" | "default", header?, footer?)
Table(columns: Col[])   Col(label: string, data: any, type?: "string" | "number" | "action")
TextContent(text: string, size?: "small" | "default" | "large" | "small-heavy" | "large-heavy")
MarkDownRenderer(text: string)
Callout(variant: "info" | "warning" | "error" | "success" | "neutral", title: string, description: string)
ListBlock(items: ListItem[], variant?: "number" | "image", size?: "default" | "small")
ListItem(title: string, subtitle?: string, ...)
TagBlock / Tag
BarChart(labels: string[], series: Series[], ...)   Series(category: string, values: number[])
LineChart / AreaChart / PieChart / RadarChart / ScatterChart - same Chart family
Steps(items: StepsItem[])   StepsItem(title: string, description?: string)
```

`Table` columns are parallel data arrays - every `Col` must carry the same
number of entries. Charts need real numbers from a tool result, never
estimates. Omit a row you have no value for; do not invent one.

## Buttons and clicks

A card becomes interactive with `Button` and `@ToAssistant(...)`. A click on a
button with a `@ToAssistant` step becomes a **new user turn** in the same
thread, carrying the label as the user-visible text and
`additional_kwargs.openui_action = { type, params?, form_name?, form_state? }`
with whatever context the step declared. `@OpenUrl("https://…")` opens the URL
in a new tab and does not reach the model.

```openui
root = Card([hdr, btns])
hdr = CardHeader("Matter 42", "12 documents")
btns = Buttons([openBtn, sumBtn])
openBtn = Button("Open summary", @OpenUrl("https://example.com/matters/42"))
sumBtn = Button("Summarise", @ToAssistant("Summarise matter 42", { matterId: "42" }))
```

Rules:

1. Never invent the URL. Only emit `@OpenUrl` for a URL a tool actually returned.
2. The message string in `@ToAssistant` is what the user "said" - keep it
   specific and first-person, and put machine-readable detail in the optional
   context object rather than in the prose.
3. Keep buttons to a single decision. A wall of buttons is a form, and forms
   belong in `Form`/`FormControl` if the data is structured.
4. `Button` without an action sends its own label as the user turn (equivalent
   to `@ToAssistant("<label>")`). Use that for simple prompts.
5. Never put an external action behind a button the user did not ask for -
   a card is not a remote control for the workspace.

## Grounding

Every value in the card must come from a tool result in this conversation or
from the user's own message. If a field is unknown, omit the row rather than
write "N/A" or a guess. Never invent a matter id, document name, date, count,
or citation.

## Failure modes the parser actually produces

The `@openuidev/lang-core` parser does not throw on bad input; it returns errors
in `ParseResult.meta.errors` and renders what it can. The frontend surfaces
those as an inline callout under the card. What the agent should expect:

- **Positional arg of the wrong shape** - `rightVariant: "banana"` yields
  `type-mismatch` (`expects one of ["text", "number"]`). The offending field is
  dropped, the rest of the card renders.
- **A name defined but never reachable from `root`** - the parser reports it in
  `meta.orphaned` and silently drops it. "I defined it, why is it missing" is
  always this: wire it into `root`.
- **A name referenced but never defined** - reported in `meta.unresolved`.
- **A non-object row in an object array** (`EntityList` rows, `Col` data, etc.)
  - type-mismatch against `{left, right, ...}`; the row is dropped.
- **Unbalanced fence** (opened ```` ```openui ```` with no closing fence) - the
  client-side splitter treats everything to end-of-message as the program.
  Keep prose after the card outside the fence.
- **Wrong component name** - `openuiChatLibrary` is the only registry; no
  fuzzy match. A card with an unknown root renders nothing.

## Verifying against the installed library

The signature list above is a convenience, not the source of truth - the pinned
`@openuidev/react-ui` is. A maintainer with the frontend checkout can print the
library's own prompt (every component with its positional arguments and the
syntax rules the parser enforces) with:

```bash
node --experimental-vm-modules -e \
  "import('@openuidev/react-ui/genui-lib').then(m => console.log(m.openuiChatLibrary.prompt({})))"
```

Fence parsing/splitting is covered by
`deploy/frontend-patches/files/tests/unit/core/streamdown/openui-fence.test.ts`.
The OpenUI card itself is not unit-tested - it is a client renderer.
