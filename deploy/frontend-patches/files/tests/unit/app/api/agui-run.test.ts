import { afterEach, beforeEach, describe, expect, it, rs } from "@rstest/core";
import { NextRequest } from "next/server";

import { POST as postAguiRun } from "@/app/api/agui/run/route";

// The AG-UI proxy attaches a deployment-wide pacgate-api service token and
// forwards to pacgate-api. Without a session check on this route, anyone who
// can reach the frontend port can read the matter identity and spend model
// budget - the /workspace/agui page gate does not protect a route handler.
// These tests pin the 401 path so the gate cannot be dropped in a refactor.

const ENV_KEYS = [
  "PACGATE_JWT_TOKEN",
  "PACGATE_MATTER_ID",
  "PACGATE_API_URL",
  "DEER_FLOW_AUTH_DISABLED",
  "DEER_FLOW_ENV",
  "ENVIRONMENT",
  "NEXT_PUBLIC_STATIC_WEBSITE_ONLY",
] as const;

type EnvSnapshot = Partial<Record<(typeof ENV_KEYS)[number], string | undefined>>;

function snapshotEnv(): EnvSnapshot {
  const snapshot: EnvSnapshot = {};
  for (const key of ENV_KEYS) snapshot[key] = process.env[key];
  return snapshot;
}

function restoreEnv(snapshot: EnvSnapshot) {
  const env = process.env as Record<string, string | undefined>;
  for (const key of ENV_KEYS) {
    const value = snapshot[key];
    if (value === undefined) {
      delete env[key];
    } else {
      env[key] = value;
    }
  }
}

function setEnv(key: (typeof ENV_KEYS)[number], value: string | undefined) {
  const env = process.env as Record<string, string | undefined>;
  if (value === undefined) {
    delete env[key];
  } else {
    env[key] = value;
  }
}

function body() {
  return JSON.stringify({
    threadId: "thread-1",
    runId: "run-1",
    messages: [{ role: "user", content: "hello" }],
  });
}

function request() {
  return new NextRequest("http://deer-flow.test/api/agui/run", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: body(),
  });
}

describe("/api/agui/run session gate", () => {
  let saved: EnvSnapshot;

  beforeEach(() => {
    saved = snapshotEnv();
    setEnv("PACGATE_JWT_TOKEN", "test-service-token");
    setEnv("PACGATE_MATTER_ID", "11111111-1111-4111-8111-111111111111");
    setEnv("PACGATE_API_URL", "http://pacgate-api.test");
    // Auth must actually be enforced, so the bypass is off and no static mode.
    setEnv("DEER_FLOW_AUTH_DISABLED", undefined);
    setEnv("DEER_FLOW_ENV", undefined);
    setEnv("ENVIRONMENT", undefined);
    setEnv("NEXT_PUBLIC_STATIC_WEBSITE_ONLY", undefined);
  });

  afterEach(() => {
    restoreEnv(saved);
    rs.unstubAllGlobals();
    rs.doUnmock("next/headers");
    rs.restoreAllMocks();
  });

  it("returns 401 and never reaches pacgate-api when there is no session cookie", async () => {
    rs.doMock("next/headers", () => ({
      cookies: rs.fn(async () => ({
        get: (name: string) =>
          name === "access_token" ? undefined : undefined,
      })),
    }));
    const fetchSpy = rs.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      // With no cookie the gateway probe is the only permitted call; anything
      // else (in particular pacgate-api) means the proxy forwarded unauthenticated.
      if (url.includes("/api/v1/auth/setup-status")) {
        return new Response(JSON.stringify({ needs_setup: false }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      throw new Error(`unexpected upstream call to ${url}`);
    });
    rs.stubGlobal("fetch", fetchSpy);

    const { POST } = await import("@/app/api/agui/run/route");
    const res = await POST(request());

    expect(res.status).toBe(401);
    for (const call of fetchSpy.mock.calls) {
      expect(String(call[0])).not.toContain("pacgate-api");
    }
  });

  it("returns 401 and never calls upstream when the session is rejected", async () => {
    rs.doMock("next/headers", () => ({
      cookies: rs.fn(async () => ({
        get: (name: string) =>
          name === "access_token" ? { value: "stale-token" } : undefined,
      })),
    }));
    const fetchSpy = rs.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      // Only the gateway's /auth/me is expected; anything else means the
      // proxy forwarded before authenticating.
      if (url.includes("/auth/me")) {
        return new Response(
          JSON.stringify({
            detail: { code: "token_expired", message: "Token expired" },
          }),
          {
            status: 401,
            headers: { "Content-Type": "application/json" },
          },
        );
      }
      throw new Error(`unexpected upstream call to ${url}`);
    });
    rs.stubGlobal("fetch", fetchSpy);

    const { POST } = await import("@/app/api/agui/run/route");
    const res = await POST(request());

    expect(res.status).toBe(401);
    expect(fetchSpy).toHaveBeenCalledTimes(1);
  });
});
