"use client";

import { createContext, useContext } from "react";

/**
 * Identifies which chat surface a subtree belongs to. `OpenUiView` reads this
 * to route card actions to the matching `useThreadStream` registration: the
 * main workspace and the sidecar each mount their own stream, so a card
 * rendered inside the sidecar must not send its action into the main chat.
 *
 * The value is the view thread id the owning surface passes to `useThreadStream`
 * (`threadId` for the main chat, `sidecar.sidecarThreadId` for the sidecar), or
 * `null` when a card renders outside any surface (then clicks are refused
 * rather than guessed).
 */
export const OpenUiSurfaceContext = createContext<string | null>(null);

export function useOpenUiSurfaceKey() {
  return useContext(OpenUiSurfaceContext);
}
