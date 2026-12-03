"use client";

import { type ReactNode } from "react";

import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";

import {
  type OpenUiComponent,
  type OpenUiValue,
  evaluateOpenUi,
  OpenUiSyntaxError,
} from "@/core/agui/openui";

/**
 * Renders an OpenUI source string as React elements.
 *
 * The AG-UI stream carries the source in CUSTOM events named `openui`. Unknown
 * components render a visible placeholder instead of throwing, so a partial or
 * ahead-of-the-frontend spec stays debuggable in the pane instead of blanking
 * the page.
 */

const MAX_DEPTH = 8;

function isComponent(value: OpenUiValue): value is OpenUiComponent {
  return (
    typeof value === "object" &&
    value !== null &&
    !Array.isArray(value) &&
    (value as OpenUiComponent).type === "component"
  );
}

function asArray(value: unknown): OpenUiValue[] {
  if (value === undefined || value === null) return [];
  return Array.isArray(value) ? (value as OpenUiValue[]) : [value as OpenUiValue];
}

function asText(value: unknown): string {
  if (value === undefined || value === null) return "";
  if (typeof value === "object") return JSON.stringify(value);
  return String(value);
}

function cellText(value: OpenUiValue): string {
  return asText(value);
}

function childrenOf(node: OpenUiComponent): ReactNode[] {
  return node.children.map((child, index) => renderNode(child, `${index}`, 0));
}

function renderNode(
  node: OpenUiComponent,
  key: string,
  depth: number,
): ReactNode {
  if (depth > MAX_DEPTH) {
    return (
      <div key={key} className="text-muted-foreground text-xs italic">
        …truncated (nesting too deep)
      </div>
    );
  }

  const props = node.props;
  switch (node.name) {
    case "Card":
      return (
        <section
          key={key}
          className="bg-card text-card-foreground rounded-xl border p-4 shadow-sm"
        >
          {node.title ? (
            <h3 className="mb-2 text-sm font-semibold">{node.title}</h3>
          ) : null}
          <div className="space-y-2">{childrenOf(node)}</div>
        </section>
      );

    case "Section":
      return (
        <section key={key} className="space-y-2">
          {node.title ? (
            <h4 className="text-muted-foreground text-xs font-semibold uppercase tracking-wide">
              {node.title}
            </h4>
          ) : null}
          <div className="space-y-2">{childrenOf(node)}</div>
        </section>
      );

    case "Header":
      return (
        <h2 key={key} className="text-lg font-semibold leading-snug">
          {node.title ?? asText(props.value)}
        </h2>
      );

    case "Text":
      return (
        <p key={key} className="text-sm leading-6">
          {node.title !== undefined ? node.title : asText(props.value)}
        </p>
      );

    case "Divider":
      return <hr key={key} className="border-border" />;

    case "Badge": {
      const tone = typeof props.tone === "string" ? props.tone : "neutral";
      const variant =
        tone === "danger" || tone === "error"
          ? "destructive"
          : tone === "neutral"
            ? "secondary"
            : "default";
      return (
        <Badge key={key} variant={variant}>
          {asText(props.label ?? node.title)}
        </Badge>
      );
    }

    case "Flag": {
      const severity =
        typeof props.severity === "string" ? props.severity : "medium";
      const tone =
        severity === "high" || severity === "critical"
          ? "text-destructive border-destructive/40"
          : severity === "low"
            ? "text-muted-foreground border-border"
            : "text-amber-700 border-amber-400/50 dark:text-amber-400";
      return (
        <div
          key={key}
          role="status"
          className={cn(
            "flex items-start gap-2 rounded-md border px-3 py-2 text-sm",
            tone,
          )}
        >
          <span className="mt-1.5 size-2 shrink-0 rounded-full bg-current" />
          <span className="flex-1">{asText(node.title ?? props.label)}</span>
          <span className="text-muted-foreground text-xs uppercase">
            {severity}
          </span>
        </div>
      );
    }

    case "KeyValue": {
      const rows = asArray(props.rows);
      return (
        <dl key={key} className="divide-border divide-y text-sm">
          {rows.map((row, index) => {
            const pair = Array.isArray(row) ? row : [row];
            return (
              <div
                key={index}
                className="grid grid-cols-[minmax(0,10rem)_1fr] gap-3 py-1.5"
              >
                <dt className="text-muted-foreground truncate">
                  {asText(pair[0])}
                </dt>
                <dd className="min-w-0 break-words">{asText(pair[1])}</dd>
              </div>
            );
          })}
        </dl>
      );
    }

    case "Table": {
      const columns = asArray(props.columns).map(asText);
      const rows = asArray(props.rows);
      return (
        <div key={key} className="overflow-x-auto">
          <table className="w-full border-collapse text-sm">
            {columns.length > 0 ? (
              <thead>
                <tr>
                  {columns.map((column, index) => (
                    <th
                      key={index}
                      scope="col"
                      className="border-b px-3 py-2 text-left font-medium"
                    >
                      {column}
                    </th>
                  ))}
                </tr>
              </thead>
            ) : null}
            <tbody>
              {rows.map((row, rowIndex) => {
                const cells = Array.isArray(row) ? row : [row];
                return (
                  <tr key={rowIndex} className="border-b last:border-0">
                    {cells.map((cell, cellIndex) => (
                      <td key={cellIndex} className="px-3 py-2 align-top">
                        {cellText(cell)}
                      </td>
                    ))}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      );
    }

    case "Hit": {
      const score =
        typeof props.score === "number"
          ? props.score
          : Number(props.score ?? Number.NaN);
      const pct = Number.isFinite(score)
        ? Math.max(0, Math.min(1, score)) * 100
        : null;
      return (
        <div key={key} className="space-y-1 rounded-md border p-3">
          <div className="flex items-center justify-between gap-3">
            <span className="min-w-0 truncate text-sm font-medium">
              {node.title}
            </span>
            {pct !== null ? (
              <span className="text-muted-foreground text-xs tabular-nums">
                {(pct / 100).toFixed(2)}
              </span>
            ) : null}
          </div>
          {pct !== null ? (
            <div
              className="bg-muted h-1.5 w-full overflow-hidden rounded-full"
              role="progressbar"
              aria-valuenow={Math.round(pct)}
              aria-valuemin={0}
              aria-valuemax={100}
            >
              <div className="bg-primary h-full" style={{ width: `${pct}%` }} />
            </div>
          ) : null}
          {props.note ? (
            <p className="text-muted-foreground text-xs">{asText(props.note)}</p>
          ) : null}
        </div>
      );
    }

    default:
      return (
        <div
          key={key}
          className="border-destructive/40 bg-destructive/5 rounded-md border border-dashed p-2 text-xs"
        >
          <div className="text-destructive font-mono">
            &lt;{node.name}&gt; is not a registered component
          </div>
          <pre className="text-muted-foreground mt-1 overflow-x-auto">
            {JSON.stringify({ title: node.title, props: node.props }, null, 2)}
          </pre>
          {node.children.length > 0 ? (
            <div className="mt-2 space-y-2">{childrenOf(node)}</div>
          ) : null}
        </div>
      );
  }
}

export function OpenUiView({ source }: { source: string | null }) {
  if (!source?.trim()) {
    return (
      <p className="text-muted-foreground text-sm">
        No OpenUI payload received yet. When the agent emits a CUSTOM event
        named <code>openui</code>, it will render here.
      </p>
    );
  }

  try {
    const { root, warnings } = evaluateOpenUi(source);
    return (
      <div className="space-y-3">
        {warnings.length > 0 ? (
          <ul className="text-muted-foreground text-xs">
            {warnings.map((warning, index) => (
              <li key={index}>• {warning}</li>
            ))}
          </ul>
        ) : null}
        {renderNode(root, "root", 0)}
      </div>
    );
  } catch (error) {
    const message =
      error instanceof OpenUiSyntaxError || error instanceof Error
        ? error.message
        : String(error);
    return (
      <div
        role="alert"
        className="border-destructive/40 bg-destructive/5 rounded-md border px-3 py-2"
      >
        <p className="text-destructive text-sm font-medium">
          OpenUI failed to parse
        </p>
        <pre className="text-muted-foreground mt-1 overflow-x-auto text-xs whitespace-pre-wrap">
          {message}
        </pre>
      </div>
    );
  }
}
