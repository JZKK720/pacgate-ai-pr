import type { ActionEvent } from "@openuidev/react-lang";
import { describe, expect, it } from "@rstest/core";

import {
  buildCardActionAdditionalKwargs,
  buildCardActionUserMessage,
  isSafeCardActionUrl,
  OPENUI_CONTINUE_CONVERSATION,
  OPENUI_OPEN_URL,
  dispatchOpenUiCardAction,
  planOpenUiCardAction,
  registerOpenUiCardActionHandler,
} from "@/core/openui/card-actions";

const event = (overrides: Partial<ActionEvent> = {}): ActionEvent =>
  ({
    type: OPENUI_CONTINUE_CONVERSATION,
    params: {},
    humanFriendlyMessage: "Summarize",
    ...overrides,
  }) as ActionEvent;

describe("planOpenUiCardAction", () => {
  it("turns a continue_conversation click into a user turn carrying the label", () => {
    const plan = planOpenUiCardAction(event());
    expect(plan).toEqual({
      kind: "send",
      message: "Summarize",
      additionalKwargs: {
        openui_action: { type: OPENUI_CONTINUE_CONVERSATION },
      },
    });
  });

  it("carries the action context in additionalKwargs and in the message text", () => {
    const plan = planOpenUiCardAction(
      event({ params: { context: { matterId: "abc" } } }),
    );
    expect(plan.kind).toBe("send");
    if (plan.kind !== "send") return;
    expect(plan.message).toBe('Summarize\n\nContext: {"matterId":"abc"}');
    expect(plan.additionalKwargs).toEqual({
      openui_action: {
        type: OPENUI_CONTINUE_CONVERSATION,
        params: { context: { matterId: "abc" } },
      },
    });
  });

  it("captures form state so the model sees the submitted values", () => {
    const plan = planOpenUiCardAction(
      event({
        formName: "reviewForm",
        formState: { reviewForm: { notes: { value: "redline" } } },
      }),
    );
    if (plan.kind !== "send") throw new Error("expected send");
    expect(plan.additionalKwargs).toEqual({
      openui_action: {
        type: OPENUI_CONTINUE_CONVERSATION,
        form_name: "reviewForm",
        form_state: { reviewForm: { notes: { value: "redline" } } },
      },
    });
  });

  it("opens http(s) urls without involving the model", () => {
    expect(
      planOpenUiCardAction(
        event({
          type: OPENUI_OPEN_URL,
          params: { url: "https://example.com/x" },
        }),
      ),
    ).toEqual({ kind: "open", url: "https://example.com/x" });
  });

  it("refuses javascript:, data: and vbscript: urls", () => {
    for (const url of [
      "javascript:alert(1)",
      "data:text/html,<b>x</b>",
      "vbscript:x",
    ]) {
      expect(
        planOpenUiCardAction(event({ type: OPENUI_OPEN_URL, params: { url } })),
      ).toEqual({ kind: "unsupported" });
    }
  });

  it("refuses protocol-relative and malformed urls", () => {
    for (const url of ["//evil.example/x", "not a url", ""]) {
      expect(
        planOpenUiCardAction(event({ type: OPENUI_OPEN_URL, params: { url } })),
      ).toEqual({ kind: "unsupported" });
    }
  });

  it("allows same-origin absolute paths", () => {
    expect(
      planOpenUiCardAction(
        event({ type: OPENUI_OPEN_URL, params: { url: "/documents/123" } }),
      ),
    ).toEqual({ kind: "open", url: "/documents/123" });
  });

  it("declines an action with no text and no context", () => {
    expect(
      planOpenUiCardAction(event({ humanFriendlyMessage: "", params: {} })),
    ).toEqual({ kind: "unsupported" });
  });
});

describe("buildCardActionUserMessage", () => {
  it("appends a string context instead of dropping it", () => {
    expect(
      buildCardActionUserMessage(
        event({
          humanFriendlyMessage: "Show details",
          params: { context: "matter 42" },
        }),
      ),
    ).toBe("Show details\n\nContext: matter 42");
  });
});

describe("buildCardActionAdditionalKwargs", () => {
  it("omits empty form state", () => {
    expect(buildCardActionAdditionalKwargs(event())).toEqual({
      openui_action: { type: OPENUI_CONTINUE_CONVERSATION },
    });
  });
});

describe("isSafeCardActionUrl", () => {
  it("accepts http(s) and root-relative paths only", () => {
    expect(isSafeCardActionUrl("https://a.b/c?d=e")).toBe(true);
    expect(isSafeCardActionUrl("http://a.b")).toBe(true);
    expect(isSafeCardActionUrl("/workspace/chats/1")).toBe(true);
    expect(isSafeCardActionUrl("//a.b/c")).toBe(false);
    expect(isSafeCardActionUrl("ftp://a.b/c")).toBe(false);
    expect(isSafeCardActionUrl("javascript:alert(1)")).toBe(false);
  });
});

describe("handler registry", () => {
  it("dispatches to the handler registered for the given key", async () => {
    const seen: string[] = [];
    const unregister = registerOpenUiCardActionHandler("chat-1", () => {
      seen.push("hit");
      return "sent";
    });
    expect(await dispatchOpenUiCardAction("chat-1", event())).toBe("sent");
    expect(seen).toEqual(["hit"]);
    unregister();
    expect(await dispatchOpenUiCardAction("chat-1", event())).toBe(
      "unavailable",
    );
  });

  it("routes sidecar clicks to the sidecar thread when both are mounted", async () => {
    const hits: string[] = [];
    const unMain = registerOpenUiCardActionHandler("main", () => {
      hits.push("main");
      return "sent";
    });
    const unSidecar = registerOpenUiCardActionHandler("sidecar", () => {
      hits.push("sidecar");
      return "sent";
    });
    await dispatchOpenUiCardAction("sidecar", event());
    await dispatchOpenUiCardAction("main", event());
    expect(hits).toEqual(["sidecar", "main"]);
    unMain();
    unSidecar();
  });

  it("refuses to guess when the key is unknown or missing", async () => {
    const un = registerOpenUiCardActionHandler("only", () => "sent");
    expect(await dispatchOpenUiCardAction("other", event())).toBe(
      "unavailable",
    );
    expect(await dispatchOpenUiCardAction(undefined, event())).toBe(
      "unavailable",
    );
    expect(await dispatchOpenUiCardAction(null, event())).toBe("unavailable");
    un();
  });
});
