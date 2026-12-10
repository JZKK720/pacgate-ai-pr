---
name: deliverable-docx
description: Build a branded Word/PowerPoint/Excel deliverable with officecli using the measured recipe for this stack - markdown body, batch for styles/header/footer/section, figures as inline PNG pictures, validate once, render a proof, deliver. Use whenever the user asks for a .docx/.xlsx/.pptx, a branded report, a legal opinion, a client letter, a cover memo, a bilingual document, or any file to hand to someone outside the conversation.
---

<!-- Pacgate 2026-12-09: written after a run burned 3 x 2000 tool calls and
     shipped an empty document. The failure was never a missing capability;
     it was probing `officecli help` instead of executing a known-good recipe.
     This skill IS the recipe. Follow it in order.
     Pacgate 2026-12-10: three more measured defects folded in -
       (a) `diagram` emits floating wrapNone shapes that overlap the body;
           figures are inline PNG pictures now,
       (b) delivery happened before the last edit, so the user got a stale
           file; delivery is now an atomic copy+hash+present block, last,
       (c) HTML deliverables hid 74 blocks at opacity:0 behind JS, so print/PDF
           came out blank; HTML now has its own section with print rules. -->

# Deliverable documents (docx / xlsx / pptx, plus HTML)

Three failure modes this skill exists to prevent:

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
   `query paragraph --compact` showing the body text, **`query picture
   --compact` listing every figure**, plus `header`/`footer`.
3. **The stale delivery.** `cp` to `outputs/` and then another edit, then the
   step limit - the user keeps the old bytes. Deliver last, atomically, and
   re-deliver if you touch the file again.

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

   `create` already emits `/section[1]`. **`set` that section's geometry -
   never `add` a second one.** Measured 2026-12-10 on 1.0.164: `add` section on a
   fresh file yields `section: 2 of N`, and that extra body-level section renders
   as a `nextPage` break, so **page 1 comes out blank** and all content starts on
   page 2. That is the same blank-page-1 defect documented below, arriving from
   the recipe itself rather than from a stray paragraph.

   So the first batch is `set /section[1]`, then `markdown`:

   ```json
   [{"command":"set","path":"/section[1]","props":{"pageWidth":"21cm","pageHeight":"29.7cm","marginTop":"2.2cm","marginBottom":"2.2cm","marginLeft":"2.2cm","marginRight":"2.2cm"}},
    {"command":"add","parent":"/","type":"markdown","props":{"src":"/mnt/user-data/workspace/<name>.md"}}]
   ```

   Call it: `officecli batch /mnt/user-data/workspace/<name>.docx --input /mnt/user-data/workspace/build-1.json`

   Measured: `set`-then-markdown succeeds and leaves exactly `section: 1`. Check
   it with `officecli query <file> section --compact` - a count of 2 means you
   added a section and page 1 is blank.

   Measured on officecli 1.0.164: `set`-then-markdown succeeds and yields the
   configured section plus the expanded body paragraphs. Keep this order
   exactly - the page geometry is settled before content is laid out. A4 here;
   use `pageWidth="21.6cm" pageHeight="27.9cm"` for US Letter.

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

4. **Figures - use `picture` with a PNG. Do NOT use `diagram`.**

   > **Measured 2026-12-10, this is a hard stop.** `officecli diagram` at
   > 1.0.164 emits a **floating** `wp:anchor` with `wrapNone` for every figure,
   > and every figure in a run lands at the *same* `posOffset 493902`. Measured
   > on the 355 KB Legal-Journey report: 5 `<w:drawing>` groups, **0** `word/media`
   > entries, **0** `a:blip`, all `wrapNone`. The result is shapes overprinting
   > the body text and spilling across page boundaries (page 2 and page 4 were
   > unreadable). `officecli view <f> issues` reported 81 findings and **none**
   > of them was the overlap - do not expect it to catch this.
   >
   > `diagram render=image` would fix the layout only by rasterising, and it
   > needs a headless browser: `view screenshot` fails with *"No headless
   > browser available"*. There is no browser, no soffice, no libreoffice.
   >
   > So: **figures are PNG pictures, inserted inline.** An inline picture is
   > `wp:inline`, flows with the text, cannot overlap, and carries a real
   > `media/imageN.png` inside the docx.

   Use `picture`. It must target an **existing paragraph**, so make the target
   paragraph first, then insert:

   ```json
   [{"command":"add","parent":"/","type":"paragraph","props":{"text":"","size":10.5}}]
   ```

   Read its `paraId` from `officecli query <file> paragraph --compact`. **The
   last line of that output is a `total: N of M elements` summary, not a
   paragraph** - take the last line that starts with `/body/`, e.g.:

   ```bash
   P=$(officecli query "$F" paragraph --compact | grep '^/body/' | tail -1 | cut -f1)
   ```

   (Measured failure: `| tail -1 | cut -f1` yields `total:` and every figure
   add fails with `1 failed ... atomic: no changes were applied`.)

   Then:

   ```json
   [{"command":"add","parent":"/body/p[@paraId=00100000]","type":"picture","props":{"src":"/mnt/user-data/workspace/fig1.png","width":"15cm","alt":"Figure 1: route overview"}}]
   ```

   Verified 2026-12-10: this produces `<wp:inline>`, a real `media/image.png`,
   1 image on the rendered page, and it pushes the following text down instead
   of over it. Follow it with a centred italic `paragraph` for the caption.

   **Better: target the heading you want the figure to precede.** Appending an
   empty paragraph puts the figure after all the body text, so a "Figure 1"
   caption ends up below the conclusion. Instead resolve the heading's own
   `paraId` and attach there - the picture is placed in that paragraph's run
   list and the figure lands in the right place with no empty-paragraph spacer:

   ```bash
   F=/mnt/user-data/workspace/<name>.docx
   P=$(officecli query "$F" paragraph --compact | grep '^/body/' | grep '三、结论' | cut -f1)
   ```

   ```json
   [{"command":"add","parent":"PARA","type":"picture","props":{"src":".../fig1.png","width":"15cm","alt":"图 1 ..."}},
    {"command":"add","parent":"/","type":"paragraph","props":{"text":"图 1　标题","size":9,"italic":true,"align":"center","spaceAfter":10}}]
   ```

   Verified end-to-end 2026-12-10: rendered 1 page, 1 image, 260 chars, zero
   overlap, caption attached to the figure, `section: 1`, no blank page.

   **Where the PNG comes from.** Do not write a drawing library. Use PIL, which
   is already in the venv, only when the figure genuinely is not a graph. A
   worked example that renders clean CJK flow diagrams on this exact stack is
   `fig1.py` + `flowlib.py` under
   `users/<uid>/threads/2fd5e02f-.../user-data/workspace/` - copy its font
   lookup (`/usr/share/fonts/opentype/noto/NotoSansCJK-*.ttc`) rather than
   hunting for fonts. `matplotlib`, `cairosvg` and `graphviz` are **not**
   installed and `pip install` is off-limits.

   **Check every figure landed before you render:**
   ```bash
   officecli query <file> picture --compact
   ```
   It must list one entry per figure. If it says `total: 0`, the figures are not
   in the document yet - fix that before styling, not after.

5. **TOC** (only when the document is long enough to need one):

   ```json
   {"command":"add","parent":"/","type":"toc","props":{"levels":"1-2","title":"目录","pageNumbers":true}}
   ```

   Word rebuilds the field on open, so a freshly built file shows an empty TOC
   until opened in Word. That is expected, not a defect - say so when you
   deliver. Do not try to pre-render it.


## Asking "how does it look when printed?" - do this, it works

A print proof IS available on this stack, in two commands:

```bash
officecli view <file> html -o /tmp/<name>.html    # self-contained HTML (images inlined)
weasyprint /tmp/<name>.html /tmp/<name>.pdf       # -> real paginated PDF
```

**Read this before you trust the proof.** Measured 2026-12-10: `officecli view
html` re-flows the document into its own simple HTML. It does **not** preserve
Word's pagination, and WeasyPrint is a deliberately small CSS engine. It drops
`var()`, `display:grid`, `clamp()`, `box-shadow`, `text-shadow`,
`background-clip`, `backdrop-filter` and inline `<svg>` styling - one render
logged ~45 `WARNING: Ignored ...` lines. So:

- **What the proof IS good for:** "is every figure actually in the file and does
  it render", "are the tables there", "is any page visually blank", "did the cover
  land on page 1", "is the CJK text glyphs or boxes".
- **What it is NOT good for:** claiming page-for-page layout parity with Word.
  Never say "this is exactly how it prints".

So check the picture count in the DOCX itself, which is the ground truth:

```bash
officecli query <file> picture --compact   # one line per figure, or the figures are missing
```

If `picture` reports fewer figures than your document has, the figures are
**not in the file** - stop and insert them before rendering anything.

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
3. **DELIVER - copy and present in ONE step, and do it LAST.** Never copy to
   `outputs/` and then keep editing. Measured 2026-12-10: a run copied the HTML
   at 10:54:09, edited it again at 10:59:02, and the delivered file was the
   10:54 copy with the fix missing - then the step limit killed the run. The
   user received a stale file. There is no second chance to notice.
4. Report the two caveats (font substitution, Word-only fields) and stop.

The delivery command, run only when the files are final - it stages to a
temporary name and renames, so you cannot leave a half-written file behind:

```bash
OUT=/mnt/user-data/outputs
W=/mnt/user-data/workspace
mkdir -p "$OUT"
cp "$W/<name>.docx" "$OUT/.<name>.docx.tmp" && mv -f "$OUT/.<name>.docx.tmp" "$OUT/<name>.docx"
cp "$W/<name>.pdf"  "$OUT/.<name>.pdf.tmp"  && mv -f "$OUT/.<name>.pdf.tmp"  "$OUT/<name>.pdf"
ls -la "$OUT/<name>.docx" "$OUT/<name>.pdf"
md5sum "$W/<name>.docx" "$OUT/<name>.docx"   # the two hashes MUST match
```

Then call `present_files` on both paths. A file in `workspace/` is invisible to
the user - it is not delivered until it is in `outputs/` and presented.

If you edit the document **after** delivering, you must re-run the delivery
commands and `present_files` again. `present_files` does not track the file; it
takes the bytes that were there when it ran.

If you have rendered a proof and delivered it, the job is DONE. Do not keep
auditing. The step budget is not a target to fill.

### Measured result (2026-12-10, this stack)

On the 355 KB Legal-Journey report the two commands above produced
`/tmp/lj.html` 641 KB (4 `<img>`, 8 `<table>`, images inlined as
`data:image/png`) -> `/tmp/lj.pdf` 829 KB, **13 pages**. Use that as the sanity
check: if the HTML has the images and tables, and weasyprint exits 0 with a
multi-page PDF, the print layout is materially sound.

**The 1.0.164 renderer can silently emit figures that are not pictures.** A run
that used `diagram` produced a docx whose page 2 and page 4 were unreadable
(overlapping shapes). The proof above rendered it happily - `weasyprint` exit 0,
8 pages - because the overlap is inside the Office geometry, which
`view html` throws away. That is the case the two commands above cannot catch.
`officecli query <file> picture --compact` is what catches it.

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

Two different causes, same symptom. Check `officecli query <file> section
--compact` FIRST - it is one call and it names the cause.

**(a) You have two sections. This is the common one, and Step 2 causes it.**
`officecli create` already emits `/section[1]`; adding another with `add
section` leaves `section: 2`, and that extra body-level section is itself a
`nextPage` break, so page 1 is blank and everything starts on page 2. Measured
2026-12-10 on a fresh file: `create` -> `section: 1 of 0`; then `add section` ->
`section: 2 of 1`. Use `set /section[1]` instead (Step 2). Fix on an existing
file by removing the extra section, not by editing XML.

**(b) A leading empty paragraph carrying `<w:sectPr><w:type w:val="nextPage"/>`.**
That empty section consumes page 1 the same way. Confirmed 2026-12-10 in BOTH
weasyprint and LibreOffice, so it is a real defect Word shows too - not a
renderer artifact.

Check it as step 2 of the look-at-the-pages pass above (a blank first page is
visible at a glance). To fix (b), remove the offending paragraph with officecli -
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
officecli query <file> section --compact    # MUST be exactly 1 section
officecli query <file> paragraph --compact | head -20
officecli query <file> picture --compact    # MUST list every figure
officecli query <file> header --compact
officecli query <file> footer --compact
```

`query` must show your actual body text, not `(empty)`. If the body is empty,
the markdown import failed - read its stderr, fix the markdown, rebuild. Do not
start "inspecting" with `view`, `get`, or raw XML.

`section` must report one section. Two means page 1 is blank - see the
blank-page-1 note above.

Then run the delivery block above (copy + hash check + `present_files`).

## If the deliverable is HTML instead of Word

Sometimes the ask is a standalone `.html` page (a report you can read in a
browser, an animated walkthrough). That is a legitimate deliverable and it needs
a *different* discipline, because an HTML deliverable has two renderers and
they disagree:

> **Measured 2026-12-10.** A delivered 57 KB animated HTML report used
> `.reveal{opacity:0}` on **74** elements and added `.in` from an
> `IntersectionObserver`. Printed or opened without JavaScript, every one of
> those blocks is invisible: the PDF had 20 pages and page 2 rendered **blank**
> while `get_text()` still extracted 366 characters from it. There was no
> `@media print` block and no `<noscript>` fallback. The user's report was
> "generation of HTML still breaks and is stale" - the page looked empty.

Non-negotiable rules for an HTML deliverable:

1. **Never hide content behind JS to reveal it.** If you want a scroll animation,
   animate *from* a visible state (transform/opacity that resolves without JS),
   not from `opacity:0`. Anything at `opacity:0` is invisible in print, in a PDF,
   in a preview thumbnail, and in every link-preview crawler.
2. **A PDF/print path must be part of the design.** The PDF proof
   (`weasyprint <file>.html <file>.pdf`) is also how a client will print it. Add:

   ```css
   @media print{
     .reveal{opacity:1!important;transform:none!important}
     .page-break{break-before:page}
     nav,.no-print{display:none!important}
   }
   ```

   and, for the JS-less case, a `<noscript><style>.reveal{opacity:1;transform:none}</style></noscript>`.
3. **WeasyPrint is not Chrome.** Measured: it drops `var()`, `display:grid`,
   `clamp()`, `box-shadow`, `text-shadow`, `background-clip`,
   `backdrop-filter` and inline `<svg>` styling; a single render logged ~45
   `WARNING: Ignored ...` lines. So **do not use CSS custom properties for
   anything structural** - write literal colours - and do not build the page
   layout on `display:grid`. Use `flex`/block/`table` and literal values, or
   accept that the printed version collapses to a single column.
4. **Verify by looking, on the PDF, not on the source.** Render to PDF, rasterise
   the pages, and `view_image` them:

   ```bash
   weasyprint <file>.html /tmp/p.pdf 2>&1 | grep -iv "warning" ; echo "exit=$?"
   /app/backend/.venv/bin/python -c "
   import pymupdf; d=pymupdf.open('/tmp/p.pdf')
   for i in range(d.page_count): d.load_page(i).get_pixmap(dpi=90).save('/tmp/pg%02d.png'%(i+1))
   print('pages', d.page_count)"
   ```

   A blank-looking page whose `get_text()` is non-empty is the signature of
   `opacity:0` content - that is exactly how this defect presents.
5. **Deliver the HTML *and* the PDF.** The HTML is the interactive artifact; the
   PDF is the one that cannot break. Ship both in one `cp` + `present_files`,
   using the same atomic delivery block as Word files.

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
- Total budget for a branded DOCX with figures and a TOC: aim for ~15-25 tool
  calls for the build itself. If you are past 40 and have no valid file, stop and
  say what is blocking you. (Earlier versions said "~15 tool calls" for the whole
  job - that is wrong, and it made runs thrash trying to hit an impossible number.
  A real document build is a few dozen calls; the danger is not the count, it is
  spending them on measurement instead of assembly.)
- **Never write your own inspection tooling.** Do not create `audit.py`,
  `printaudit*.py`, `aspect*.py`, `imgsz*.py` or any script that parses the
  OOXML to answer a question `officecli` already answers. `officecli query`,
  `officecli view issues` and `officecli raw` ARE the inspection interface.
  Measured 2026-12-09/10: twelve hand-written audit scripts across two runs is
  exactly what consumed the step budget. If a question cannot be answered with
  an `officecli` subcommand, say so and move on.
- **Deliver the file you already have before you audit it again.** Measured
  2026-12-10 (thread 46be0b39): the PDF was complete in the workspace at 22:55
  and the DOCX at 22:56, and the run then spent every remaining step on
  `inspect_sect.py`, `qa_layout.py`, `qa_images.py`, `inspect_docx2.py`,
  `inspect_docx3.py`, `inspect_order.py` and died without delivering. A finished
  file in `workspace/` is worth nothing to the user. If you have a valid file and
  any doubt about the remaining budget, `cp` it to `outputs/` and call
  `present_files` FIRST, then keep polishing - re-delivering later costs one
  `cp`. The worker now ships a stable file automatically when a run dies, but do
  not rely on it: it only fires on a crashed run, and it will not pick your
  preferred file for you.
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
- **`diagram` produces floating, overlapping figures. Do not use it** (see
  Step 4). `diagram` at 1.0.164 emits `wp:anchor wrapNone` for every figure at
  the same `posOffset`, with no `word/media` and no `a:blip`. `render=image`
  would need a headless browser; `view screenshot` fails with *"No headless
  browser available"* and none is installed. Use `picture` with a PNG.
- CJK text needs `font.ea` set on the style (Step 3) or it renders as boxes.
- `picture` needs the paragraph to already exist; it cannot create one.
- There is **no `unzip`, `zip`, `curl`, `soffice`, `libreoffice`, `mmdc`,
  `rsvg-convert` or browser** on this stack, and no `matplotlib`, `cairosvg` or
  `graphviz` in the venv. Any command built on them fails with exit 127 or
  `ModuleNotFoundError` - which is how a run burned steps on dead-end probes.
  Use `officecli` and the venv's `pymupdf` / `PIL` and nothing else.
- **`python3` and `/app/backend/.venv/bin/python` are different interpreters.**
  `pymupdf` and `PIL` are installed **only** in the venv. `python3 -c "import
  pymupdf"` raises `ModuleNotFoundError`. Always call
  `/app/backend/.venv/bin/python` for anything that opens a PDF or draws an
  image.

## When NOT to use this skill

- Editing a document the client supplied: open it with `officecli`, edit the
  specific elements, `validate`, deliver. Do not rebuild it from markdown.
- A spreadsheet or slide deck with real data: same recipe (markdown-ish layout
  is not supported there; use `add` per element), but the probe budget is the
  same - one `help` per element, then build.
- A Word file the user just wants summarized: read it with `markitdown`, no
  officecli at all.
