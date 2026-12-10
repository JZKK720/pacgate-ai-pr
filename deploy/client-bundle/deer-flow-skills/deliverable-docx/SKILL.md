---
name: deliverable-docx
description: Build a branded Word/PowerPoint/Excel deliverable with officecli using the measured recipe for this stack - markdown body, batch for styles/header/footer/section, mermaid via the diagram element for figures, validate once, ship. Use whenever the user asks for a .docx/.xlsx/.pptx, a branded report, a legal opinion, a client letter, a cover memo, a bilingual document, or any file to hand to someone outside the conversation.
---

<!-- Pacgate 2026-12-09: written after a run burned 3 x 2000 tool calls and
     shipped an empty document. The failure was never a missing capability;
     it was probing `officecli help` instead of executing a known-good recipe.
     This skill IS the recipe. Follow it in order. -->

# Deliverable documents (docx / xlsx / pptx)

Two failure modes this skill exists to prevent:

1. **The probe loop.** Running `officecli help` / `officecli query` /
   `officecli view` dozens of times to "discover" the tool, then never building
   the document. One `help` call per element you actually did not know, then
   stop. If you catch yourself running a second `help` for the same topic,
   stop and follow the recipe below instead. The full, verbatim
   `officecli help` output, captured read-only from the running deer-flow
   container (`officecli --version` = 1.0.164), is in
   `references/officecli-help.txt` next to this file: a version banner, then the
   global `officecli help` command list, then `docx` element help for
   `section`, `markdown`, `style`, `header`, `footer`, `diagram`, `toc`,
   `picture`, `paragraph`, `table`, `field`, `bookmark`, `comment` and
   `chart`. Read that file instead of probing the tool.
2. **The empty file.** `officecli validate` passes on a document with no
   content. A passing validate is not a deliverable. The check that matters is
   `query paragraph --compact` showing the body text, plus `header`/`footer`.

## The whole job in one recipe

Do these five steps in order. Do not interleave inspection with creation.

1. **Write the Markdown source** with `write_file` to `/mnt/user-data/workspace/<name>.md`.
   ATX headings (`#`..`####`), blank line between blocks, GFM pipe tables.
   Inline formatting works (`**bold**`, `*italic*`, `` `code` ``). Put the
   figure placeholders in the markdown as literal tokens like `[[FIG:roadmap]]`
   so the batch step can find and replace them, or insert figures after the
   markdown import.

2. **Create the file and import the body in one call.**

   ```bash
   officecli create /mnt/user-data/workspace/<name>.docx
   ```

   Then one `officecli batch` with an array, in this fixed order - `section`
   FIRST, then `markdown` (the markdown command is add-only and expands to
   native elements):

   ```json
   [{"command":"add","parent":"/","type":"section","props":{"pageWidth":"21cm","pageHeight":"29.7cm","marginTop":"2.2cm","marginBottom":"2.2cm","marginLeft":"2.2cm","marginRight":"2.2cm"}},
    {"command":"add","parent":"/","type":"markdown","props":{"src":"/mnt/user-data/workspace/<name>.md"}}]
   ```

   Call it: `officecli batch /mnt/user-data/workspace/<name>.docx --input /mnt/user-data/workspace/build-1.json`

   Measured on officecli 1.0.164: section-then-markdown succeeds and yields the
   section plus the expanded body paragraphs. Keep this order exactly - the
   page geometry is settled before content is laid out. A4 here; use
   `pageWidth="21.6cm" pageHeight="27.9cm"` for US Letter.

3. **Style it in a SECOND batch** (after the markdown import, because the import
   is what creates `/styles/Heading1`). This is the one thing that cannot be in
   the same batch:

   ```json
   [{"command":"set","path":"/styles/Heading1","props":{"font":"Georgia","font.ea":"SimSun","size":20,"bold":true,"color":"#0F2A43","spaceBefore":18,"spaceAfter":6}},
    {"command":"set","path":"/styles/Heading2","props":{"font":"Georgia","font.ea":"SimSun","size":14,"bold":true,"color":"#1F4E79","spaceBefore":12,"spaceAfter":4}},
    {"command":"set","path":"/styles/Normal","props":{"font":"Georgia","font.ea":"SimSun","size":10.5}},
    {"command":"add","parent":"/","type":"header","props":{"type":"default","text":"Pacgate  |  <matter or document title>","align":"left","font":"Georgia","size":9,"color":"#5B6770"}},
    {"command":"add","parent":"/","type":"footer","props":{"type":"default","field":"page","align":"center","font":"Georgia","size":9,"color":"#5B6770"}}]
   ```

   `font.ea` is the East-Asian slot - set it to SimSun (or SimHei for sans) or
   Chinese body text silently falls back to a Latin face and renders wrong.

   Brand palette: deep navy `#0F2A43` (headings), mid navy `#1F4E79` (H2),
   gold `#C9A227` (accents), slate `#5B6770` (header/footer chrome), body `#1A1A1A`.

4. **Figures.** Prefer a native mermaid diagram over a hand-authored image:

   ```json
   {"command":"add","parent":"/","type":"diagram","props":{"mermaid":"flowchart LR; A[Client] --> B[Pacgate] --> C[Deliverable]","width":"15cm"}}
   ```

   `diagram` uses the built-in synthesizer (no network) and produces an editable
   group. Only supported types: `flowchart`/`graph` and `sequenceDiagram`.
   For anything else, reference a PNG you already have with `picture`:

   ```json
   {"command":"add","parent":"/body/p[@paraId=00100000]","type":"picture","props":{"src":"/mnt/user-data/workspace/fig1.png","width":"15cm","alt":"Figure 1: route overview"}}
   ```

   `picture` must anchor to an existing paragraph - create it first with an
   empty `paragraph` add, then read its `paraId` from `query paragraph`.

   **Never** write matplotlib/PIL code to draw a chart if the same figure is
   expressible as a mermaid diagram. Only reach for Python imaging when the
   figure genuinely is not a graph (a scanned page, a photo, a rendered chart
   with data labels).

5. **TOC** (only when the document is long enough to need one):

   ```json
   {"command":"add","parent":"/","type":"toc","props":{"levels":"1-2","title":"目录","pageNumbers":true}}
   ```

   Word rebuilds the field on open, so a freshly built file shows an empty TOC
   until opened in Word. That is expected, not a defect - say so when you
   deliver. Do not try to pre-render it.


## Asking "how does it look when printed?" - read this first

**There is no renderer on this stack.** Verified 2026-12-10: no `soffice`, no
`libreoffice`, no `unoconv`, no officecli PDF exporter plugin, no headless
browser. `officecli view <file> pdf` fails with "No exporter plugin found";
`screenshot` fails with "No headless browser available".

So when the user asks whether pictures, tables, fonts or pagination will look
right **in print**, you cannot answer by producing a PDF or an image. Do not try.
Do not write a Python script that attempts to rasterise it either. That loop has
already burned multiple 400-step runs.

**The one command that answers the question is `issues`:**

```bash
officecli view <file> issues              # all findings
officecli view <file> issues --type format   # layout/typography only
officecli view <file> issues --json          # structured, for a summary
```

It reports exactly the print-relevant defect classes - picture aspect ratio,
pictures clipped by line spacing, missing first-line indent, mixed CJK/Latin
punctuation, empty paragraphs, TOC/field not evaluated. Measured on the
2026-12-09 Legal-Journey report (355 KB): 91 findings in one call.

Report those findings, fix what you can with a single `officecli batch`, re-run
`issues` once, and stop. State plainly that pagination and font substitution can
only be confirmed by opening the file in Word on the client machine.

## Verification (do this, nothing more)

```bash
officecli validate <file>          # must say "Validation passed"
officecli query <file> paragraph --compact | head -20
officecli query <file> header --compact
officecli query <file> footer --compact
```

`query` must show your actual body text, not `(empty)`. If the body is empty,
the markdown import failed - read its stderr, fix the markdown, rebuild. Do not
start "inspecting" with `view`, `get`, or raw XML.

Then `cp` the file to `/mnt/user-data/outputs/` and call `present_files`.

## Hard limits on exploration

- `officecli help <element>` **once** per element you have not used before in
  this run. Never twice for the same element.
- `officecli view`, `raw`, `get`, `query` are for the final check above, not for
  "understanding" the file mid-build.
- No `pip install`. The image has no egress; a pip attempt burns the run.
- No hand-assembled OOXML, no `lxml`, no dumping `word/document.xml`. See the
  system prompt - that path produced a 0-paragraph document.
- Total budget for a branded DOCX with a diagram and a TOC: ~15 tool calls. If
  you are past 30 and have no file, stop and say what is blocking you.
- **Never write your own inspection tooling.** Do not create `audit.py`,
  `printaudit*.py`, `aspect*.py`, `imgsz*.py` or any script that parses the
  OOXML to answer a question `officecli` already answers. `officecli query`,
  `officecli view issues` and `officecli raw` ARE the inspection interface.
  Measured 2026-12-09/10: twelve hand-written audit scripts across two runs is
  exactly what consumed the step budget. If a question cannot be answered with
  an `officecli` subcommand, say so and move on.
- A verified deliverable already sitting in `outputs/` is a finished job.
  Re-opening it to "improve" formatting after the user has it is the same loop
  in different clothes. Answer the follow-up with `issues`, then stop.

## Known gotchas (measured on this stack, officecli 1.0.164)

- `batch` is **atomic by default**: one failing command rolls back the whole
  batch. Fix the JSON; do not retry the same batch. Use `--best-effort` only
  when you genuinely want partial application.
- A batch item for `set path=/styles/Heading1` fails if `Heading1` does not
  exist yet. The markdown import creates it, so the style/header/footer batch
  MUST come after the section+markdown batch. Do not merge them.
- The sandbox rejects any `/`-prefixed token on a bash command line as an
  unsafe absolute path. Selectors belong in the JSON file, never in the argv.
  `officecli create/validate/close/query/view <path>` take a plain file path and
  are fine; `batch --input file.json` keeps selectors in the file.
- `markdown` is add-only. There is no update; to change content, remove the
  elements and re-add, or rebuild from the source `.md`.
- `toc` is a complex field; the entries render in Word, not in `query`. The
  `query toc --compact` output shows the field instruction, not the resolved
  list.
- `diagram` with `render=image` needs a headless browser and network for
  mermaid.js; this stack has neither. Use the default native render, or
  `render=native` explicitly.
- CJK text needs `font.ea` set on the style (Step 3) or it renders as boxes.
- `picture` needs the paragraph to already exist; it cannot create one.

## When NOT to use this skill

- Editing a document the client supplied: open it with `officecli`, edit the
  specific elements, `validate`, deliver. Do not rebuild it from markdown.
- A spreadsheet or slide deck with real data: same recipe (markdown-ish layout
  is not supported there; use `add` per element), but the probe budget is the
  same - one `help` per element, then build.
- A Word file the user just wants summarized: read it with `markitdown`, no
  officecli at all.
