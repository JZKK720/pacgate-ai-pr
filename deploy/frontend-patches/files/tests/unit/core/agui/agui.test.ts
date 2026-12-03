import { describe, expect, it } from "@rstest/core";

import { parseSseBuffer, splitSseFrames } from "@/core/agui/sse";
import { applyJsonPatch, applyStateDelta, parseJsonPointer } from "@/core/agui/json-patch";
import { evaluateOpenUi, OpenUiSyntaxError } from "@/core/agui/openui";
import {
  buildRunInput,
  createInitialRunState,
  reduceAguiEvent,
  reduceAguiEvents,
} from "@/core/agui/run";
import type { AguiEvent } from "@/core/agui/types";

describe("splitSseFrames", () => {
  it("returns complete frames and keeps the trailing partial frame", () => {
    const { frames, rest } = splitSseFrames("data: a\n\ndata: b\n\ndata: c");
    expect(frames).toEqual(["data: a", "data: b"]);
    expect(rest).toBe("data: c");
  });

  it("handles CRLF separators", () => {
    const { frames, rest } = splitSseFrames("data: a\r\n\r\ndata: b\r\n\r\n");
    expect(frames).toEqual(["data: a", "data: b"]);
    expect(rest).toBe("");
  });
});

describe("parseSseBuffer", () => {
  it("parses data lines and backfills type from the event line", () => {
    const { events, rest } = parseSseBuffer(
      'event: RUN_STARTED\ndata: {"threadId":"t","runId":"r"}\n\n',
    );
    expect(rest).toBe("");
    expect(events).toHaveLength(1);
    expect(events[0]).toMatchObject({ type: "RUN_STARTED", threadId: "t" });
  });

  it("keeps a partial final frame in rest", () => {
    const first = parseSseBuffer('data: {"type":"RUN_FINISHED"}\n\ndata: {"typ');
    expect(first.events).toHaveLength(1);
    expect(first.rest).toBe('data: {"typ');
  });

  it("throws on non-JSON data", () => {
    expect(() => parseSseBuffer("data: notjson\n\n")).toThrow(/not valid JSON/);
  });

  it("ignores comment lines and blank keep-alives", () => {
    const { events } = parseSseBuffer(
      ': ping\n\ndata: {"type":"RUN_FINISHED"}\n\n',
    );
    expect(events.map((e) => e.type)).toEqual(["RUN_FINISHED"]);
  });
});

describe("parseJsonPointer", () => {
  it("splits and unescapes segments", () => {
    expect(parseJsonPointer("/a/b/c")).toEqual(["a", "b", "c"]);
    expect(parseJsonPointer("")).toEqual([]);
    expect(parseJsonPointer("/a~1b/c~0d")).toEqual(["a/b", "c~d"]);
  });

  it("rejects a pointer that does not start with /", () => {
    expect(() => parseJsonPointer("a/b")).toThrow(/must start with/);
  });
});

describe("applyJsonPatch", () => {
  it("adds, replaces and removes object keys", () => {
    const out = applyJsonPatch({ a: 1, b: 2 }, [
      { op: "replace", path: "/a", value: 10 },
      { op: "add", path: "/c", value: "new" },
      { op: "remove", path: "/b" },
    ]);
    expect(out).toEqual({ a: 10, c: "new" });
  });

  it("appends to arrays with the '-' sentinel", () => {
    const out = applyJsonPatch({ list: [1, 2] }, [
      { op: "add", path: "/list/-", value: 3 },
    ]);
    expect(out).toEqual({ list: [1, 2, 3] });
  });

  it("does not mutate the input document", () => {
    const input = { nested: { value: 1 } };
    const out = applyJsonPatch(input, [
      { op: "replace", path: "/nested/value", value: 2 },
    ]);
    expect(input.nested.value).toBe(1);
    expect((out as typeof input).nested.value).toBe(2);
  });

  it("rejects a failing test operation", () => {
    expect(() =>
      applyJsonPatch({ a: 1 }, [{ op: "test", path: "/a", value: 2 }]),
    ).toThrow(/test failed/);
  });

  it("applyStateDelta requires an array", () => {
    expect(() => applyStateDelta({}, { op: "add" } as never)).toThrow(
      /must be a JSON Patch array/,
    );
  });
});

describe("evaluateOpenUi", () => {
  it("renders a Card with nested children", () => {
    const { root, warnings } = evaluateOpenUi(
      [
        'root = Card("Matter ABC", [',
        '  Badge("Open", tone="success"),',
        '  Text("Body text"),',
        "])",
      ].join("\n"),
    );
    expect(warnings).toEqual([]);
    expect(root.name).toBe("Card");
    expect(root.title).toBe("Matter ABC");
    expect(root.children.map((child) => child.name)).toEqual(["Badge", "Text"]);
  });

  it("resolves references to earlier bindings", () => {
    const { root } = evaluateOpenUi(
      'row = Badge("Hi", tone="info")\nroot = Card("T", [row])',
    );
    expect(root.children[0]?.name).toBe("Badge");
  });

  it("throws OpenUiSyntaxError when no root binding exists", () => {
    expect(() => evaluateOpenUi('other = Text("hi")')).toThrow(
      OpenUiSyntaxError,
    );
  });

  it("throws on a cyclic reference", () => {
    expect(() => evaluateOpenUi("a = a\nroot = a")).toThrow(/cyclic reference/);
  });

  it("surfaces unknown components as nodes instead of throwing", () => {
    const { root } = evaluateOpenUi('root = NotARealThing("x")');
    expect(root.name).toBe("NotARealThing");
  });
});

describe("reduceAguiEvent", () => {
  const base = createInitialRunState();

  it("accumulates assistant text across TEXT_MESSAGE_CONTENT deltas", () => {
    const events: AguiEvent[] = [
      { type: "RUN_STARTED", threadId: "t1", runId: "r1" },
      { type: "TEXT_MESSAGE_START", messageId: "m1", role: "assistant" },
      { type: "TEXT_MESSAGE_CONTENT", messageId: "m1", delta: "Hel" },
      { type: "TEXT_MESSAGE_CONTENT", messageId: "m1", delta: "lo" },
      { type: "TEXT_MESSAGE_END", messageId: "m1" },
      { type: "RUN_FINISHED" },
    ];
    const state = reduceAguiEvents(events, base);
    expect(state.status).toBe("finished");
    expect(state.threadId).toBe("t1");
    expect(state.assistantText).toBe("Hello");
    expect(state.eventCount).toBe(events.length);
  });

  it("applies STATE_DELTA against the running snapshot", () => {
    const state = reduceAguiEvents(
      [
        { type: "STATE_SNAPSHOT", snapshot: { items: [] } },
        {
          type: "STATE_DELTA",
          delta: [{ op: "add", path: "/items/-", value: "a" }],
        },
      ],
      base,
    );
    expect(state.state).toEqual({ items: ["a"] });
  });

  it("keeps the run alive and records an error when a delta is invalid", () => {
    const state = reduceAguiEvent(
      { ...base, state: { items: [] } },
      {
        type: "STATE_DELTA",
        delta: [{ op: "add", path: "/items/9", value: "x" }],
      } as never,
    );
    expect(state.state).toEqual({ items: [] });
    expect(state.trace.at(-1)?.type).toBe("STATE_DELTA");
  });

  it("marks a tool call done when TOOL_CALL_END arrives", () => {
    const state = reduceAguiEvents(
      [
        { type: "TOOL_CALL_START", toolCallId: "c1", toolCallName: "kb_search" },
        { type: "TOOL_CALL_END", toolCallId: "c1" },
      ],
      base,
    );
    expect(state.toolCalls).toHaveLength(1);
    expect(state.toolCalls[0]).toMatchObject({ id: "c1", name: "kb_search", status: "done" });
  });

  it("captures the OpenUI source from CUSTOM events", () => {
    const state = reduceAguiEvent(base, {
      type: "CUSTOM",
      name: "openui",
      value: { source: 'root = Text("hi")' },
    } as never);
    expect(state.openuiSource).toBe('root = Text("hi")');
  });

  it("records a RUN_ERROR message", () => {
    const state = reduceAguiEvent(base, {
      type: "RUN_ERROR",
      message: "boom",
    });
    expect(state.status).toBe("error");
    expect(state.error).toBe("boom");
  });
});

describe("buildRunInput", () => {
  it("builds a single-message run payload", () => {
    const input = buildRunInput({ threadId: "t", runId: "r", query: "hello" });
    expect(input.threadId).toBe("t");
    expect(input.runId).toBe("r");
    expect(input.messages).toHaveLength(1);
    expect(input.messages[0]).toMatchObject({ role: "user", content: "hello" });
  });
});
