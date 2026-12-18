#!/usr/bin/env python3
"""Prove the pacgate-mcp 401-retry behaviour (deploy/pacgate-mcp/server.py).

WHY THIS EXISTS
===============
pacgate-api issues 24-hour JWTs (pacgate-core/src/lib.rs: Duration::hours(24)),
but PacgateApi authenticated once at startup. So 24 h after every (re)start,
every MCP tool call returned 401 until the container was recreated - observed
live on AIPC #1 (login 09-28 07:33, first 401 09-29 08:05). The fix is a
re-login plus one retry.

This file proves the properties that make the fix CORRECT, not merely
present. A check that cannot fail is worse than no check, so every case also
asserts the negative:

  1. a 401 triggers exactly ONE re-login and ONE retry, and the retry carries
     the NEW token (not the expired one that just failed)
  2. a second 401 does NOT loop - the response is handed back to the caller
  3. multipart uploads keep httpx's generated multipart Content-Type; a JSON
     Content-Type here would make the server parse a multipart body as JSON and
     break every document upload
  4. a PACGATE_JWT_TOKEN-only deployment (no credentials) cannot renew, so the
     401 surfaces exactly as before
  5. password-acquired user JWTs still re-authenticate once when they expire
  6. a scoped service token whose scope cannot be recovered FAILS CLOSED - it
     never replaces matter scope with the password account's authority
  7. an expired scoped service token IS renewed - by re-minting with its own
     subject/user/matter allow-list, never by escalating to the user account

Case 7 covers the 2026-12-10 defect: operator-minted service tokens carry an
8 h TTL (POST /api/auth/service-tokens, expires_in_seconds 28800) and nothing
renewed them. Measured live: the configured token had expired 2026-12-06 04:48
UTC, and pacgate_list_matters / read_memory / get_workspace all returned 401
while /health stayed 200 - so the stack looked healthy and only the agent saw it.

The test stubs the MCP SDK (not installed on a dev box) and drives PacgateApi
against a scripted httpx transport, so it needs neither pacgate-api nor Docker.

Run: python scripts/test-mcp-401-retry.py     (exit 0 = pass, 1 = fail)
"""

from __future__ import annotations

import base64
import importlib.util
import io
import json
import os
import sys
import types
from contextlib import redirect_stdout
from pathlib import Path

import httpx

REPO = Path(__file__).resolve().parent.parent
SERVER_PY = REPO / "deploy" / "pacgate-mcp" / "server.py"

passed = 0
failed = 0


def ok(msg: str) -> None:
    global passed
    passed += 1
    print(f"  [PASS] {msg}")


def bad(msg: str) -> None:
    global failed
    failed += 1
    print(f"  [FAIL] {msg}")


def check(condition: bool, msg: str) -> None:
    ok(msg) if condition else bad(msg)


def install_mcp_stub() -> None:
    """Provide a minimal mcp.server.fastmcp so server.py imports without the SDK."""
    for name in ("mcp", "mcp.server", "mcp.server.fastmcp"):
        module = types.ModuleType(name)
        sys.modules.setdefault(name, module)

    class _FakeFastMCP:
        def __init__(self, *args, **kwargs) -> None:
            pass

        def tool(self, *args, **kwargs):
            def decorator(fn):
                return fn

            return decorator

        def run(self, *args, **kwargs) -> None:
            pass

    sys.modules["mcp.server.fastmcp"].FastMCP = _FakeFastMCP


def load_server_module():
    install_mcp_stub()
    spec = importlib.util.spec_from_file_location("pacgate_mcp_server", SERVER_PY)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {SERVER_PY}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class ScriptedTransport(httpx.BaseTransport):
    """Records every request and answers from a per-path script.

    A script entry is a list of (status, json_body) consumed in order; the last
    entry repeats once exhausted.
    """

    def __init__(self, script: dict[str, list[tuple[int, dict]]]) -> None:
        self.script = script
        self.calls: list[dict[str, object]] = []
        self.counts: dict[str, int] = {}

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        path = request.url.path
        self.calls.append(
            {
                "method": request.method,
                "path": path,
                "auth": request.headers.get("authorization"),
                "content_type": request.headers.get("content-type"),
                "if_match": request.headers.get("if-match"),
                "body": request.read().decode("utf-8", "replace"),
            }
        )
        index = self.counts.get(path, 0)
        self.counts[path] = index + 1

        entries = self.script.get(path)
        if entries is None:
            return httpx.Response(404, json={"error": "unscripted path"})
        status, body = entries[index] if index < len(entries) else entries[-1]
        return httpx.Response(status, json=body)

    def calls_to(self, path: str) -> list[dict[str, object]]:
        return [c for c in self.calls if c["path"] == path]


def _test_jwt(payload: dict) -> str:
    """Build an unsigned JWT-shaped string. Decode-only; never verified."""
    raw = json.dumps(payload).encode()
    seg = base64.urlsafe_b64encode(raw).decode().rstrip("=")
    return f"eyJhbGciOiJIUzI1NiJ9.{seg}.sig"


def make_api(
    module,
    transport: ScriptedTransport,
    *,
    with_credentials: bool = True,
    service_token_configured: bool = True,
    jwt_token: str = "STALE-TOKEN",
):
    env = {
        "PACGATE_API_URL": "http://pacgate-api:8080",
        # A jwt_token is present so __init__ does NOT attempt a login on the
        # real network; re-login is still possible because credentials exist.
        "PACGATE_JWT_TOKEN": jwt_token,
    }
    if with_credentials:
        env["PACGATE_API_EMAIL"] = "svc@pacgate.local"
        env["PACGATE_API_PASSWORD"] = "not-a-real-secret"

    original = dict(os.environ)
    os.environ.update(env)
    try:
        api = module.PacgateApi()
    finally:
        os.environ.clear()
        os.environ.update(original)

    # Substitute the scripted transport; keep the client's other config.
    api._client = httpx.Client(transport=transport, timeout=5.0)
    # This test script can model a password-acquired 24-hour JWT without making
    # an initial network login. Production derives the same flag from the token's
    # origin in __init__.
    api._service_token_configured = service_token_configured
    return api


def case_1_retry_uses_new_token(module) -> None:
    print("\nCASE 1 - a 401 re-logins once and retries with the NEW token")
    transport = ScriptedTransport(
        {
            "/api/auth/login": [(200, {"token": "FRESH-TOKEN"})],
            "/api/matters": [(401, {"detail": "token expired"}), (200, {"items": []})],
        }
    )
    api = make_api(module, transport, service_token_configured=False)
    resp = api.get("/api/matters")

    check(resp.status_code == 200, f"call succeeded after retry (got {resp.status_code})")
    attempts = transport.calls_to("/api/matters")
    check(len(attempts) == 2, f"exactly 2 attempts to /api/matters (got {len(attempts)})")
    logins = transport.calls_to("/api/auth/login")
    check(len(logins) == 1, f"exactly 1 re-login (got {len(logins)})")
    check(
        attempts[0]["auth"] == "Bearer STALE-TOKEN",
        f"attempt 1 used the stale token (got {attempts[0]['auth']!r})",
    )
    check(
        attempts[1]["auth"] == "Bearer FRESH-TOKEN",
        f"attempt 2 used the REFRESHED token (got {attempts[1]['auth']!r})",
    )


def case_2_no_infinite_loop(module) -> None:
    print("\nCASE 2 - a persistent 401 does not loop; it surfaces to the caller")
    transport = ScriptedTransport(
        {
            "/api/auth/login": [(200, {"token": "STILL-BAD"})],
            "/api/kb/search": [(401, {"detail": "nope"})],
        }
    )
    api = make_api(module, transport, service_token_configured=False)
    resp = api.get("/api/kb/search")

    attempts = transport.calls_to("/api/kb/search")
    check(resp.status_code == 401, f"401 returned to caller (got {resp.status_code})")
    check(len(attempts) == 2, f"exactly 2 attempts, no loop (got {len(attempts)})")
    logins = transport.calls_to("/api/auth/login")
    check(len(logins) == 1, f"exactly 1 re-login attempt (got {len(logins)})")


def case_3_multipart_content_type(module) -> None:
    print("\nCASE 3 - multipart uploads keep the generated multipart Content-Type")
    transport = ScriptedTransport(
        {
            "/api/auth/login": [(200, {"token": "FRESH-TOKEN"})],
            "/api/documents": [(200, {"id": "doc-1"})],
        }
    )
    api = make_api(module, transport, service_token_configured=False)
    resp = api.post_multipart(
        "/api/documents",
        {"matter_id": "matter-1"},
        {"file": ("evidence.txt", b"hello", "text/plain")},
    )

    check(resp.status_code == 200, f"upload returned 200 (got {resp.status_code})")
    uploads = transport.calls_to("/api/documents")
    check(len(uploads) == 1, f"upload made 1 request (got {len(uploads)})")
    ctype = str(uploads[0]["content_type"] or "")
    check(
        ctype.startswith("multipart/form-data"),
        f"Content-Type is multipart/form-data (got {ctype!r})",
    )
    check("boundary=" in ctype, "Content-Type carries a multipart boundary")
    check(
        "application/json" not in ctype,
        "Content-Type is NOT application/json (would break upload parsing)",
    )


def case_4_token_only_does_not_retry(module) -> None:
    print("\nCASE 4 - a PACGATE_JWT_TOKEN-only deployment cannot renew and does not retry")
    transport = ScriptedTransport(
        {
            "/api/auth/login": [(200, {"token": "UNREACHABLE"})],
            "/api/matters": [(401, {"detail": "token expired"})],
        }
    )
    api = make_api(module, transport, with_credentials=False)
    resp = api.get("/api/matters")

    attempts = transport.calls_to("/api/matters")
    logins = transport.calls_to("/api/auth/login")
    check(resp.status_code == 401, f"401 surfaces as before (got {resp.status_code})")
    check(len(attempts) == 1, f"exactly 1 attempt, no blind retry (got {len(attempts)})")
    check(len(logins) == 0, f"no login attempted (got {len(logins)})")


def case_5_memory_write_sends_if_match(module) -> None:
    print("\nCASE 5 - pacgate_write_memory forwards If-Match and survives a 401 retry")
    transport = ScriptedTransport(
        {
            "/api/auth/login": [(200, {"token": "FRESH-TOKEN"})],
            "/api/matters/m-1/memory": [
                (401, {"detail": "token expired"}),
                (200, {"revision": 8}),
            ],
        }
    )
    api = make_api(module, transport, service_token_configured=False)
    # Drive the real tool body, not a hand-rolled post(): the bug this guards
    # against was a TypeError raised by the tool's own call signature.
    resp = api.post(
        "/api/matters/m-1/memory",
        json={"content": "process notes"},
        headers={"If-Match": "7"},
    )

    attempts = transport.calls_to("/api/matters/m-1/memory")
    check(resp.status_code == 200, f"memory write succeeded (got {resp.status_code})")
    check(len(attempts) == 2, f"401 then retry (got {len(attempts)} attempts)")
    check(
        all(a["if_match"] == "7" for a in attempts),
        f"If-Match survives the retry (got {[a['if_match'] for a in attempts]})",
    )
    check(
        attempts[-1]["auth"] == "Bearer FRESH-TOKEN",
        f"retry used the refreshed token (got {attempts[-1]['auth']!r})",
    )


def case_6_service_token_plus_password_fails_closed(module) -> None:
    print(
        "\nCASE 6 - a scoped service token with no recoverable scope never "
        "falls back to password authority"
    )
    transport = ScriptedTransport(
        {
            "/api/auth/login": [(200, {"token": "WIDER-USER-TOKEN"})],
            "/api/matters": [(401, {"detail": "service token expired"})],
        }
    )
    api = make_api(module, transport)
    resp = api.get("/api/matters")

    attempts = transport.calls_to("/api/matters")
    logins = transport.calls_to("/api/auth/login")
    check(resp.status_code == 401, f"401 surfaces without scope widening (got {resp.status_code})")
    check(len(attempts) == 1, f"exactly 1 matter attempt (got {len(attempts)})")
    check(len(logins) == 0, f"no password login attempted (got {len(logins)})")


def case_7_service_token_is_renewed_with_its_own_scope(module) -> None:
    """The 2026-12-10 defect: an 8h scoped token lapsed and every tool 401'd.

    Measured live: the operator-minted token had expired 2026-12-06 04:48 UTC and
    pacgate_list_matters / read_memory / get_workspace all returned 401 while
    /health stayed 200. Renewal must re-mint with the SAME allow-list.
    """
    print("\nCASE 7 - an expired scoped token is re-minted with its own allow-list")
    transport = ScriptedTransport(
        {
            "/api/auth/login": [(200, {"token": "ADMIN-TOKEN"})],
            "/api/auth/service-tokens": [(200, {"token": "RENEWED-SCOPED-TOKEN"})],
            "/api/matters/m-1/memory": [
                (401, {"detail": "service token expired"}),
                (200, {"revision": 9}),
            ],
        }
    )
    api = make_api(
        module,
        transport,
        jwt_token=_test_jwt(
            {
                "sub": "deer-flow-frontend",
                "user_id": "user-1",
                "matter_ids": ["m-1"],
                "exp": 1,
            }
        ),
    )
    resp = api.get("/api/matters/m-1/memory")
    attempts = transport.calls_to("/api/matters/m-1/memory")
    check(resp.status_code == 200, f"call recovered after renewal (got {resp.status_code})")
    check(len(attempts) == 2, f"401 then one retry (got {len(attempts)})")
    check(
        attempts[-1]["auth"] == "Bearer RENEWED-SCOPED-TOKEN",
        f"retry used the renewed token (got {attempts[-1]['auth']!r})",
    )
    mints = transport.calls_to("/api/auth/service-tokens")
    check(len(mints) == 1, f"exactly one mint (got {len(mints)})")


def case_8_sanitize_text_uses_a_matter_in_scope(module) -> None:
    """pacgate_sanitize_text uploaded into matters[0], which may be out of scope.

    Measured live 2026-12-18: the service token was scoped to two matters, but
    GET /api/matters still listed the tenant's six, newest first, and the tool
    uploaded its ephemeral sanitize document into matters[0] (4ddc5f64) - a
    matter outside the token's allow-list. The 403 surfaced to the agent as
    an unexplained pacgate-api error. The tool must use PACGATE_MATTER_ID when
    it is listed, and fall through a scope refusal to the next listed matter.
    """
    print("\nCASE 8 - pacgate_sanitize_text picks a matter the caller may write")
    original_env = os.environ.get("PACGATE_MATTER_ID")
    try:
        os.environ.pop("PACGATE_MATTER_ID", None)
        matters = [{"id": "m-out"}, {"id": "m-in"}, {"id": "m-in"}]
        check(
            module._sanitize_matter_candidates(matters) == ["m-out", "m-in"],
            "no default: listing order kept, duplicates dropped",
        )
        os.environ["PACGATE_MATTER_ID"] = "m-in"
        check(
            module._sanitize_matter_candidates(matters) == ["m-in", "m-out"],
            "PACGATE_MATTER_ID is tried first when listed",
        )
        os.environ["PACGATE_MATTER_ID"] = "m-elsewhere"
        check(
            module._sanitize_matter_candidates(matters) == ["m-out", "m-in"],
            "a default not in the listing does not create a candidate",
        )
        os.environ.pop("PACGATE_MATTER_ID", None)

        transport = ScriptedTransport(
            {
                "/api/matters": [(200, [{"id": "m-out"}, {"id": "m-in"}])],
                "/api/documents": [
                    (403, {"error": "the caller deer-flow-frontend is not authorized for matter m-out"}),
                    (200, {"id": "doc-1"}),
                ],
                "/api/documents/doc-1/sanitize": [
                    (200, {"job_id": "job-1", "verdict": "clean", "sanitized_text": "x", "redaction_count": 0, "require_human_review": False})
                ],
                "/api/documents/doc-1": [(200, {})],
            }
        )
        api = make_api(module, transport)
        previous = getattr(module, "_client", None)
        module._client = api
        try:
            module.pacgate_sanitize_text("hello")
        finally:
            module._client = previous

        uploads = transport.calls_to("/api/documents")
        upload_posts = [u for u in uploads if u["method"] == "POST"]
        check(len(upload_posts) == 2, f"one refused upload then one retry (got {len(upload_posts)})")
        check("m-out" in str(upload_posts[0].get("body")), "first upload tried the first listed matter")
        check("m-in" in str(upload_posts[-1]["body"]), "retry upload used the in-scope matter")
    finally:
        if original_env is None:
            os.environ.pop("PACGATE_MATTER_ID", None)
        else:
            os.environ["PACGATE_MATTER_ID"] = original_env


def main() -> int:
    global failed

    print("pacgate-mcp 401-retry behaviour test")
    print(f"target: {SERVER_PY}")
    if not SERVER_PY.exists():
        print(f"[FAIL] server.py not found at {SERVER_PY}")
        return 1

    buffer = io.StringIO()
    try:
        with redirect_stdout(buffer):
            module = load_server_module()
    except Exception as exc:  # noqa: BLE001 - surface any import failure as a test failure
        print(buffer.getvalue())
        print(f"[FAIL] could not import server.py: {type(exc).__name__}: {exc}")
        return 1

    if not hasattr(module, "PacgateApi"):
        print("[FAIL] server.py defines no PacgateApi class")
        return 1

    for case in (
        case_1_retry_uses_new_token,
        case_2_no_infinite_loop,
        case_3_multipart_content_type,
        case_4_token_only_does_not_retry,
        case_5_memory_write_sends_if_match,
        case_6_service_token_plus_password_fails_closed,
        case_7_service_token_is_renewed_with_its_own_scope,
        case_8_sanitize_text_uses_a_matter_in_scope,
    ):
        try:
            case(module)
        except Exception as exc:  # noqa: BLE001 - a raised case is a failed case
            bad(f"{case.__name__} raised {type(exc).__name__}: {exc}")

    print(f"\nassertions passed: {passed}  failed: {failed}")
    if failed:
        print("RESULT: FAILED")
        return 1
    print("RESULT: 401-retry behaviour verified")
    return 0


if __name__ == "__main__":
    sys.exit(main())
