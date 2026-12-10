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


## Asking "how does it look when printed?" - do this, it works

A print proof IS available on this stack, in two commands. Verified 2026-12-10
on the 355 KB Legal-Journey report: 13-page PDF, 4 images, 8 tables, CJK intact.

```bash
officecli view <file> html -o /tmp/<name>.html    # self-contained HTML (images inlined)
weasyprint /tmp/<name>.html /tmp/<name>.pdf       # -> real paginated PDF
```

Then check it and report:

```bash
python3 -c "import re;d=open('/tmp/<name>.pdf','rb').read();print('pages',len(re.findall(rb'/Type\s*/Page[^s]',d)))"
```

### What this proof does NOT tell you

- **Font substitution - and the fix that closes most of it.** The image ships
  Noto CJK plus liberation/crosextra metric clones are available from Debian, so
  ask for `fonts-crosextra-carlito fonts-crosextra-caladea fonts-liberation` to be
  baked into the image if you need Calibri/Arial/Times metrics: Carlito is metric-compatible with Calibri
  and Liberation Serif with Times New Roman. `Georgia` has no metric clone, so it
  still falls back to DejaVu Serif. Say so
  explicitly rather than claiming the layout matches.
- **Word-only fields.** `toc`, `PAGE`/`NUMPAGES` and cross-references are rebuilt
  by Word on open, not by officecli or weasyprint.

So: produce the proof, name those two caveats, DELIVER THE FILES, and stop.

### LOOK AT THE PAGE IMAGES - do not measure them

After rendering, you have real page images. **Open them with `view_image`.**
That is the whole point of rendering: you can see the layout, so look at it.

Do NOT instead write a script that measures `get_text("blocks")` x-coordinates,
`get_drawings()` rects, CSS `box-sizing`, or inline `width:` values to infer
whether content overflows. Measured 2026-12-10: one run rendered a valid 13-page
PDF and 18 page images, then wrote **59** `an*.py` scripts measuring pixel
boundaries and never once looked at an image. It hit the step limit with the work
finished but nothing delivered.

What to do, in order, and then STOP:

1. Render the pages (commands above).
2. `view_image` the first, the last, and any page holding a figure or table.
   Say what you actually see. If something overflows or a figure is separated
   from its caption, fix it with ONE `officecli batch` and re-render.
3. `cp` the DOCX **and** the PDF to `/mnt/user-data/outputs/`.
4. Call `present_files` on both. A file in `workspace/` is invisible to the user -
   it is not delivered until it is in `outputs/` and presented.
5. Report the two caveats (font substitution, Word-only fields) and stop.

If you have rendered a proof and delivered it, the job is DONE. Do not keep
auditing. The step budget is not a target to fill.

### Measured result (2026-12-10, this stack)

On the 355 KB Legal-Journey report the two commands above produced:
`/tmp/lj.html` 641 KB (4 `<img>`, 8 `<table>`, images inlined as `data:image/png`)
-> `/tmp/lj.pdf` 829 KB, **13 pages**. Use that as the sanity check: if the HTML
has the images and tables, and weasyprint exits 0 with a multi-page PDF, the
print layout is materially sound.
### The defect list is a separate, faster check

```bash
officecli view <file> issues          # all print-relevant findings
officecli view <file> issues --type format
```

Measured on that same report: 91 findings in one call (59 missing first-line
indents, 31 mixed CJK/Latin punctuation, 1 empty paragraph). Fix what matters in
one `officecli batch`, re-run `issues` once, re-render only if the fix changed
pagination.
### Rendering page images (verified working - do not write your own)

A real per-page PNG is possible without LibreOffice or a browser, because PyMuPDF
is already installed in the image venv:

```bash
officecli view <file> html -o /tmp/p.html
weasyprint /tmp/p.html /tmp/p.pdf
/app/backend/.venv/bin/python -c "import pymupdf; d=pymupdf.open('/tmp/p.pdf'); \
  [d.load_page(i).get_pixmap(dpi=110).save(f'/tmp/p{i+1}.png') for i in range(d.page_count)]"
```

That is a genuine render of the document's layout. Measured 2026-12-10 on a
355 KB report: 13 pages, 910x1287 px per page.

Verify the result rather than trusting it - count empty pages and check where
images landed:

```bash
/app/backend/.venv/bin/python -c "
import pymupdf; d=pymupdf.open('/tmp/p.pdf')
for i in range(d.page_count):
    p=d.load_page(i); t=p.get_text().strip()
    print(i+1, len(t), 'chars', len(p.get_image_info()), 'images', 'BLANK' if not t else '')"
```

### Known layout defect to check for: a blank page 1

If the document opens with an empty paragraph that carries a `<w:sectPr>` with
`<w:type w:val="nextPage"/>`, that empty section consumes page 1 and the cover
starts on page 2. Confirmed 2026-12-10 in BOTH weasyprint and LibreOffice, so it
is a real defect that Word shows too - not a renderer artifact.

Check it as step 2 of the look-at-the-pages pass above (a blank first page is
visible at a glance). To fix, remove the offending paragraph with officecli -
never by editing XML:

```bash
officecli query <file> paragraph --compact | head -3   # first paragraph empty?
officecli remove <file> <that paragraph path>          # then re-render to confirm
```

Measured on the real 355 KB Legal-Journey report: removing that single empty
paragraph took the render from 13 pages to **12** and moved the cover onto page 1.
It is a one-command fix, not a redesign - do not spend more than one call on it.

Measured: removing only that leading empty paragraph turned a 13-page render into
12 pages and moved the cover onto page 1.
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
- `officecli view`, `raw`, `get`, `query` are the inspection interface.
  Two uses are sanctioned: the verification checklist, and the print proof
  (`view issues`, `view html` -> `weasyprint`). Everything else is a loop - do
  not re-read the file to "understand" it.
- No `pip install`. The machine has egress but a run must not depend on it -
  pip retries until the stream watchdog kills the run. Everything a document
  task needs is already baked (markitdown, pandoc, weasyprint, officecli, and
  PyMuPDF in `/app/backend/.venv`).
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
