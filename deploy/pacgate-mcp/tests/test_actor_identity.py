"""Prove pacgate-mcp acts as the ATTESTED CALLER, and refuses rather than elevates.

WHY THIS EXISTS
===============
pacgate-mcp authenticated to pacgate-api with ONE shared service identity,
`admin@pacgate-law.com`. qm attests the principal behind every `callTool` with
`x-qm-actor` (plus `x-qm-actor-aliases`), but the server ignored it, so connecting
the qm sandbox - which runs as `bridge@pacgate-law.com`, role `attorney` - would
have let attorney-scope code invoke admin-scope tools such as
`pacgate_reset_sanitization` (which un-publishes a document). That is privilege
escalation through an identity-laundering proxy.

These tests pin the four properties that make the fix correct rather than merely
present. A silent fallback to admin would satisfy "an actor header was read" while
reintroducing the defect, so every case also asserts the negative:

  1. `for_actor` authenticates as the GIVEN principal, not the service account;
  2. an unknown actor is REFUSED, and no admin-authenticated client is returned;
  3. with no request context, `current_actor()` is None and `get_client()`
     returns the service account - ordinary deer-flow behaviour is unchanged;
  4. repeated calls by one actor reuse a cached client instead of re-logging in.

The MCP SDK is stubbed when absent (a dev box may not have it installed) and
`httpx` is scripted, so this needs neither pacgate-api nor Docker.

Run: python -m pytest deploy/pacgate-mcp/tests -q
"""

from __future__ import annotations

import importlib.util
import json
import os
import sys
import types
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import httpx
import pytest


def _find_server_py() -> Path:
    """Locate server.py in the repo layout OR inside the container.

    The suite is run two ways: from the repo (`deploy/pacgate-mcp/tests/`) and
    copied into the shipped image so it exercises the module the container
    actually mounts. Those have different parents, so probe explicitly rather
    than assuming one depth. `PACGATE_MCP_SERVER_PY` overrides both.
    """
    override = os.environ.get("PACGATE_MCP_SERVER_PY", "").strip()
    candidates = [Path(override)] if override else []
    here = Path(__file__).resolve()
    # Repo layout: deploy/pacgate-mcp/tests/test_actor_identity.py
    candidates.append(here.parent.parent / "server.py")
    # Container layout: /tmp/tests/test_actor_identity.py with server.py at /app.
    candidates.append(Path("/app/server.py"))
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise RuntimeError(
        "cannot locate the pacgate-mcp server.py; looked in: "
        + ", ".join(str(c) for c in candidates)
    )


SERVER_PY = _find_server_py()

SERVICE_EMAIL = "admin@pacgate-law.com"
BRIDGE_EMAIL = "bridge@pacgate-law.com"
OTHER_EMAIL = "other@pacgate-law.com"


def install_mcp_stub() -> None:
    """Provide just enough `mcp.server.fastmcp` for server.py to import.

    Package modules use `setdefault` so a real SDK, when installed (the shipped
    image has one), is left alone. `FastMCP.get_context` is the only surface
    `current_actor()` needs, and it must behave like the real one outside a
    request: return a Context whose `request_context` raises ValueError.
    """
    for name in ("mcp", "mcp.server"):
        sys.modules.setdefault(name, types.ModuleType(name))

    if "mcp.server.fastmcp" in sys.modules:
        return

    module = types.ModuleType("mcp.server.fastmcp")

    class _FakeContext:
        def __init__(self, request_context: Any = None) -> None:
            self._request_context = request_context

        @property
        def request_context(self) -> Any:
            if self._request_context is None:
                raise ValueError("Context is not available outside of a request")
            return self._request_context

    class _FakeFastMCP:
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            self.request_context = None

        def tool(self, *args: Any, **kwargs: Any):
            def decorator(fn):
                return fn

            return decorator

        def get_context(self) -> _FakeContext:
            return _FakeContext(self.request_context)

        def run(self, *args: Any, **kwargs: Any) -> None:
            pass

    module.FastMCP = _FakeFastMCP
    module.Context = _FakeContext
    sys.modules["mcp.server.fastmcp"] = module


def load_server_module():
    install_mcp_stub()
    spec = importlib.util.spec_from_file_location("pacgate_mcp_server_actor_test", SERVER_PY)
    if spec is None or spec.loader is None:  # pragma: no cover - defensive
        raise RuntimeError(f"cannot load {SERVER_PY}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@dataclass
class _FakeRequest:
    headers: dict[str, str]


class _FakeRequestContext:
    """The shape `current_actor()` reads: `.request.headers`."""

    def __init__(self, headers: dict[str, str]) -> None:
        self.request = _FakeRequest(headers)


class ScriptedTransport(httpx.BaseTransport):
    """Answer `/api/auth/login` from a script and record every attempt."""

    def __init__(self, accepted: dict[str, str]) -> None:
        self.accepted = accepted
        self.logins: list[str] = []

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        if request.url.path != "/api/auth/login":
            return httpx.Response(404, json={"error": "unscripted path"})
        body = json.loads(request.content or b"{}")
        email = str(body.get("email", ""))
        self.logins.append(email)
        token = self.accepted.get(email)
        if token is None:
            return httpx.Response(
                401,
                json={
                    "error": {"code": "unauthorized", "message": "invalid email or password"}
                },
            )
        return httpx.Response(200, json={"token": token})


@pytest.fixture()
def server(monkeypatch):
    module = load_server_module()
    # `ActorUnresolved` must be the documented failure mode, not a bare Exception.
    assert issubclass(module.ActorUnresolved, PermissionError)
    assert module.ACTOR_HEADER == "x-qm-actor"
    assert module.ACTOR_ALIASES_HEADER == "x-qm-actor-aliases"
    assert module.ACTOR_CREDENTIALS_ENV == "PACGATE_MCP_ACTOR_CREDENTIALS"

    monkeypatch.setenv("PACGATE_API_URL", "http://pacgate-api:8080")
    monkeypatch.setenv("PACGATE_API_EMAIL", SERVICE_EMAIL)
    monkeypatch.setenv("PACGATE_API_PASSWORD", "service-secret")
    monkeypatch.setenv("PACGATE_JWT_TOKEN", "")
    monkeypatch.setenv(
        module.ACTOR_CREDENTIALS_ENV, json.dumps({BRIDGE_EMAIL: "bridge-secret"})
    )

    # The module is re-executed per test, so the service client and the actor
    # cache already start empty; this makes that explicit rather than assumed.
    module._client = None
    module._actor_clients.clear()

    # Every client gets the scripted transport instead of a real socket.
    transport = ScriptedTransport(
        {SERVICE_EMAIL: "TOKEN-service", BRIDGE_EMAIL: "TOKEN-bridge"}
    )
    real_client = httpx.Client

    def fake_client(*args: Any, **kwargs: Any) -> httpx.Client:
        kwargs["transport"] = transport
        return real_client(*args, **kwargs)

    monkeypatch.setattr(module.httpx, "Client", fake_client)
    module.transport = transport
    return module


def _use_actor(server, headers: dict[str, str]) -> None:
    """Make `mcp.get_context()` report the given request headers."""
    server.mcp.request_context = _FakeRequestContext(headers)


# ── 1. for_actor authenticates as the given principal ────────────────────────
def test_for_actor_authenticates_as_the_given_principal(server):
    api = server.PacgateApi.for_actor(BRIDGE_EMAIL)

    assert api.email == BRIDGE_EMAIL
    assert api.jwt_token == "TOKEN-bridge"
    assert api.actor == BRIDGE_EMAIL
    # The negative that matters: the service identity was never used.
    assert api.email != SERVICE_EMAIL
    assert api.jwt_token != "TOKEN-service"
    assert server.transport.logins == [BRIDGE_EMAIL]


def test_for_actor_does_not_inherit_the_service_token(server, monkeypatch):
    """An actor client must never start from PACGATE_JWT_TOKEN.

    That variable holds the SERVICE token in the shipped deployment. Inheriting it
    would let an attorney-scope caller issue admin-scope calls without logging in
    at all - the exact laundering this fix removes.
    """
    monkeypatch.setenv("PACGATE_JWT_TOKEN", "TOKEN-service")
    api = server.PacgateApi.for_actor(BRIDGE_EMAIL)

    assert api.jwt_token == "TOKEN-bridge"
    assert server.transport.logins == [BRIDGE_EMAIL]


# ── 2. unknown actor is refused, never elevated ──────────────────────────────
def test_unknown_actor_is_refused_not_elevated(server):
    with pytest.raises(server.ActorUnresolved):
        server.PacgateApi.for_actor("nobody@nowhere.invalid")

    # Nothing authenticated, and in particular no admin client was minted.
    assert "nobody@nowhere.invalid" not in server._actor_clients
    assert all(c.email != SERVICE_EMAIL for c in server._actor_clients.values())


def test_actor_with_no_provisioned_credential_is_refused(server):
    """A well-formed email with no entry in the credential map is still refused.

    The actor id arrives on a request header, so "try logging in as it with the
    service password" would make this server a probe for which emails exist. The
    map is an explicit allow-list.
    """
    with pytest.raises(server.ActorUnresolved):
        server.PacgateApi.for_actor("stranger@pacgate-law.com")

    assert server.transport.logins == []


def test_actor_whose_login_is_rejected_is_refused(server):
    """A provisioned credential that pacgate-api REJECTS must refuse, not fall back."""
    # The scripted transport only answers with a token for emails it accepts, so
    # dropping the entry simulates a rejected password.
    server.transport.accepted.pop(BRIDGE_EMAIL)

    with pytest.raises(server.ActorUnresolved) as excinfo:
        server.PacgateApi.for_actor(BRIDGE_EMAIL)

    assert BRIDGE_EMAIL in str(excinfo.value)
    assert server._actor_clients == {}


def test_get_client_refuses_an_unresolvable_actor_header(server):
    """The refusal must reach the tool boundary, not stop at `for_actor`."""
    _use_actor(server, {server.ACTOR_HEADER: "nobody@nowhere.invalid"})

    with pytest.raises(server.ActorUnresolved):
        server.get_client()

    # The service client was NOT created as a consolation prize.
    assert server._client is None


def test_empty_actor_header_is_refused(server):
    """Present-but-blank is an attested claim that cannot be honoured.

    Treating it as "no actor" would quietly hand out the service account.
    """
    _use_actor(server, {server.ACTOR_HEADER: "   "})

    with pytest.raises(server.ActorUnresolved):
        server.current_actor()


# ── 3. no request context: existing behaviour preserved ──────────────────────
def test_current_actor_is_none_without_a_request_context(server):
    server.mcp.request_context = None
    assert server.current_actor() is None


def test_current_actor_is_none_when_the_header_is_absent(server):
    _use_actor(server, {"some-other-header": "value"})
    assert server.current_actor() is None


def test_get_client_returns_the_service_account_without_an_actor(server):
    """An ordinary deer-flow call (no actor header) behaves exactly as before."""
    server.mcp.request_context = None

    api = server.get_client()

    assert api.email == SERVICE_EMAIL
    assert api.jwt_token == "TOKEN-service"
    assert api.actor is None
    assert server.transport.logins == [SERVICE_EMAIL]
    # And it is the process-wide singleton, so the next call does not re-login.
    assert server.get_client() is api
    assert server.transport.logins == [SERVICE_EMAIL]


def test_get_client_uses_the_actor_when_one_is_attested(server):
    _use_actor(server, {server.ACTOR_HEADER: BRIDGE_EMAIL})

    api = server.get_client()

    assert api.email == BRIDGE_EMAIL
    assert api.jwt_token == "TOKEN-bridge"
    # The service singleton was never instantiated.
    assert server._client is None


# ── 4. actor clients are cached ──────────────────────────────────────────────
def test_actor_clients_are_cached_not_re_logged_in(server):
    _use_actor(server, {server.ACTOR_HEADER: BRIDGE_EMAIL})

    first = server.get_client()
    second = server.get_client()
    third = server.get_client()

    assert first is second is third
    assert server.transport.logins == [BRIDGE_EMAIL], "logged in more than once"


def test_cache_is_keyed_per_actor(server, monkeypatch):
    """Two callers get two clients; neither reuses the other's token."""
    monkeypatch.setenv(
        server.ACTOR_CREDENTIALS_ENV,
        json.dumps({BRIDGE_EMAIL: "bridge-secret", OTHER_EMAIL: "other-secret"}),
    )
    server.transport.accepted[OTHER_EMAIL] = "TOKEN-other"

    _use_actor(server, {server.ACTOR_HEADER: BRIDGE_EMAIL})
    bridge = server.get_client()
    _use_actor(server, {server.ACTOR_HEADER: OTHER_EMAIL})
    other = server.get_client()

    assert bridge is not other
    assert bridge.jwt_token == "TOKEN-bridge"
    assert other.jwt_token == "TOKEN-other"
    assert sorted(server.transport.logins) == sorted([BRIDGE_EMAIL, OTHER_EMAIL])


# ── 5. aliases are tried in order ────────────────────────────────────────────
def test_aliases_are_tried_after_the_primary_actor(server):
    aliases = ["no-such-alias@pacgate-law.com", BRIDGE_EMAIL]

    api = server.PacgateApi.for_actor("person-id-1234", aliases=aliases)

    assert api.email == BRIDGE_EMAIL
    assert api.jwt_token == "TOKEN-bridge"
    # Primary first, then aliases in order, stopping at the first success.
    assert server.transport.logins == [BRIDGE_EMAIL]


def test_alias_header_is_parsed_and_cached_under_the_primary_id(server):
    _use_actor(
        server,
        {
            server.ACTOR_HEADER: "person-id-1234",
            server.ACTOR_ALIASES_HEADER: json.dumps(["missing@x.invalid", BRIDGE_EMAIL]),
        },
    )

    assert server.current_actor() == "person-id-1234"
    assert server.current_actor_aliases() == ["missing@x.invalid", BRIDGE_EMAIL]

    api = server.get_client()
    assert api.email == BRIDGE_EMAIL
    assert "person-id-1234" in server._actor_clients
    # A second call resolves from the cache: one login for the whole session.
    assert server.get_client() is api
    assert server.transport.logins == [BRIDGE_EMAIL]


def test_malformed_alias_header_does_not_fail_the_call(server):
    """Aliases only widen resolution; a broken list must not break a valid call."""
    _use_actor(
        server,
        {server.ACTOR_HEADER: BRIDGE_EMAIL, server.ACTOR_ALIASES_HEADER: "not json"},
    )

    assert server.current_actor_aliases() == []
    assert server.get_client().email == BRIDGE_EMAIL


# ─────────────────────────────────────────────────────────────────────────────
# Scoped service tokens: the qm-worker path
# ─────────────────────────────────────────────────────────────────────────────
#
# WHY THESE EXIST (design note 2026-12-01, section 1).
#
# qm runs a team of workers. Giving each one a pacgate-api password would put N
# passwords in one env var, grant no scope, and make revocation a password change.
# A scoped service token bounds authority by construction: an explicit matter
# allow-list and an 8-hour expiry, minted by a pacgate admin.
#
# The property that matters most is the one these tests pin: a token must make the
# actor work WITHOUT a password, and it must not weaken the refusal for an actor
# that has neither.


def test_actor_with_a_service_token_needs_no_password(server, monkeypatch):
    """A token-only actor must authenticate, and must NOT hit the login endpoint.

    This is the whole point of the mechanism: authority from a token instead of a
    password this server would otherwise have to store per worker.
    """
    monkeypatch.setenv(server.ACTOR_TOKENS_ENV, json.dumps({BRIDGE_EMAIL: "SCOPED-TOKEN"}))
    # Remove the password so the ONLY credential available is the token.
    monkeypatch.setenv(server.ACTOR_CREDENTIALS_ENV, "")

    client = server.PacgateApi.for_actor(BRIDGE_EMAIL)

    assert client.jwt_token == "SCOPED-TOKEN"
    assert client.email == BRIDGE_EMAIL
    assert server.transport.logins == [], (
        "a token-only actor must not log in; a login here means the password path "
        "was taken with an empty password"
    )


def test_a_service_token_wins_over_a_password_for_the_same_actor(server, monkeypatch):
    """Migrating an operator to tokens must not require deleting the password.

    The fixture already provisions a password for BRIDGE_EMAIL. Adding a token must
    switch that actor to the scoped path immediately, or an operator who forgets to
    remove the password silently keeps the unbounded credential in force.
    """
    monkeypatch.setenv(server.ACTOR_TOKENS_ENV, json.dumps({BRIDGE_EMAIL: "SCOPED-TOKEN"}))

    client = server.PacgateApi.for_actor(BRIDGE_EMAIL)

    assert client.jwt_token == "SCOPED-TOKEN"
    assert server.transport.logins == []


def test_the_token_map_is_case_insensitive_on_the_actor(server, monkeypatch):
    """pacgate-api lowercases addresses, so a case variant is the same principal."""
    monkeypatch.setenv(server.ACTOR_TOKENS_ENV, json.dumps({BRIDGE_EMAIL.upper(): "SCOPED-TOKEN"}))
    monkeypatch.setenv(server.ACTOR_CREDENTIALS_ENV, "")

    client = server.PacgateApi.for_actor(BRIDGE_EMAIL)

    assert client.jwt_token == "SCOPED-TOKEN"


def test_a_malformed_token_map_refuses_rather_than_falling_back(server, monkeypatch):
    """A broken token map must not silently re-enable the password path.

    Failing closed is the policy for every other credential input here; an operator
    who fat-fingers the JSON should get refusals they can see, not an actor quietly
    authenticated by a credential they thought they had migrated away from.
    """
    monkeypatch.setenv(server.ACTOR_TOKENS_ENV, "{not json")
    monkeypatch.setenv(server.ACTOR_CREDENTIALS_ENV, "")

    with pytest.raises(server.ActorUnresolved):
        server.PacgateApi.for_actor(BRIDGE_EMAIL)

    assert server._actor_clients == {}


def test_an_actor_with_neither_a_token_nor_a_password_is_still_refused(server, monkeypatch):
    """The refusal must survive the new mechanism.

    Adding a second credential source must not turn 'unknown actor' into 'service
    account'. This is the privilege-escalation shape the whole module guards.
    """
    monkeypatch.setenv(server.ACTOR_TOKENS_ENV, json.dumps({BRIDGE_EMAIL: "SCOPED-TOKEN"}))
    monkeypatch.setenv(server.ACTOR_CREDENTIALS_ENV, "")

    with pytest.raises(server.ActorUnresolved):
        server.PacgateApi.for_actor("stranger@pacgate-law.com")

    assert server._actor_clients == {}
    assert all(c.email != SERVICE_EMAIL for c in server._actor_clients.values())

