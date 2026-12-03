"use client";

import { useMemo, useState } from "react";

import { Renderer } from "@openuidev/react-lang";
import { openuiChatLibrary } from "@openuidev/react-ui";
import "@openuidev/react-ui/styles/index.css";

/**
 * Renders an OpenUI source string with the real `@openuidev` React renderer and
 * the chat library (`openuiChatLibrary`) that `pacgate-api`'s `CUSTOM openui`
 * payload is authored against. Parse errors and unknown components are surfaced
 * inline rather than swallowed, so a malformed payload is visible in the pane
 * instead of rendering as blank space.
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

  const body = useMemo(() => {
    if (!trimmed) return null;
    return (
      <Renderer
        response={trimmed}
        library={openuiChatLibrary}
        isStreaming={isStreaming}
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
  }, [trimmed, isStreaming]);

  if (!trimmed) {
    return (
      <p className="text-muted-foreground text-sm">
        No OpenUI payload received yet. When the agent emits a CUSTOM event
        named <code>openui</code>, it will render here.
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
