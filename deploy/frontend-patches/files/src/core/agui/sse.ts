/**
 * Incremental parser for the AG-UI SSE wire format.
 *
 * pacgate-api emits one `data: <json>` frame per event, with an `event:`
 * line carrying the same type. Frames are separated by a blank line. This
 * parser is transport-agnostic: feed it raw text chunks from a `fetch`
 * stream (or the incremental decoder for SSE) and it yields parsed events.
 */

import type { AguiEvent } from "./types";

export interface SseParseResult {
  events: AguiEvent[];
  /** Bytes of `buffer` that remain unparsed (an incomplete frame). */
  rest: string;
}

/** Split a raw SSE buffer into complete frames, returning the remainder. */
export function splitSseFrames(buffer: string): { frames: string[]; rest: string } {
  const frames: string[] = [];
  let rest = buffer;
  for (;;) {
    const match = /\r?\n\r?\n/.exec(rest);
    if (!match) break;
    frames.push(rest.slice(0, match.index));
    rest = rest.slice(match.index + match[0].length);
  }
  return { frames, rest };
}

/** Parse one SSE frame into a JSON payload, or null when the frame carries no data. */
export function parseSseFrame(frame: string): Record<string, unknown> | null {
  const dataLines: string[] = [];
  let event = "";
  for (const rawLine of frame.split(/\r?\n/)) {
    if (rawLine.length === 0) continue;
    if (rawLine.startsWith(":")) continue; // comment / keep-alive
    const colon = rawLine.indexOf(":");
    const field = colon === -1 ? rawLine : rawLine.slice(0, colon);
    const value =
      colon === -1 ? "" : rawLine.slice(colon + 1).replace(/^ /, "");
    if (field === "data") {
      dataLines.push(value);
    } else if (field === "event") {
      event = value;
    }
  }
  if (dataLines.length === 0) return null;
  const raw = dataLines.join("\n");
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error(`AG-UI frame is not valid JSON: ${raw.slice(0, 200)}`);
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new Error("AG-UI frame data must be a JSON object");
  }
  const record = parsed as Record<string, unknown>;
  if (typeof record.type !== "string" && event) {
    record.type = event;
  }
  return record;
}

/** Parse as many complete frames as the buffer holds. */
export function parseSseBuffer(buffer: string): SseParseResult {
  const { frames, rest } = splitSseFrames(buffer);
  const events: AguiEvent[] = [];
  for (const frame of frames) {
    const parsed = parseSseFrame(frame);
    if (parsed) events.push(parsed as unknown as AguiEvent);
  }
  return { events, rest };
}
