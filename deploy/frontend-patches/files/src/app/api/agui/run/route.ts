import type { NextRequest } from "next/server";

import { getServerSideUser } from "@/core/auth/server";

// Pacgate AG-UI proxy. The browser never holds a pacgate credential; the
// Next.js server attaches the service token that the compose bundle already
// injects as PACGATE_JWT_TOKEN. The matter this deployment serves is fixed
// for a single-matter AIPC, so it is taken from PACGATE_MATTER_ID; the
// browser cannot override it.
//
// Streaming must not be buffered: pacgate-api emits Server-Sent Events and
// the browser consumes them incrementally. Buffering the whole body and
// returning it at once (the pattern used by /api/pacgate/[...path]) would
// collapse the stream into a single chunk and defeat AG-UI.
//
// The session check is NOT optional. This route spends model tokens and can
// invoke tools against the deployment's matter, and Next.js route handlers
// take precedence over the /workspace layout that gates the page - without
// this, an unauthenticated caller who can reach the frontend port gets the
// matter's identity and a free run. The page gate is not a substitute.

const PACGATE_BASE_URL =
  process.env.PACGATE_API_URL ?? "http://pacgate-api:8080";
const PACGATE_JWT = process.env.PACGATE_JWT_TOKEN ?? "";
const PACGATE_MATTER_ID = process.env.PACGATE_MATTER_ID ?? "";

function upstreamUrl() {
  return new URL("/api/agui/run", PACGATE_BASE_URL);
}

export async function POST(request: NextRequest) {
  const auth = await getServerSideUser();
  if (auth.tag !== "authenticated") {
    return jsonError(401, "authentication required");
  }

  if (!PACGATE_JWT) {
    return jsonError(
      503,
      "pacgate proxy is not configured (PACGATE_JWT_TOKEN missing)",
    );
  }
  if (!PACGATE_MATTER_ID) {
    return jsonError(
      503,
      "pacgate proxy is not configured (PACGATE_MATTER_ID missing)",
    );
  }

  let body: unknown;
  try {
    body = await request.json();
  } catch {
    return jsonError(400, "request body must be JSON");
  }
  if (typeof body !== "object" || body === null || Array.isArray(body)) {
    return jsonError(400, "request body must be a JSON object");
  }

  const input = body as Record<string, unknown>;
  const threadId = typeof input.threadId === "string" ? input.threadId.trim() : "";
  const runId = typeof input.runId === "string" ? input.runId.trim() : "";
  const messages = Array.isArray(input.messages) ? input.messages : [];
  if (!threadId || !runId) {
    return jsonError(400, "threadId and runId are required");
  }
  if (messages.length === 0) {
    return jsonError(400, "messages must be a non-empty array");
  }

  // Drop everything else; the matter scope comes from the server, never from
  // the browser, so a page cannot be talked into asking for another matter.
  const upstream = await fetch(upstreamUrl(), {
    method: "POST",
    headers: {
      "content-type": "application/json",
      accept: "text/event-stream",
      authorization: `Bearer ${PACGATE_JWT}`,
    },
    body: JSON.stringify({
      threadId,
      runId,
      ...(typeof input.protocolVersion === "string"
        ? { protocolVersion: input.protocolVersion }
        : {}),
      messages,
      forwardedProps: { matterId: PACGATE_MATTER_ID },
    }),
  });

  if (!upstream.ok || !upstream.body) {
    const text = await upstream.text().catch(() => "");
    return jsonError(
      upstream.status === 404 ? 503 : upstream.status,
      `pacgate-api /api/agui/run returned ${upstream.status}${
        text ? `: ${text.slice(0, 200)}` : ""
      }`,
    );
  }

  return new Response(upstream.body, {
    status: 200,
    headers: {
      "content-type": "text/event-stream; charset=utf-8",
      "cache-control": "no-store",
      "x-accel-buffering": "no",
    },
  });
}

function jsonError(status: number, message: string) {
  return new Response(JSON.stringify({ error: message }), {
    status,
    headers: { "content-type": "application/json" },
  });
}
