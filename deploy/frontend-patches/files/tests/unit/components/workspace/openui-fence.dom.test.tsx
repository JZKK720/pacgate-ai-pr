import { afterEach, describe, expect, it } from "@rstest/core";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";

import { MarkdownContent } from "@/components/workspace/messages/markdown-content";
import { OpenUiSurfaceContext } from "@/components/workspace/openui/surface";
import { registerOpenUiCardActionHandler } from "@/core/openui/card-actions";

// Verifies the wiring promised by `surface.tsx`: a card rendered inside a
// fenced ```openui block dispatches its action through the handler the
// owning surface registered, and does nothing when the surface published
// no key.
const FENCE = [
  "Here is a card:",
  "",
  "```openui",
  "root = Card([followUps])",
  "followUps = FollowUpBlock([fu1])",
  'fu1 = FollowUpItem("Tell me more")',
  "```",
].join("\n");

describe("fenced OpenUI card actions", () => {
  afterEach(() => {
    cleanup();
  });

  it("dispatches a click to the handler registered for the surrounding surface", () => {
    const seen: unknown[] = [];
    const unregister = registerOpenUiCardActionHandler(
      "thread-t-1",
      (event) => {
        seen.push(event);
        return "sent";
      },
    );

    render(
      <OpenUiSurfaceContext.Provider value="thread-t-1">
        <MarkdownContent content={FENCE} isLoading={false} />
      </OpenUiSurfaceContext.Provider>,
    );

    fireEvent.click(screen.getByText("Tell me more"));

    expect(seen).toHaveLength(1);
    const event = seen[0] as { type: string; humanFriendlyMessage?: string };
    expect(event.type).toBe("continue_conversation");
    expect(event.humanFriendlyMessage).toBe("Tell me more");

    unregister();
  });

  it("does not call any handler when the surface publishes no key", () => {
    const seen: unknown[] = [];
    registerOpenUiCardActionHandler("thread-t-2", (event) => {
      seen.push(event);
      return "sent";
    });

    render(<MarkdownContent content={FENCE} isLoading={false} />);

    fireEvent.click(screen.getByText("Tell me more"));

    expect(seen).toHaveLength(0);
  });
});
