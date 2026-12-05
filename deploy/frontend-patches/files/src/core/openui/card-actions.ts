/**
 * Card actions for ```openui fences in assistant messages.
 *
 * The `openuiChatLibrary` renders Button / IconButton / FollowUpItem clicks as
 * an `onAction` event on `Renderer`. The chat page is not an OpenUI
 * `OpenUIChat` host, so without this module those buttons did nothing. This
 * module decides what a click means and routes it to the owning thread:
 *
 *   1. `planOpenUiCardAction` is the pure decision (unit-tested).
 *   2. `useThreadStream` registers a handler per mounted stream, keyed by the
 *      view thread id the chat surface uses, and `MessageList` publishes that
 *      key through `OpenUiSurfaceContext`. `OpenUiView` reads the key, so a
 *      click in the sidecar targets the sidecar thread and a click in the
 *      main chat targets the main thread. Both are mounted at once.
 *
 * `open_url` never reaches the model: it navigates the browser. Every other
 * action becomes a real user turn carrying the clicked label (the honest
 * record of what the user did) plus `additional_kwargs.openui_action` with the
 * form state, so the agent can see the values without re-asking.
 */

import type { ActionEvent } from "@openuidev/react-lang";

/**
 * `open_url` / `continue_conversation` are the `BuiltinActionType` values from
 * `@openuidev/react-lang`. Re-declared here so this module stays importable
 * from plain unit tests without evaluating the renderer; the literals are
 * covered by card-actions.test.ts.
 */
export const OPENUI_OPEN_URL = "open_url";
export const OPENUI_CONTINUE_CONVERSATION = "continue_conversation";

export type OpenUiCardActionResult =
  | "sent"
  | "opened"
  | "busy"
  | "unsupported"
  | "unavailable"
  | "error";

export type OpenUiCardActionHandler = (
  event: ActionEvent,
) => OpenUiCardActionResult | Promise<OpenUiCardActionResult>;

const handlers = new Map<string, OpenUiCardActionHandler>();

/**
 * Register `handler` for `threadKey` (the view thread id the chat surface
 * uses, stable across the whole conversation). Returns an unregister
 * function; re-registering the same key replaces the previous handler.
 */
export function registerOpenUiCardActionHandler(
  threadKey: string,
  handler: OpenUiCardActionHandler,
): () => void {
  handlers.set(threadKey, handler);
  return () => {
    if (handlers.get(threadKey) === handler) handlers.delete(threadKey);
  };
}

/**
 * Invoke the handler registered for `key`. Strict: an unknown or missing key is
 * "unavailable" rather than a guess at whichever stream happens to be mounted -
 * with the sidecar open there are two legitimate targets, and the renderer
 * must say which one it means.
 */
export function dispatchOpenUiCardAction(
  key: string | null | undefined,
  event: ActionEvent,
): Promise<OpenUiCardActionResult> | OpenUiCardActionResult {
  if (!key) return "unavailable";
  const handler = handlers.get(key);
  if (!handler) return "unavailable";
  return handler(event);
}

/** The user turn text for a card click. Empty when there is nothing to send. */
export function buildCardActionUserMessage(event: ActionEvent): string {
  const label = (event.humanFriendlyMessage ?? "").trim();
  const context = event.params?.["context"];
  const details =
    typeof context === "string"
      ? context.trim()
      : context != null
        ? JSON.stringify(context)
        : "";
  if (!label) return details;
  return details ? `${label}\n\nContext: ${details}` : label;
}

/** `additional_kwargs` for the synthetic turn; the server sees the raw click. */
export function buildCardActionAdditionalKwargs(
  event: ActionEvent,
): Record<string, unknown> {
  const action: Record<string, unknown> = { type: event.type };
  if (event.params && Object.keys(event.params).length > 0) {
    action.params = event.params;
  }
  if (event.formName) action.form_name = event.formName;
  if (event.formState && Object.keys(event.formState).length > 0) {
    action.form_state = event.formState;
  }
  return { openui_action: action };
}

/**
 * Only http(s) and same-site absolute paths are navigable. A card is model
 * output, so `javascript:`, `data:` and protocol-relative URLs must never
 * reach `window.open`.
 */
export function isSafeCardActionUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed) return false;
  if (trimmed.startsWith("/")) return !trimmed.startsWith("//");
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === "https:" || parsed.protocol === "http:";
  } catch {
    return false;
  }
}

export type CardActionPlan =
  | { kind: "send"; message: string; additionalKwargs: Record<string, unknown> }
  | { kind: "open"; url: string }
  | { kind: "unsupported" };

export function planOpenUiCardAction(event: ActionEvent): CardActionPlan {
  if (event.type === OPENUI_OPEN_URL) {
    const url = event.params?.["url"];
    return typeof url === "string" && isSafeCardActionUrl(url)
      ? { kind: "open", url: url.trim() }
      : { kind: "unsupported" };
  }
  // Everything else is conversational: the library's own default for a button
  // with no recognised step is ContinueConversation, and the chat library
  // declares no custom actions, so a bare click means "ask the assistant".
  const message = buildCardActionUserMessage(event);
  if (!message) return { kind: "unsupported" };
  return {
    kind: "send",
    message,
    additionalKwargs: buildCardActionAdditionalKwargs(event),
  };
}
