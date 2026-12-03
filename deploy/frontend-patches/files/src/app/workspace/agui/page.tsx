"use client";

import { Loader2, Play, Square } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Separator } from "@/components/ui/separator";
import { Textarea } from "@/components/ui/textarea";
import {
  WorkspaceBody,
  WorkspaceContainer,
  WorkspaceHeader,
} from "@/components/workspace/workspace-container";
import { OpenUiView } from "@/components/workspace/agui/openui-view";
import {
  buildRunInput,
  createInitialRunState,
  reduceAguiEvent,
  streamAguiRun,
  type AguiRunState,
} from "@/core/agui";

function newId(prefix: string) {
  const random =
    typeof crypto !== "undefined" && "randomUUID" in crypto
      ? crypto.randomUUID().slice(0, 8)
      : Math.random().toString(36).slice(2, 10);
  return `${prefix}-${Date.now().toString(36)}-${random}`;
}

export default function AguiPage() {
  const promptId = useId();
  const [prompt, setPrompt] = useState("");
  const [state, setState] = useState<AguiRunState>(() => createInitialRunState());
  const [running, setRunning] = useState(false);
  const abortRef = useRef<AbortController | null>(null);
  const logRef = useRef<HTMLOListElement>(null);

  const status = state.status;
  const assistantText = state.assistantText;

  useEffect(() => {
    const node = logRef.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [state.trace.length]);

  useEffect(() => {
    return () => abortRef.current?.abort();
  }, []);

  async function start() {
    const query = prompt.trim();
    if (!query || running) return;
    const controller = new AbortController();
    abortRef.current = controller;
    setState(createInitialRunState());
    setRunning(true);
    try {
      await streamAguiRun(
        buildRunInput({
          threadId: newId("thread"),
          runId: newId("run"),
          query,
        }),
        {
          onEvent: (event) => setState((previous) => reduceAguiEvent(previous, event)),
          onError: (error) => {
            setState((previous) => ({
              ...previous,
              status: "error",
              error: error.message,
            }));
          },
        },
        { signal: controller.signal },
      );
    } catch (error) {
      // streamAguiRun already reports through onError; this catches transport
      // failures that happened before the first event arrived.
      if (!controller.signal.aborted) {
        setState((previous) =>
          previous.status === "error"
            ? previous
            : {
                ...previous,
                status: "error",
                error:
                  error instanceof Error ? error.message : String(error),
              },
        );
      }
    } finally {
      setRunning(false);
      abortRef.current = null;
    }
  }

  function stop() {
    abortRef.current?.abort();
    abortRef.current = null;
    setRunning(false);
    setState((previous) => ({
      ...previous,
      status: previous.status === "running" ? "finished" : previous.status,
    }));
  }

  const trace = useMemo(() => state.trace.slice(-40), [state.trace]);

  return (
    <WorkspaceContainer>
      <WorkspaceHeader>
        <span className="text-muted-foreground text-sm">AG-UI</span>
      </WorkspaceHeader>
      <WorkspaceBody>
        <div className="grid h-full w-full min-h-0 grid-cols-1 gap-4 p-4 lg:grid-cols-[minmax(0,1fr)_minmax(0,26rem)]">
          <section className="flex min-h-0 flex-col gap-3">
            <div className="flex items-center justify-between gap-3">
              <div>
                <h1 className="text-base font-semibold">AG-UI console</h1>
                <p className="text-muted-foreground text-xs">
                  Streams a run from pacgate-api over SSE. The matter is pinned
                  server-side; this page never selects it.
                </p>
              </div>
              <Badge variant={status === "error" ? "destructive" : "secondary"}>
                {status}
              </Badge>
            </div>

            <div className="flex items-end gap-2">
              <label htmlFor={promptId} className="sr-only">
                Prompt
              </label>
              <Textarea
                id={promptId}
                value={prompt}
                onChange={(event) => setPrompt(event.target.value)}
                onKeyDown={(event) => {
                  if (
                    event.key === "Enter" &&
                    (event.metaKey || event.ctrlKey) &&
                    !event.nativeEvent.isComposing
                  ) {
                    event.preventDefault();
                    void start();
                  }
                }}
                placeholder="Ask the agent to do something against this matter…"
                className="min-h-20"
                disabled={running}
              />
              {running ? (
                <Button type="button" variant="outline" onClick={stop}>
                  <Square />
                  Stop
                </Button>
              ) : (
                <Button
                  type="button"
                  onClick={() => void start()}
                  disabled={prompt.trim().length === 0}
                >
                  <Play />
                  Run
                </Button>
              )}
            </div>

            {state.error ? (
              <p role="alert" className="text-destructive text-sm">
                {state.error}
              </p>
            ) : null}

            <ScrollArea className="min-h-0 flex-1 rounded-md border">
              <div className="space-y-4 p-4">
                <div>
                  <h2 className="text-muted-foreground mb-1 text-xs font-semibold uppercase">
                    Assistant
                  </h2>
                  <pre className="whitespace-pre-wrap font-sans text-sm leading-6">
                    {assistantText || (running ? "Waiting for tokens…" : "—")}
                  </pre>
                </div>
                <Separator />
                <div>
                  <h2 className="text-muted-foreground mb-1 text-xs font-semibold uppercase">
                    OpenUI
                  </h2>
                  <OpenUiView source={state.openuiSource} isStreaming={running} />
                </div>
              </div>
            </ScrollArea>
          </section>

          <aside className="flex min-h-0 flex-col gap-3">
            <div className="flex items-center justify-between">
              <h2 className="text-muted-foreground text-xs font-semibold uppercase">
                Event trace
              </h2>
              {running ? (
                <Loader2 className="text-muted-foreground size-4 animate-spin" />
              ) : null}
            </div>
            <ScrollArea className="min-h-0 flex-1 rounded-md border">
              <ol ref={logRef} className="space-y-1 p-3 font-mono text-[11px] leading-5">
                {trace.length === 0 ? (
                  <li className="text-muted-foreground">
                    No events yet. Send a prompt to start a run.
                  </li>
                ) : (
                  trace.map((entry) => (
                    <li key={entry.id} className="flex gap-2">
                      <span className="text-foreground/80 shrink-0">
                        {entry.type}
                      </span>
                      <span className="text-muted-foreground min-w-0 break-words">
                        {entry.label}
                        {entry.detail ? ` — ${entry.detail}` : ""}
                      </span>
                    </li>
                  ))
                )}
              </ol>
            </ScrollArea>

            {state.toolCalls.length > 0 ? (
              <div className="rounded-md border p-3">
                <h2 className="text-muted-foreground mb-2 text-xs font-semibold uppercase">
                  Tool calls
                </h2>
                <ul className="space-y-1 text-xs">
                  {state.toolCalls.map((call) => (
                    <li key={call.id} className="flex items-center gap-2">
                      <Badge
                        variant={call.status === "done" ? "secondary" : "outline"}
                      >
                        {call.status}
                      </Badge>
                      <span className="font-mono">{call.name}</span>
                    </li>
                  ))}
                </ul>
              </div>
            ) : null}

            {state.state !== null ? (
              <div className="rounded-md border p-3">
                <h2 className="text-muted-foreground mb-2 text-xs font-semibold uppercase">
                  Agent state
                </h2>
                <pre className="max-h-48 overflow-auto text-[11px] leading-5">
                  {JSON.stringify(state.state, null, 2)}
                </pre>
              </div>
            ) : null}
          </aside>
        </div>
      </WorkspaceBody>
    </WorkspaceContainer>
  );
}
