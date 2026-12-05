import { expect, test } from "@playwright/test";

import {
  handleRunStream,
  mockLangGraphAPI,
  MOCK_THREAD_ID,
} from "./utils/mock-api";

// The model replies with a fenced ```openui block; the renderer turns it into
// an interactive card. Clicking the card's action button must produce a new
// user turn in the same thread whose `additional_kwargs.openui_action` carries
// the clicked action - proving the dispatch path works end to end, not just in
// the DOM unit test.
const CARD_REPLY = [
  "Here is a card:",
  "",
  "```openui",
  "root = Card([followUps])",
  "followUps = FollowUpBlock([fu1])",
  'fu1 = FollowUpItem("Tell me more")',
  "```",
].join("\n");

function textFromMessageContent(content: unknown) {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .map((part) =>
      typeof part === "object" &&
      part !== null &&
      "text" in part &&
      typeof part.text === "string"
        ? part.text
        : "",
    )
    .join("");
}

test.describe("OpenUI fenced card actions", () => {
  test("clicking a card button sends a user turn carrying openui_action", async ({
    page,
  }) => {
    mockLangGraphAPI(page, {
      threads: [
        {
          thread_id: MOCK_THREAD_ID,
          title: "Card thread",
          messages: [
            {
              type: "human",
              id: "human-card-e2e",
              content: "Show me the follow-ups",
            },
            {
              type: "ai",
              id: "ai-card-e2e",
              content: CARD_REPLY,
            },
          ],
        },
      ],
      runStreamHandler: async (route) => {
        await handleRunStream(route, {}, undefined, {
          responseMessage: {
            type: "ai",
            id: "ai-followup-e2e",
            content: "Sure, here is more.",
          },
        });
      },
    });

    await page.goto(`/workspace/chats/${MOCK_THREAD_ID}`);

    const cardButton = page.getByRole("button", { name: "Tell me more" });
    await expect(cardButton).toBeVisible({ timeout: 15_000 });

    const runRequest = page.waitForRequest(
      (r) => r.method() === "POST" && r.url().includes("/runs/stream"),
    );
    await cardButton.click();
    const request = await runRequest;
    const body = request.postDataJSON() as {
      input?: {
        messages?: {
          content?: unknown;
          additional_kwargs?: Record<string, unknown>;
        }[];
      };
    };
    const last = body.input?.messages?.at(-1);

    expect(new URL(request.url()).pathname).toContain(
      `/threads/${MOCK_THREAD_ID}/runs/stream`,
    );
    expect(textFromMessageContent(last?.content)).toBe("Tell me more");
    expect(last?.additional_kwargs?.openui_action).toEqual({
      type: "continue_conversation",
    });
  });
});
