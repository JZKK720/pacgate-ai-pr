/**
 * Browser-side AG-UI client. Uses `fetch` + the streaming body reader rather
 * than EventSource, because EventSource cannot send the POST body and the
 * Authorization header is supplied by the Next.js proxy route, not here.
 */

import { parseSseBuffer } from "./sse";
import type { AguiEvent, AguiRunInput } from "./types";

export interface AguiClientOptions {
  /** Defaults to /api/agui/run, the pacgate proxy route. */
  endpoint?: string;
  signal?: AbortSignal;
}

export interface AguiStreamHandlers {
  onEvent?: (event: AguiEvent) => void;
  onOpen?: () => void;
  onClose?: () => void;
  onError?: (error: Error) => void;
}

export async function streamAguiRun(
  input: AguiRunInput,
  handlers: AguiStreamHandlers = {},
  options: AguiClientOptions = {},
): Promise<void> {
  const endpoint = options.endpoint ?? "/api/agui/run";
  const response = await fetch(endpoint, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      accept: "text/event-stream",
    },
    body: JSON.stringify(input),
    signal: options.signal ?? null,
  });

  if (!response.ok || !response.body) {
    const detail = await response.text().catch(() => "");
    throw new Error(
      `AG-UI request failed (${response.status})${detail ? `: ${detail.slice(0, 300)}` : ""}`,
    );
  }

  handlers.onOpen?.();

  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";

  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      const parsed = parseSseBuffer(buffer);
      buffer = parsed.rest;
      for (const event of parsed.events) {
        handlers.onEvent?.(event);
      }
    }
    buffer += decoder.decode();
    const tail = parseSseBuffer(`${buffer}\n\n`);
    for (const event of tail.events) {
      handlers.onEvent?.(event);
    }
  } catch (error) {
    const err = error instanceof Error ? error : new Error(String(error));
    handlers.onError?.(err);
    throw err;
  } finally {
    handlers.onClose?.();
    reader.releaseLock();
  }
}
