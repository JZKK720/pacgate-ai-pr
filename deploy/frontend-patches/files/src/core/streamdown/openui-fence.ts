/**
 * Splits markdown into plain-markdown and OpenUI-fence segments.
 *
 * ` ```openui ` fences in assistant messages are not markdown to render — they
 * are the OpenUI program the renderer should execute. Streamdown would show
 * them as a code block, so the markdown component parses them out first and
 * hands each segment to the right renderer. Unclosed fences (common mid-stream)
 * are treated as OpenUI segments that run to the end of the input.
 */

const OPENUI_FENCE_OPEN = /^ {0,3}`{3,}openui(?:[^\S\n][^\n]*)?\r?\n/gm;

export interface OpenUiSegment {
  type: "openui";
  source: string;
  /** True while the fence has not been closed yet (streaming). */
  incomplete: boolean;
}

export interface MarkdownSegment {
  type: "markdown";
  source: string;
}

export type ContentSegment = MarkdownSegment | OpenUiSegment;

export function splitOpenUiFences(markdown: string): ContentSegment[] {
  const segments: ContentSegment[] = [];
  let cursor = 0;

  for (const match of markdown.matchAll(OPENUI_FENCE_OPEN)) {
    const start = match.index ?? 0;
    const fenceStart = match[0].length + start;

    if (start > cursor) {
      segments.push({ type: "markdown", source: markdown.slice(cursor, start) });
    }

    const rest = markdown.slice(fenceStart);
    const close = /^( {0,3})`{3,}\s*$/m.exec(rest);
    const source = close ? rest.slice(0, close.index) : rest;
    segments.push({ type: "openui", source: source.trim(), incomplete: !close });

    cursor = close ? fenceStart + close.index + close[0].length : markdown.length;
  }

  if (cursor < markdown.length) {
    segments.push({ type: "markdown", source: markdown.slice(cursor) });
  }

  return segments;
}

export function hasOpenUiFence(markdown: string): boolean {
  OPENUI_FENCE_OPEN.lastIndex = 0;
  return OPENUI_FENCE_OPEN.test(markdown);
}
