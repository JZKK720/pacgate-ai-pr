/**
 * In-memory reducer for an AG-UI run. Accumulates the visible state of one
 * run (messages, tool calls, agent state JSON, trace lines) from the event
 * stream. Pure: no fetch, no React, so it can be unit tested directly.
 */

import { applyStateDelta } from "./json-patch";
import type {
  AguiEvent,
  AguiMessage,
  AguiRunInput,
  AguiRunStatus,
  ToolCallRecord,
  TraceEntry,
} from "./types";

export interface AguiRunState {
  status: AguiRunStatus;
  threadId: string | null;
  runId: string | null;
  protocolVersion: string | null;
  /** Assistant text, keyed by messageId, in first-seen order. */
  messages: AguiMessage[];
  /** Convenience: the concatenated assistant text of the final message. */
  assistantText: string;
  toolCalls: ToolCallRecord[];
  /** STATE_SNAPSHOT / STATE_DELTA output. `null` until the first snapshot. */
  state: unknown;
  /** OpenUI source from the latest CUSTOM(openui) event, if any. */
  openuiSource: string | null;
  trace: TraceEntry[];
  error: string | null;
  /** Number of events processed; useful to assert progress in tests. */
  eventCount: number;
}

export function createInitialRunState(): AguiRunState {
  return {
    status: "idle",
    threadId: null,
    runId: null,
    protocolVersion: null,
    messages: [],
    assistantText: "",
    toolCalls: [],
    state: null,
    openuiSource: null,
    trace: [],
    error: null,
    eventCount: 0,
  };
}

let traceSeq = 0;
function trace(
  state: AguiRunState,
  type: string,
  label: string,
  detail?: string,
): AguiRunState {
  traceSeq += 1;
  const entry: TraceEntry = { id: `t${traceSeq}`, type, label, detail };
  return { ...state, trace: [...state.trace, entry] };
}

function upsertMessage(
  messages: AguiMessage[],
  index: number,
  message: AguiMessage,
): AguiMessage[] {
  if (index < 0) return [...messages, message];
  const next = messages.slice();
  next[index] = message;
  return next;
}

function findAssistantIndex(
  messages: AguiMessage[],
  messageId: string,
): number {
  return messages.findIndex((m) => m.id === messageId);
}

export function reduceAguiEvent(
  state: AguiRunState,
  event: AguiEvent,
): AguiRunState {
  const base: AguiRunState = { ...state, eventCount: state.eventCount + 1 };

  switch (event.type) {
    case "RUN_STARTED": {
      return trace(
        {
          ...base,
          status: "running",
          threadId: event.threadId ?? base.threadId,
          runId: event.runId ?? base.runId,
          protocolVersion: event.protocolVersion ?? base.protocolVersion,
          error: null,
        },
        "RUN_STARTED",
        "Run started",
        [event.threadId, event.runId].filter(Boolean).join(" / ") || undefined,
      );
    }

    case "RUN_FINISHED":
      return trace(
        { ...base, status: "finished" },
        "RUN_FINISHED",
        "Run finished",
      );

    case "RUN_ERROR": {
      const message = event.message ?? "The run failed without a message.";
      return trace(
        { ...base, status: "error", error: message },
        "RUN_ERROR",
        "Run error",
        message,
      );
    }

    case "STEP_STARTED":
      return trace(base, "STEP_STARTED", event.stepName ?? "step");

    case "STEP_FINISHED":
      return trace(base, "STEP_FINISHED", event.stepName ?? "step", "done");

    case "TEXT_MESSAGE_START": {
      const messageId = event.messageId;
      if (!messageId) return base;
      const exists = base.messages.some((m) => m.id === messageId);
      const messages = exists
        ? base.messages
        : [
            ...base.messages,
            { id: messageId, role: event.role ?? "assistant", content: "" },
          ];
      return trace({ ...base, messages }, "TEXT_MESSAGE_START", "Message started");
    }

    case "TEXT_MESSAGE_CONTENT": {
      const messageId = event.messageId;
      if (!messageId) return base;
      const delta = event.delta ?? "";
      const index = findAssistantIndex(base.messages, messageId);
      const current = index >= 0 ? base.messages[index]! : undefined;
      const nextMessage: AguiMessage = {
        id: messageId,
        role: current?.role ?? "assistant",
        content: (current?.content ?? "") + delta,
      };
      const messages = upsertMessage(base.messages, index, nextMessage);
      const assistantText = messages
        .filter((m) => m.role === "assistant")
        .map((m) => m.content)
        .join("");
      return { ...base, messages, assistantText };
    }

    case "TEXT_MESSAGE_END":
      return trace(base, "TEXT_MESSAGE_END", "Message complete");

    case "TOOL_CALL_START": {
      const id = event.toolCallId ?? `tool-${base.toolCalls.length + 1}`;
      const record: ToolCallRecord = {
        id,
        name: event.toolCallName ?? "tool",
        args: "",
        status: "running",
      };
      return trace(
        { ...base, toolCalls: [...base.toolCalls, record] },
        "TOOL_CALL_START",
        record.name,
      );
    }

    case "TOOL_CALL_ARGS": {
      const id = event.toolCallId;
      if (!id) return base;
      return {
        ...base,
        toolCalls: base.toolCalls.map((call) =>
          call.id === id ? { ...call, args: call.args + (event.delta ?? "") } : call,
        ),
      };
    }

    case "TOOL_CALL_END": {
      const id = event.toolCallId;
      if (!id) return base;
      return {
        ...base,
        toolCalls: base.toolCalls.map((call) =>
          call.id === id && call.status === "running"
            ? { ...call, status: "done" as const }
            : call,
        ),
      };
    }

    case "TOOL_CALL_RESULT": {
      const id = event.toolCallId;
      if (!id) return base;
      const result =
        typeof event.result === "string"
          ? event.result
          : JSON.stringify(event.result ?? null);
      return trace(
        {
          ...base,
          toolCalls: base.toolCalls.map((call) =>
            call.id === id ? { ...call, result, status: "done" } : call,
          ),
        },
        "TOOL_CALL_RESULT",
        "Tool result",
        result.slice(0, 120),
      );
    }

    case "STATE_SNAPSHOT":
      return { ...base, state: event.snapshot ?? null };

    case "STATE_DELTA": {
      try {
        return { ...base, state: applyStateDelta(base.state ?? {}, event.delta) };
      } catch (error) {
        return trace(
          { ...base },
          "STATE_DELTA",
          "State delta rejected",
          error instanceof Error ? error.message : String(error),
        );
      }
    }

    case "CUSTOM": {
      if (event.name === "openui") {
        const value = event.value as { source?: unknown } | undefined;
        const source =
          value && typeof value.source === "string" ? value.source : null;
        return trace(
          { ...base, openuiSource: source ?? base.openuiSource },
          "CUSTOM",
          "OpenUI payload",
          source ? `${source.length} chars` : "no source",
        );
      }
      return trace(base, "CUSTOM", event.name);
    }

    default:
      return trace(
        base,
        String((event as { type?: string }).type ?? "UNKNOWN"),
        "event",
      );
  }
}

export function reduceAguiEvents(
  events: readonly AguiEvent[],
  initial: AguiRunState = createInitialRunState(),
): AguiRunState {
  return events.reduce(reduceAguiEvent, initial);
}

export function buildRunInput(args: {
  threadId: string;
  runId: string;
  query: string;
  protocolVersion?: string;
}): AguiRunInput {
  return {
    threadId: args.threadId,
    runId: args.runId,
    protocolVersion: args.protocolVersion ?? "1.0",
    messages: [{ id: `user-${Date.now().toString(36)}`, role: "user", content: args.query }],
  };
}
