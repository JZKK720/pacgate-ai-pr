"use client";

import { useCallback, useMemo, useState } from "react";

import { Renderer, type ActionEvent } from "@openuidev/react-lang";
import { openuiChatLibrary } from "@openuidev/react-ui";
import "@openuidev/react-ui/styles/index.css";
import { toast } from "sonner";

import { useOpenUiSurfaceKey } from "@/components/workspace/openui/surface";
import { dispatchOpenUiCardAction } from "@/core/openui/card-actions";

/**
 * Renders an OpenUI source string with the real `@openuidev` React renderer and
 * the chat library (`openuiChatLibrary`). The model emits the source inside a
 * fenced ```openui block in its reply; `markdown-content.tsx` splits those
 * fences out of the stream and mounts this component in their place. Parse
 * errors and unknown components are surfaced inline rather than swallowed, so a
 * malformed fence is visible in the transcript instead of rendering blank.
 *
 * Buttons and FollowUpItems are wired through `onAction`: the event is
 * dispatched to the stream key supplied by the nearest `OpenUiSurfaceContext`
 * (the `MessageList` that rendered this card sets it - the primary chat passes
 * its own thread id, the sidecar passes its sidecar thread id). Outside a
 * chat surface the click is refused with a toast rather than sent elsewhere.
 */
export function OpenUiView({
  source,
  isStreaming = false,
}: {
  source: string | null;
  isStreaming?: boolean;
}) {
  const [errors, setErrors] = useState<string[]>([]);
  const trimmed = source?.trim() ?? "";
  const surfaceKey = useOpenUiSurfaceKey();

  const onAction = useCallback(
    (event: ActionEvent) => {
      const result = dispatchOpenUiCardAction(surfaceKey, event);
      const resolved = Promise.resolve(result);
      void resolved.then((outcome) => {
        if (outcome === "busy") {
          toast.info("A response is still streaming; try again in a moment.");
        } else if (outcome === "unavailable") {
          toast.error("This action is not connected to a chat thread.");
        } else if (outcome === "unsupported") {
          toast.error("This card action is not supported.");
        } else if (outcome === "error") {
          toast.error("Could not send the action. Try again.");
        }
      });
    },
    [surfaceKey],
  );

  const body = useMemo(() => {
    if (!trimmed) return null;
    return (
      <Renderer
        response={trimmed}
        library={openuiChatLibrary}
        isStreaming={isStreaming}
        onAction={onAction}
        onError={(next) => {
          setErrors((current) => {
            const messages = next.map((error) => error.message);
            return messages.length === current.length &&
              messages.every((message, index) => message === current[index])
              ? current
              : messages;
          });
        }}
      />
    );
  }, [trimmed, isStreaming, onAction]);

  if (!trimmed) {
    return (
      <p className="text-muted-foreground text-sm">
        Nothing to render yet. The agent emits an <code>```openui</code> fence
        when it has a structured card to show.
      </p>
    );
  }

  return (
    <div className="openui-root space-y-2">
      {body}
      {errors.length > 0 ? (
        <ul
          role="status"
          className="rounded-md border border-amber-400/50 bg-amber-50 px-3 py-2 text-xs text-amber-900 dark:bg-amber-950/30 dark:text-amber-200"
        >
          {errors.map((message, index) => (
            <li key={index}>{message}</li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
