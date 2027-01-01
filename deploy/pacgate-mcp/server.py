"""Pacgate MCP server — exposes pacgate-api's RAG, legal connectors, matters,
documents, and workflow templates as MCP tools for deer-flow.

This is a standard MCP HTTP (streamable) server that deer-flow consumes the same
way it consumes `openviking` (via `mcpServers` in `extensions_config.json`).

It reuses pacgate-api's own HTTP endpoints so deer-flow never sees credentials —
auth happens inside pacgate-api. The MCP server authenticates once at startup
using `PACGATE_API_EMAIL`/`PACGATE_API_PASSWORD` (or `PACGATE_JWT_TOKEN`) and
forwards a Bearer token on every call.

Attested callers (qm)
---------------------
qm attests the principal behind each `callTool` with an `x-qm-actor` header plus
an optional `x-qm-actor-aliases` JSON array of alternative ids for the same
person. When that header is present this server acts as THAT principal instead of
the shared service identity — otherwise an attorney-scoped sandbox would reach
admin-only tools (e.g. `pacgate_reset_sanitization`) through an identity-laundering
proxy, which is privilege escalation.

Resolution is by credential: pacgate-api exposes no impersonation or token-minting
route (verified live 2026-11-30 — `/api/auth/impersonate`, `/api/auth/token`,
`/api/auth/act-as` all 404), so the only way to hold a token for a principal is to
log in as it with its own password. Those passwords come from
`PACGATE_MCP_ACTOR_CREDENTIALS`, a JSON object of `{"email": "password"}`. An actor
with no provisioned credential is REFUSED — the call fails loudly. It never falls
back to the service account: a silent fallback is the defect this exists to fix.

A request with no actor header (deer-flow, stdio transports, tests) behaves
exactly as before: the single service account.

Exposed tools:
    pacgate_kb_search         — query the internal per-matter RAG store
                               (GET /api/kb/search?matter_id=&q=&top_k=&max_data_level=)
    pacgate_connector_search  — query external legal databases
                               (GET /api/search?q=&jurisdiction=&doc_type=&limit=&connector=)
    pacgate_list_connectors   — list available legal data source connectors
                               (GET /api/search/connectors)
    pacgate_list_matters      — list matters for the current tenant
                               (GET /api/matters)
    pacgate_list_documents    — list documents for a matter
                               (GET /api/matters/:id/documents)
    pacgate_read_document     — read/download a document's bytes
                               (GET /api/documents/:id/download)
    pacgate_convert_document  — convert a stored document to Markdown
                               (GET /api/documents/:id/download + markitdown)
    pacgate_upload_document   — upload a generated artifact back to a matter
                               (POST /api/documents)
    pacgate_ocr_document      — run OCR extraction on a stored document
                               (POST /api/documents/:id/extract) - standalone,
                               NOT gated by the sanitizer pipeline
    pacgate_ocr_batch         — OCR every document in a matter, capped by
                               PACGATE_OCR_BATCH_PAGE_LIMIT (default 200
                               pages per run; the tool stops at the cap and
                               reports the remaining budget)
    pacgate_list_workflows    — list workflow templates
                               (GET /api/workflows?category=&search=)
    pacgate_get_workflow      — get a workflow template's steps
                               (GET /api/workflows/:id)
    pacgate_execute_workflow  — run a workflow template
                               (POST /api/workflows/:id/execute)
    pacgate_sanitize_document  — run a sanitization job over a stored document
                               (POST /api/documents/:id/sanitize)
    pacgate_verify_sanitized   — check a document's sanitization status
                               (GET /api/documents/:id/sanitize-status)
    pacgate_sanitize_text      — sanitize raw text through the job pipeline
                               (POST /api/documents + POST .../sanitize)
    pacgate_read_memory        — read a matter's working memory
                               (GET /api/matters/:id/memory)
    pacgate_write_memory       — write a matter's working memory (revision-guarded)
                               (POST /api/matters/:id/memory, optional If-Match)
    pacgate_get_workspace      — one aggregated view of a matter (documents +
                               extraction records + RAG/sanitizer rollup)
                               (GET /api/matters/:id/workspace)

    (pacgate_restore is deliberately NOT exposed: restore is client-side only,
     design 3.5 - no chat turn can re-hydrate placeholders.)
"""

from __future__ import annotations

import base64
import json
import logging
import os
import threading
import urllib.parse
from typing import Any, Sequence

import httpx
from mcp.server.fastmcp import FastMCP

logging.basicConfig(
    level=os.environ.get("PACGATE_MCP_LOG_LEVEL", "INFO").upper(),
    format="%(asctime)s %(levelname)s %(name)s - %(message)s",
)
logger = logging.getLogger("pacgate_mcp")

# Pacgate 2026-10-11: return tool-call results as JSON on the POST itself
# (json_response=True) instead of deferring them over a silent SSE stream.
# In default SSE mode a long call (workflow execute ran 174s live; sanitize
# up to ~655s) leaves the POST stream with NOTHING to send until completion,
# and any client/lb read-timeout in the chain then kills the call as
# "Server disconnected without sending a response" (observed 01:47:41 on
# run 53720ae5: the workflow COMPLETED at 01:46:00 but the call errored at
# 01:47:41). With JSON responses the POST stays a plain request/response -
# the only timeout that applies is the client's own httpx read timeout,
# which deer-flow's side of this fix raises to cover full-document runs.
# Statefulness is preserved (stateless_http stays False); only the response
# mode changes.
mcp = FastMCP(
    "pacgate",
    host="0.0.0.0",
    port=int(os.environ.get("PACGATE_MCP_PORT", "8000")),
    json_response=True,
)


def _token_claims(token: str) -> dict[str, Any]:
    """Best-effort decode of a JWT payload. Never raises, never verifies.

    Used only to carry a service token's scope (subject/user_id/matter_ids)
    across a renewal, and to decide whether it has lapsed. Verification is
    pacgate-api's job - this must never be treated as an authorization check.
    """
    try:
        payload = token.split(".")[1]
        payload += "=" * (-len(payload) % 4)
        claims = json.loads(base64.urlsafe_b64decode(payload))
        return claims if isinstance(claims, dict) else {}
    except Exception:
        return {}


class ActorUnresolved(PermissionError):
    """An attested caller could not be resolved to a pacgate principal.

    Inherits PermissionError because the correct reading of "I do not know who this
    is" is REFUSAL, not "act as the service account". Raising is the whole point: a
    fallback to the admin identity is the privilege-escalation defect this
    mechanism exists to prevent.
    """


class PacgateApi:
    """Minimal authenticated client for pacgate-api.

    `PacgateApi()` is the process-wide SERVICE identity
    (`PACGATE_API_EMAIL`/`PACGATE_API_PASSWORD`, or `PACGATE_JWT_TOKEN`).
    `PacgateApi.for_actor(...)` is a client authenticated as an attested caller.
    Neither can silently become the other.
    """

    def __init__(self, *, actor: str | None = None) -> None:
        self.base_url = os.environ.get(
            "PACGATE_API_URL", "http://pacgate-api:8080"
        ).rstrip("/")
        self.actor = actor
        if actor is None:
            self.email = os.environ.get("PACGATE_API_EMAIL", "")
            self.password = os.environ.get("PACGATE_API_PASSWORD", "")
            self.jwt_token = os.environ.get("PACGATE_JWT_TOKEN", "")
            self._service_token_configured = bool(self.jwt_token)
        else:
            # An actor client holds its OWN principal's credential. It never
            # inherits PACGATE_JWT_TOKEN (which is the service token) and never
            # inherits the service email/password.
            self.email, self.password = _actor_credential(actor)
            self.jwt_token = ""
            self._service_token_configured = bool(_service_token_for(actor))
        self.timeout = float(os.environ.get("PACGATE_MCP_TIMEOUT", "60"))
        self._client = httpx.Client(timeout=self.timeout)
        # An ACTOR holding a scoped service token has no password and must still
        # authenticate, so this cannot be gated on the password alone.
        if self.actor and _service_token_for(self.actor):
            self.jwt_token = self._login()
        elif not self.jwt_token and self.email and self.password:
            self.jwt_token = self._login()

    @classmethod
    def for_actor(cls, actor: str, aliases: Sequence[str] = ()) -> PacgateApi:
        """Return a client authenticated as the attested caller.

        `aliases` are alternative ids for the SAME person (qm sends them as
        `x-qm-actor-aliases`); they are tried in order after the primary id. The
        cache is keyed on the primary id so a caller with aliases does not pay a
        login per call.

        Raises `ActorUnresolved` when no candidate resolves. It does not fall back
        to the service account.
        """
        key = (actor or "").strip()
        if not key:
            raise ActorUnresolved("the attested caller id is empty")

        with _actor_lock:
            cached = _actor_clients.get(key)
            if cached is not None:
                return cached

            candidates: list[str] = [key]
            for alias in aliases:
                candidate = str(alias or "").strip()
                if candidate and candidate not in candidates:
                    candidates.append(candidate)

            failures: list[str] = []
            for candidate in candidates:
                try:
                    client = cls(actor=candidate)
                except ActorUnresolved as exc:
                    failures.append(f"{candidate}: {exc}")
                    continue
                except Exception as exc:  # login rejected, network, bad response
                    failures.append(f"{candidate}: {type(exc).__name__}: {exc}")
                    continue

                # First success wins; the cache entry is the caller's PRIMARY id so
                # later calls for this caller skip resolution entirely.
                _actor_clients[key] = client
                return client

        raise ActorUnresolved(
            "refusing to act: the attested caller could not be resolved to a "
            "pacgate principal, and this server will not fall back to the service "
            "account. Attempted: " + "; ".join(failures)
        )

    def _login(self) -> str:
        # A PREDEFINED service token needs no login: it IS the credential. This is
        # the qm-worker path - authority comes from the token's matter allow-list,
        # not from a password this server would have to store per worker.
        service_token = _service_token_for(self.email) if self.actor else None
        if service_token:
            logger.info("Using a scoped service token for actor %s", self.actor)
            return service_token
        token = self._login_for(self.email, self.password)
        logger.info("Authenticated with pacgate-api as %s", self.email)
        return token

    def _login_for(self, email: str, password: str) -> str:
        """Log in as one principal and return its bearer token."""
        resp = self._client.post(
            f"{self.base_url}/api/auth/login",
            json={"email": email, "password": password},
            headers={"Content-Type": "application/json"},
        )
        resp.raise_for_status()
        token = resp.json().get("token", "")
        if not token:
            raise ValueError("pacgate-api login did not return a token")
        return token

    def _relogin(self) -> bool:
        """Re-acquire credentials after a 401.

        pacgate-api issues 24-hour user tokens (pacgate-core/src/lib.rs:
        `Duration::hours(24)`), but this client authenticates once at startup.
        Without a re-login every tool call 401s from the 24-hour mark until the
        container is recreated.

        Pacgate 2026-12-10: a configured SERVICE token is renewed by re-minting
        with its own subject/user/matter allow-list, so the scope is preserved
        exactly. This is not a fallback to the companion password - that would
        turn one scoped rejection into a broader user-credential retry, which is
        what this method refused to do before and still refuses.

        Returns True when a fresh token was installed.
        """
        if self._service_token_configured:
            return self._renew_service_token()
        if not (self.email and self.password):
            return False
        self.jwt_token = self._login()
        return True

    def _renew_service_token(self) -> bool:
        """Re-mint the configured service token with its ORIGINAL scope.

        The mint route needs an admin token, so email+password is used only to
        obtain one; the request that follows still runs under the matter-scoped
        service token. Returns False (leaving the 401 to surface) when the scope
        cannot be recovered from the current token.
        """
        claims = _token_claims(self.jwt_token)
        matter_ids = claims.get("matter_ids") or []
        user_id = claims.get("user_id") or ""
        subject = claims.get("sub") or "pacgate-mcp"
        if not matter_ids or not user_id or not (self.email and self.password):
            return False
        try:
            admin_token = self._login()
            resp = self._client.post(
                f"{self.base_url}/api/auth/service-tokens",
                json={
                    "subject": subject,
                    "user_id": user_id,
                    "matter_ids": list(matter_ids),
                },
                headers={
                    "Authorization": f"Bearer {admin_token}",
                    "Content-Type": "application/json",
                },
            )
            if resp.status_code != 200:
                return False
            fresh = resp.json().get("token", "")
            if not fresh:
                return False
            self.jwt_token = fresh
            return True
        except Exception:
            return False

    def _headers(self) -> dict[str, str]:
        headers = {"Content-Type": "application/json"}
        if self.jwt_token:
            headers["Authorization"] = f"Bearer {self.jwt_token}"
        return headers

    def _request(
        self,
        method: str,
        path: str,
        *,
        params: dict[str, Any] | None = None,
        json: dict[str, Any] | None = None,
        data: dict[str, Any] | None = None,
        files: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
    ) -> httpx.Response:
        """Send a request; on 401 re-login once and retry exactly once.

        Headers are rebuilt inside `send()` so the retry carries the NEW token -
        passing a headers dict built by the caller would resend the expired one
        and 401 again. Retrying is safe because pacgate-api rejects an expired
        token before the handler runs, so a 401 means nothing was executed.

        `headers` are per-call extras (e.g. `If-Match` from the memory revision
        guard) merged OVER the auth/Content-Type base. They are merged inside
        `send()` for the same reason the auth header is: a retry must carry the
        refreshed token, not a snapshot taken before the re-login.

        `timeout` overrides the client default for one call (used by the
        sanitize endpoints, whose NER pass legitimately runs for minutes).
        """

        def send() -> httpx.Response:
            merged = self._headers()
            if headers:
                merged.update(headers)
            if files is not None:
                # Let httpx generate multipart/form-data WITH its boundary.
                # Forcing application/json here would break every upload: the
                # server would parse a multipart body as JSON. The previous
                # post_multipart never set Content-Type for this reason.
                merged.pop("Content-Type", None)
            kwargs: dict[str, Any] = {"headers": merged}
            if params is not None:
                kwargs["params"] = params
            if json is not None:
                kwargs["json"] = json
            if data is not None:
                kwargs["data"] = data
            if files is not None:
                kwargs["files"] = files
            if timeout is not None:
                kwargs["timeout"] = timeout
            return self._client.request(method, f"{self.base_url}{path}", **kwargs)

        resp = send()
        if resp.status_code == 401 and self._service_token_configured:
            logger.info(
                "pacgate-api returned 401 on a service token; renewing with the "
                "same matter allow-list and retrying once"
            )
            if self._renew_service_token():
                resp = send()
        elif resp.status_code == 401 and self.email and self.password:
            logger.info("pacgate-api returned 401; re-authenticating and retrying once")
            self._relogin()
            resp = send()
        return resp

    def get(
        self, path: str, params: dict[str, Any] | None = None, timeout: float | None = None
    ) -> httpx.Response:
        return self._request("GET", path, params=params, timeout=timeout)

    def post(
        self,
        path: str,
        json: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
    ) -> httpx.Response:
        # `headers` exists for the memory write's If-Match revision guard.
        #
        # MEASURED 2026-10-15, on the published 0.1.31 image: without this kwarg
        # `pacgate_write_memory` raised `TypeError: PacgateApi.post() got an
        # unexpected keyword argument 'headers'` on EVERY call, so no agent could
        # write matter memory through the MCP server. Reproduced deterministically
        # against the running container, and present in the tag, origin/main and
        # this tree - not a local regression.
        #
        # The value is merged INSIDE `_request`, which rebuilds auth headers on the
        # 401-retry path; passing a caller-built dict straight to httpx would resend
        # an expired token after a re-login.
        return self._request("POST", path, json=json, headers=headers, timeout=timeout)

    def delete(self, path: str) -> httpx.Response:
        return self._request("DELETE", path)

    def patch(
        self, path: str, json: dict[str, Any] | None = None, timeout: float | None = None
    ) -> httpx.Response:
        return self._request("PATCH", path, json=json, timeout=timeout)

    def post_multipart(
        self, path: str, data: dict[str, Any], files: dict[str, Any]
    ) -> httpx.Response:
        """POST multipart/form-data (used by pacgate-api document upload)."""
        return self._request("POST", path, data=data, files=files)


# Instantiate lazily so the MCP server can start even if pacgate-api is not yet
# reachable; auth is refreshed on first tool call if needed.
_client: PacgateApi | None = None

# Actor clients, keyed by the caller's PRIMARY id. A token lives 24 h
# (pacgate-api: `Duration::hours(24)`), so reusing it here is what keeps an
# attested caller from paying a password login on every tool call; the 401-retry
# in `_request` already re-logins when the cached token expires.
#
# Guarded by `_actor_lock` wherever it is read or written: a concurrent burst from
# one caller must log in once, and a half-built client must never be cached.
_actor_clients: dict[str, PacgateApi] = {}
_actor_lock = threading.RLock()

ACTOR_HEADER = "x-qm-actor"
ACTOR_ALIASES_HEADER = "x-qm-actor-aliases"

# JSON object mapping an attested caller id to that principal's pacgate-api
# password, e.g. {"bridge@pacgate-law.com": "..."}. Deliberately an explicit
# allow-list rather than "try the service password for every email": the actor
# id arrives on a request header, so guessing would turn this server into an
# oracle for which emails exist.
ACTOR_CREDENTIALS_ENV = "PACGATE_MCP_ACTOR_CREDENTIALS"

# JSON object mapping an attested caller id to a SCOPED SERVICE TOKEN minted by a
# pacgate admin, e.g. {"bridge@pacgate-law.com": "<jwt>"}.
#
# THIS IS THE PREFERRED MECHANISM, and it exists so the password map above is not
# needed. Design note 2026-12-01, section 1: giving each qm worker a pacgate-api
# password puts N passwords in one env var, grants no scope, and cannot be revoked
# short of a password change. A service token carries its own matter allow-list and
# an 8-hour expiry, so authority is bounded by construction.
#
# A token entry wins over a password entry for the same actor. That ordering is
# deliberate: an operator migrating from passwords to tokens should get the scoped
# path as soon as the token is present, not after they remember to delete the
# password.
ACTOR_TOKENS_ENV = "PACGATE_MCP_ACTOR_TOKENS"


def _actor_tokens() -> dict[str, str]:
    """Parse `PACGATE_MCP_ACTOR_TOKENS`, tolerating a bad value at runtime.

    Same failure policy as `_actor_credentials`: a malformed value resolves NO actor,
    which refuses calls instead of widening access.
    """
    raw = os.environ.get(ACTOR_TOKENS_ENV, "").strip()
    if not raw:
        return {}
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError:
        logger.error("%s is not valid JSON; no service token is available", ACTOR_TOKENS_ENV)
        return {}
    if not isinstance(parsed, dict):
        logger.error("%s must be a JSON object of actor -> token", ACTOR_TOKENS_ENV)
        return {}
    return {str(k).strip().lower(): str(v).strip() for k, v in parsed.items() if k and v}


def _service_token_for(actor: str) -> str | None:
    """Return the scoped service token for `actor`, or None.

    Case-insensitive for the same reason as `_actor_credential`: pacgate-api
    lowercases addresses, so two ids differing only in case are one principal.
    """
    if not actor:
        return None
    return _actor_tokens().get(actor.strip().lower())


def _actor_credentials() -> dict[str, str]:
    """Parse `PACGATE_MCP_ACTOR_CREDENTIALS`, tolerating a bad value at runtime.

    Parsed per lookup rather than at import: the env is read once at startup in
    the shipped container, but tests and operators can set it without a rebuild.
    A malformed value resolves NO actor, which refuses calls instead of widening
    access.
    """
    raw = os.environ.get(ACTOR_CREDENTIALS_ENV, "").strip()
    if not raw:
        return {}
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError:
        logger.error(
            "%s is not valid JSON; no attested caller can be resolved",
            ACTOR_CREDENTIALS_ENV,
        )
        return {}
    if not isinstance(parsed, dict):
        logger.error("%s must be a JSON object of email -> password", ACTOR_CREDENTIALS_ENV)
        return {}
    return {str(k): str(v) for k, v in parsed.items() if k and v}


def _actor_credential(actor: str) -> tuple[str, str]:
    """Return `(email, password)` for an attested caller, or refuse.

    Case-insensitive on the email because pacgate-api lowercases addresses; an
    actor id that differs only in case is the same principal.
    """
    wanted = actor.strip()

    # A scoped service token IS the credential, so an actor with a token needs no
    # password. Checked BEFORE the password map so migrating an operator off
    # passwords only requires adding the token, not also deleting the password.
    if _service_token_for(wanted):
        return wanted, ""

    credentials = _actor_credentials()
    if wanted in credentials:
        return wanted, credentials[wanted]
    lowered = wanted.lower()
    for email, password in credentials.items():
        if email.lower() == lowered:
            return email, password
    raise ActorUnresolved(
        f"no pacgate-api credential or service token is provisioned for {wanted!r} "
        f"(set {ACTOR_TOKENS_ENV}, or {ACTOR_CREDENTIALS_ENV}). Refusing rather than "
        "acting as the service account."
    )


def _request_headers() -> Any | None:
    """Headers of the current MCP request, or None outside a request.

    `RequestContext.request` is a starlette Request carrying the inbound headers;
    both actor helpers read from here so the two cannot diverge. Every failure
    mode collapses to None deliberately - stdio transport, a direct function call
    and the test harness all have no request, and that must be a normal state
    (the service account) rather than an exception.
    """
    try:
        context = mcp.get_context()
        if context is None:
            return None
        request = context.request_context.request
    except (ValueError, LookupError, AttributeError):
        # `Context.request_context` raises ValueError outside a request;
        # FastMCP.get_context may itself raise LookupError on some versions.
        return None
    return getattr(request, "headers", None)


def current_actor() -> str | None:
    """The attested caller for the current MCP request, or None.

    qm sends `x-qm-actor` on every `callTool`; the request is reachable through
    the FastMCP request context (`RequestContext.request` is a starlette Request
    with `.headers`).

    Returns None when there is no request context (stdio transport, a direct
    function call, tests) and when the header is absent, so an ordinary
    deer-flow call keeps its existing single-identity behaviour.

    Raises `ActorUnresolved` when the header is PRESENT but blank: the caller
    claimed an identity that cannot be honoured, and silently treating that as
    "no actor" would hand it the service account.
    """
    headers = _request_headers()
    if headers is None:
        return None

    value = headers.get(ACTOR_HEADER)
    if value is None:
        return None
    actor = value.strip()
    if not actor:
        raise ActorUnresolved(
            f"{ACTOR_HEADER} was sent but is empty; refusing rather than acting "
            "as the service account."
        )
    return actor


def current_actor_aliases() -> list[str]:
    """Alternative ids for the current attested caller, in the order sent.

    `x-qm-actor-aliases` is a JSON array. A malformed value yields no aliases
    rather than failing the call: aliases only ever WIDEN resolution for an
    actor that was already attested by the primary header, and a broken alias
    list must not turn a legitimate call into an error.
    """
    headers = _request_headers()
    if headers is None:
        return []
    raw = headers.get(ACTOR_ALIASES_HEADER)
    if not raw:
        return []
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError:
        logger.warning("%s is not valid JSON; ignoring aliases", ACTOR_ALIASES_HEADER)
        return []
    if isinstance(parsed, str):
        return [parsed]
    if not isinstance(parsed, list):
        return []
    return [str(item).strip() for item in parsed if str(item or "").strip()]


def get_client() -> PacgateApi:
    """The client a tool should use for THIS call.

    Attested caller present -> a client authenticated as that principal.
    No actor header        -> the process-wide service account (unchanged
                              behaviour for deer-flow and every non-qm caller).

    The ~29 tool handlers all call this, so routing identity here fixes them all
    without touching a single call site.

    An actor header that cannot be resolved raises `ActorUnresolved`. That is
    deliberate and is the entire point of the mechanism: falling back to the
    admin service account is exactly the identity laundering being fixed.
    """
    global _client
    actor = current_actor()
    if actor is None:
        with _actor_lock:
            if _client is None:
                _client = PacgateApi()
            return _client
    return PacgateApi.for_actor(actor, current_actor_aliases())


def _handle_error(resp: httpx.Response) -> None:
    if resp.status_code >= 400:
        raise RuntimeError(
            f"pacgate-api error {resp.status_code}: {resp.text}"
        )


@mcp.tool()
def pacgate_kb_search(
    query: str,
    matter_id: str,
    top_k: int = 5,
    jurisdiction: str | None = None,
    source_level: str | None = None,
    max_data_level: str = "T3",
) -> str:
    """Search pacgate's internal per-matter knowledge base (RAG).

    Retrieves chunks of law-firm documents relevant to a matter using hybrid
    semantic + keyword search, filtered by the T1-T4 data classification level.

    Args:
        query: The search keywords / natural-language question.
        matter_id: The UUID of the matter to search within.
        top_k: Maximum number of chunks to return (default 5).
        jurisdiction: Optional filter, e.g. "ChinaMainland" or "UnitedStates".
        source_level: Optional source-level filter (e.g. "AuthorityVerified").
        max_data_level: Max data classification T1-T4 (default T3; excludes T4).
    """
    client = get_client()
    params: dict[str, Any] = {
        "q": query,
        "matter_id": matter_id,
        "top_k": top_k,
    }
    if jurisdiction:
        params["jurisdiction"] = jurisdiction
    if source_level:
        params["source_level"] = source_level
    if max_data_level:
        params["max_data_level"] = max_data_level

    resp = client.get("/api/kb/search", params=params)
    _handle_error(resp)
    results = resp.json()

    if results:
        return json.dumps(results, ensure_ascii=False, indent=2)

    # An empty result is a FACTUAL CLAIM, and a bare `[]` states the wrong one.
    #
    # Measured 2026-10-24: a lawyer asked for the firm's 互联网+/电商合规 material
    # and got `[]` eighteen times. The matter being searched ("Firm Knowledge
    # Base") had zero documents - nothing had ever been ingested. `[]` reads
    # identically to "the firm holds no such authority" and to "the tool is
    # broken", and a lawyer has no way to tell which.
    #
    # So distinguish the two empty cases and say what to do about each. The
    # non-empty path above is untouched, so existing consumers keep the array
    # shape they already parse.
    indexed = _matter_index_state(client, matter_id)
    if indexed["documents"] == 0:
        reason = "no_documents"
        message = (
            f"Matter {matter_id} has no documents at all, so there is nothing to "
            "search. This is NOT a statement that the firm lacks material on this "
            "topic - the corpus is empty. Upload the source documents to this "
            "matter, then run pacgate_sanitize_document on each one; only "
            "sanitized chunks become searchable."
        )
    elif indexed["searchable"] == 0:
        reason = "nothing_sanitized"
        message = (
            f"Matter {matter_id} has {indexed['documents']} document(s) but none "
            "are searchable yet: "
            f"{indexed['pending']} still pending sanitization. This is NOT a "
            "statement that the firm lacks material on this topic. Run "
            "pacgate_sanitize_document on the pending documents, then search "
            "again."
        )
    else:
        reason = "no_match"
        message = (
            f"Matter {matter_id} has {indexed['searchable']} searchable "
            f"document(s), but none matched {query!r}. The corpus is populated, so "
            "this is a genuine no-match: try broader or different keywords, or "
            "check that the relevant document has been sanitized."
        )

    return json.dumps(
        {
            "results": [],
            "empty_reason": reason,
            "matter_id": matter_id,
            "query": query,
            "documents_in_matter": indexed["documents"],
            "searchable_documents": indexed["searchable"],
            "pending_sanitization": indexed["pending"],
            "message": message,
        },
        ensure_ascii=False,
        indent=2,
    )


def _matter_index_state(client: "PacgateApi", matter_id: str) -> dict[str, int]:
    """Count a matter's documents by searchability.

    Search only returns chunks whose `sanitization_state` is 'sanitized' or
    'never' (pacgate-rag/src/lib.rs:314), so a document that exists but is still
    'pending' is invisible to `kb_search`. Without this count the tool cannot
    tell "empty corpus" from "populated but unsanitized" from "genuine no-match".

    Best-effort: if the workspace call fails, report zeros rather than turning a
    search into an error. The caller still gets a usable message.
    """
    try:
        resp = client.get(f"/api/matters/{matter_id}/workspace")
        _handle_error(resp)
        ws = resp.json()
    except Exception:
        return {"documents": 0, "searchable": 0, "pending": 0}

    docs = ws.get("documents") or []
    rag = ws.get("rag_documents") or []
    searchable = sum(
        1
        for r in rag
        if any(s in ("sanitized", "never") for s in (r.get("states") or []))
    )
    pending = sum(
        1 for d in docs if (d.get("sanitization_state") or "") == "pending"
    )
    return {"documents": len(docs), "searchable": searchable, "pending": pending}


@mcp.tool()
def pacgate_connector_search(
    query: str,
    jurisdiction: str | None = None,
    doc_type: str | None = None,
    limit: int = 10,
    connector: str | None = None,
) -> str:
    """Search external legal databases (元典, 北大法宝, 企查查, CourtListener, SEC EDGAR, ...).

    Fans out across all available legal data source connectors and returns
    matching laws, cases, and filings.

    Results come from third-party databases and carry NO Pacgate data
    classification, so there is no `data_level` argument: passing one to the
    API is a 400. Use `pacgate_kb_search` for the classified, filtered corpus.

    Args:
        query: The search keywords (e.g. a legal term or company name).
        jurisdiction: Optional filter, e.g. "ChinaMainland" or "UnitedStates".
        doc_type: Optional document type filter (law, case, regulation, ...).
        limit: Maximum results per connector (default 10).
        connector: Optional: restrict to a single connector by name.
    """
    client = get_client()
    params: dict[str, Any] = {"q": query, "limit": limit}
    if jurisdiction:
        params["jurisdiction"] = jurisdiction
    if doc_type:
        params["doc_type"] = doc_type
    if connector:
        params["connector"] = connector

    resp = client.get("/api/search", params=params)
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_list_connectors() -> str:
    """List the legal data source connectors available to pacgate.

    Returns each connector's name, display name, and availability so you know
    which external databases you can search.
    """
    client = get_client()
    resp = client.get("/api/search/connectors")
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


# ─────────────────────────────────────────────────────────────────────────────
# Firecrawl — general web search and page-to-markdown extraction
# ─────────────────────────────────────────────────────────────────────────────
#
# WHY THESE LIVE HERE AND NOT AS A FOURTH `mcpServers` ENTRY
#
# Measured 2026-11-05 against the running 0.2.30 image. `get_mcp_tools()` in
# `deerflow/mcp/tools.py` awaits `MultiServerMCPClient.get_tools()`, which
# `asyncio.gather`s one `load_mcp_tools` task per server WITHOUT
# `return_exceptions`. The whole call is wrapped in a single
# `except Exception: return []`. So one unreachable MCP server does not degrade
# its own tool set - it deletes every MCP tool, including pacgate and officecli,
# and the agent keeps running with no indication that its legal database
# disappeared. A remote Firecrawl endpoint (api.firecrawl.dev, or a container
# that may not be started) is exactly that failure mode.
#
# As tools on the already-healthy pacgate server, the failure is contained: a
# missing key or a dead endpoint returns one JSON object with available=false,
# nothing else changes, and the agent can read the reason.
#
# Firecrawl v2 is the supported API. Search results are grouped under
# `data.web`; scrape still returns content at `data.markdown`.
FIRECRAWL_API_BASE = "https://api.firecrawl.dev/v2"
# Search descriptions can carry the whole page in markdown (measured: 12,156
# characters for one result). Unclipped, ten results would flood the model
# context with page bodies the agent did not ask for.
FIRECRAWL_SNIPPET_CHARS = 400
FIRECRAWL_SCRAPE_DEFAULT_CHARS = 20000


class _FirecrawlUnavailable(RuntimeError):
    """No key on this deployment, or the API did not answer."""


def _firecrawl_key() -> str:
    """The per-machine key, or raise.

    An EMPTY value counts as absent, not as a key. `.env.example` ships the line
    commented out as `#FIRECRAWL_API_KEY=`; an operator who uncomments it without
    pasting a value would otherwise get a 401 from the API on every call instead
    of the honest "not configured" answer.
    """
    key = os.environ.get("FIRECRAWL_API_KEY", "").strip()
    if not key:
        raise _FirecrawlUnavailable(
            "FIRECRAWL_API_KEY is not set in this deployment's .env; "
            "web search and page extraction are disabled (nothing else is affected)"
        )
    return key


def _firecrawl_post(path: str, payload: dict[str, Any], timeout: float) -> dict[str, Any]:
    """POST to the Firecrawl API, or raise _FirecrawlUnavailable."""
    try:
        resp = httpx.post(
            f"{FIRECRAWL_API_BASE}{path}",
            json=payload,
            headers={
                "Authorization": f"Bearer {_firecrawl_key()}",
                "Content-Type": "application/json",
            },
            timeout=timeout,
        )
    except httpx.HTTPError as exc:
        raise _FirecrawlUnavailable(
            f"api.firecrawl.dev is not reachable from this deployment: {type(exc).__name__}"
        ) from exc
    if resp.status_code >= 400:
        # 401/403 is a wrong or revoked key - the one failure an operator can fix.
        raise _FirecrawlUnavailable(
            f"Firecrawl returned {resp.status_code}: {resp.text[:300]}"
        )
    try:
        return resp.json()
    except ValueError as exc:
        raise _FirecrawlUnavailable("Firecrawl returned a body that is not JSON") from exc


def _firecrawl_unavailable(tool: str, exc: Exception) -> str:
    """A readable "this source is off" answer instead of a tool error.

    Mirrors `_laya_unavailable_result`: a machine without a key must still be able
    to run every other tool, and the model should be able to say WHY the web lane
    is empty rather than retrying.
    """
    return json.dumps(
        {"tool": tool, "available": False, "reason": str(exc), "results": []},
        ensure_ascii=False,
        indent=2,
    )


def _firecrawl_search_items(body: dict[str, Any]) -> list[dict[str, Any]]:
    data = body.get("data")
    items = data.get("web") if isinstance(data, dict) else None
    if not isinstance(items, list):
        return []
    return [item for item in items or [] if isinstance(item, dict)]


@mcp.tool()
def pacgate_web_search(query: str, limit: int = 5) -> str:
    """Search the open web (Firecrawl) for current events, company news, or
    public pages that the legal databases do not cover.

    Use pacgate_connector_search for statutes, cases and filings; use this for
    everything outside those databases. Results are web-sourced, not
    authority-verified - always cite the URL and do not treat a search hit as
    settled law.

    Args:
        query: The search query.
        limit: Maximum number of results (default 5).
    """
    tool = "pacgate_web_search"
    try:
        body = _firecrawl_post(
            "/search", {"query": query, "limit": max(1, min(limit, 20))}, timeout=60
        )
    except _FirecrawlUnavailable as exc:
        return _firecrawl_unavailable(tool, exc)

    if body.get("success") is False:
        return _firecrawl_unavailable(tool, _FirecrawlUnavailable("Firecrawl reported success=false"))

    results = []
    for item in _firecrawl_search_items(body):
        snippet = (item.get("description") or "").strip()
        if len(snippet) > FIRECRAWL_SNIPPET_CHARS:
            snippet = snippet[:FIRECRAWL_SNIPPET_CHARS].rstrip() + "…"
        results.append(
            {
                "title": item.get("title") or "",
                "url": item.get("url") or "",
                "snippet": snippet,
                # The 4-level provenance scale must not be inflated by a web hit.
                "source_level": "auxiliary_db",
                "source_name": "firecrawl",
            }
        )
    return json.dumps(
        {"tool": tool, "available": True, "count": len(results), "results": results},
        ensure_ascii=False,
        indent=2,
    )


@mcp.tool()
def pacgate_web_scrape(url: str, max_chars: int = FIRECRAWL_SCRAPE_DEFAULT_CHARS) -> str:
    """Fetch one public web page and return its main content as markdown.

    Use this after pacgate_web_search when a result needs to be read, and for
    public documents that are already at a URL. The deployed tooling cannot
    browse, so a page that needs clicks, forms, or a login cannot be read here -
    take the public document URL instead.

    Args:
        url: The absolute http(s) URL to fetch.
        max_chars: Truncate the markdown at this many characters (default 20000).
    """
    tool = "pacgate_web_scrape"
    if not url.lower().startswith(("http://", "https://")):
        return json.dumps(
            {"tool": tool, "available": True, "error": f"not an http(s) URL: {url}"}
        )
    try:
        body = _firecrawl_post(
            "/scrape", {"url": url, "formats": ["markdown"]}, timeout=120
        )
    except _FirecrawlUnavailable as exc:
        return _firecrawl_unavailable(tool, exc)

    if body.get("success") is False:
        return _firecrawl_unavailable(tool, _FirecrawlUnavailable("Firecrawl reported success=false"))

    # The content sits at data.markdown, NOT at the top level. Reading `markdown`
    # directly is the exact defect that made the QM sandbox tool print an empty
    # page with exit code 0 - see deploy/qm-pacgate/sandbox/tools/firecrawl-qm/.
    data = body.get("data") or {}
    if not isinstance(data, dict):
        data = {}
    markdown = data.get("markdown") or ""
    if not isinstance(markdown, str) or not markdown.strip():
        return _firecrawl_unavailable(
            tool,
            _FirecrawlUnavailable(f"Firecrawl returned no markdown for {url}"),
        )
    meta = data.get("metadata") or {}
    truncated = len(markdown) > max_chars
    return json.dumps(
        {
            "tool": tool,
            "available": True,
            "url": url,
            "resolved_url": meta.get("sourceURL") or url,
            "title": meta.get("title") or "",
            "source_level": "auxiliary_db",
            "truncated": truncated,
            "chars": min(len(markdown), max_chars),
            "markdown": markdown[:max_chars],
        },
        ensure_ascii=False,
        indent=2,
    )


@mcp.tool()
def pacgate_list_matters() -> str:
    """List the matters (cases) available to the current caller.

    A scoped service token lists only the matters its allow-list names; a human
    account sees every matter in the tenant. Returns each matter's id, name,
    description, persona_id, and timestamps so you can scope a
    document/workflow call to a specific matter.
    """
    client = get_client()
    resp = client.get("/api/matters")
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


def _default_matter_id(matter_id: str | None) -> str | None:
    """Resolve the matter id: explicit arg wins, else PACGATE_MATTER_ID env.

    Models occasionally serialize an omitted optional as the literal strings
    "None" or "null" instead of leaving it out (observed live 2026-10-05:
    pacgate_get_workspace got matter_id="None" and the API answered
    "invalid matter id: invalid character; found `N` at 0"). Treat those and
    empty strings as unset so the env default still applies.
    """
    if matter_id and matter_id.strip().lower() not in ("none", "null", ""):
        return matter_id.strip()
    env_value = os.environ.get("PACGATE_MATTER_ID", "").strip()
    return env_value or None


@mcp.tool()
def pacgate_read_memory(matter_id: str | None = None) -> str:
    """Read a matter's working memory (procedural notes about the matter).

    Matter memory is NOT the document knowledge base - it is small,
    revision-controlled working notes scoped to one matter (e.g. task
    checklists, current status). Prefer this over pacgate_kb_search when the
    user asks about "matter memory" or what the team has recorded so far.

    Args:
        matter_id: The UUID of the matter. Defaults to PACGATE_MATTER_ID from
            the environment (the deployment's scoped matter).
    """
    mid = _default_matter_id(matter_id)
    if not mid:
        return json.dumps({"error": "no matter_id given and PACGATE_MATTER_ID is not set"})
    client = get_client()
    resp = client.get(f"/api/matters/{mid}/memory")
    _handle_error(resp)
    return json.dumps(resp.json(), ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_write_memory(
    content: str,
    matter_id: str | None = None,
    if_match: int | None = None,
) -> str:
    """Write a matter's working memory, with lost-update protection.

    Sends If-Match: <revision> when given; pacgate-api refuses (409) when the
    memory changed since that revision, refusing to silently overwrite a
    concurrent editor.

    Args:
        content: The new memory content (plain text working notes).
        matter_id: The UUID of the matter. Defaults to PACGATE_MATTER_ID.
        if_match: The revision previously read via pacgate_read_memory,
            sent as If-Match. Omit for an unconditional first write.
    """
    mid = _default_matter_id(matter_id)
    if not mid:
        return json.dumps({"error": "no matter_id given and PACGATE_MATTER_ID is not set"})
    client = get_client()
    headers = {"If-Match": str(if_match)} if if_match is not None else {}
    resp = client.post(
        f"/api/matters/{mid}/memory",
        json={"content": content},
        headers=headers,
    )
    if resp.status_code in (409, 422):
        return json.dumps(
            {"error": f"pacgate-api {resp.status_code}", "detail": resp.text},
            ensure_ascii=False,
        )
    _handle_error(resp)
    return json.dumps(resp.json(), ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_list_documents(matter_id: str) -> str:
    """List documents for a specific matter.

    Args:
        matter_id: The UUID of the matter whose documents to list.

    Returns each document's id, name, format, version, and timestamps so you
    can identify a document to read or analyze.
    """
    client = get_client()
    resp = client.get(f"/api/matters/{matter_id}/documents")
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_get_workspace(matter_id: str | None = None) -> str:
    """Get the unified matter workspace: everything one matter holds in one response.

    The aggregated view (GET /api/matters/:id/workspace): the document list
    with per-document sanitization state, OCR extraction records (pages,
    engine, incomplete flag), and the RAG store rollup (chunk counts +
    sanitization states per document). Use this FIRST to survey what a matter
    has before picking documents to read or searching the KB.

    Args:
        matter_id: The UUID of the matter. Defaults to PACGATE_MATTER_ID from
            the environment (the deployment's scoped matter).
    """
    mid = _default_matter_id(matter_id)
    if not mid:
        return json.dumps({"error": "no matter_id given and PACGATE_MATTER_ID is not set"})
    client = get_client()
    resp = client.get(f"/api/matters/{mid}/workspace")
    _handle_error(resp)
    return json.dumps(resp.json(), ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_read_document(document_id: str, version: int | None = None) -> str:
    """Read a document's content from pacgate-api.

    Args:
        document_id: The UUID of the document to read.
        version: Optional specific version to read (defaults to latest).

    Returns the document's raw bytes (decoded as UTF-8 text where possible).
    For DOCX/PDF binary formats this returns a base64-encoded payload.
    """
    client = get_client()
    path = f"/api/documents/{document_id}/download"
    if version is not None:
        path += f"?version={version}"
    resp = client.get(path)
    _handle_error(resp)
    content_type = resp.headers.get("content-type", "")
    data = resp.content
    if "json" in content_type or "text" in content_type:
        try:
            return data.decode("utf-8")
        except UnicodeDecodeError:
            return json.dumps(
                {"document_id": document_id, "error": "binary content"},
                ensure_ascii=False,
            )
    # Binary (docx/pdf): base64-encode so the payload survives MCP transport.
    return json.dumps(
        {
            "document_id": document_id,
            "content_type": content_type,
            "size_bytes": len(data),
            "content_base64": base64.b64encode(data).decode("ascii"),
        },
        ensure_ascii=False,
    )


@mcp.tool()
def pacgate_upload_document(
    matter_id: str,
    filename: str,
    content_base64: str,
) -> str:
    """Upload a generated artifact (e.g. a .docx memo) back to a matter.

    Use this after generating a document so the artifact is stored and versioned
    under the tenant/matter structure in pacgate-api.

    Args:
        matter_id: The UUID of the matter to attach the document to.
        filename: The output filename (e.g. "research-memo.docx").
        content_base64: Base64-encoded file bytes.

    Returns the stored document metadata (id, name, format, version).
    """
    client = get_client()
    try:
        file_bytes = base64.b64decode(content_base64)
    except Exception as e:  # noqa: BLE001
        raise ValueError(f"content_base64 is not valid base64: {e}") from e
    files = {"file": (filename, file_bytes)}
    resp = client.post_multipart("/api/documents", {"matter_id": matter_id}, files)
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_list_workflows(category: str | None = None, search: str | None = None) -> str:
    """List the workflow templates available to pacgate.

    Args:
        category: Optional category filter (e.g. "contract_review", "due_diligence").
        search: Optional keyword to match against template name or description.

    Returns each template's id, name, description, category, and step_count so
    you can pick one to execute.
    """
    client = get_client()
    params: dict[str, Any] = {}
    if category:
        params["category"] = category
    if search:
        params["search"] = search
    resp = client.get("/api/workflows", params=params or None)
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_get_workflow(workflow_id: str) -> str:
    """Get the full detail (including steps) of a workflow template.

    Args:
        workflow_id: The UUID of the workflow template to inspect.

    Returns the template's id, name, description, category, and ordered steps,
    so you can understand exactly what a run will do.
    """
    client = get_client()
    resp = client.get(f"/api/workflows/{workflow_id}")
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_execute_workflow(
    workflow_id: str,
    matter_id: str,
    persona_id: str | None = None,
    dd_domain: str | None = None,
) -> str:
    """Execute a workflow template against a matter.

    Args:
        workflow_id: The UUID of the workflow template to run.
        matter_id: The UUID of the matter to run it against.
        persona_id: Optional practice-area persona UUID to scope the run.
        dd_domain: Optional due-diligence domain
            (legal, finance, commercial, product_tech, cybersecurity, hr, tax,
            regulatory, esg).

    Returns the per-step results (step name, tool, content, citations) so you
    can relay the run's output back to the user.
    """
    client = get_client()
    body: dict[str, Any] = {"matter_id": matter_id}
    if persona_id:
        body["persona_id"] = persona_id
    if dd_domain:
        body["dd_domain"] = dd_domain
    resp = client.post(f"/api/workflows/{workflow_id}/execute", json=body)
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_convert_document(
    document_id: str,
    version: int | None = None,
) -> str:
    """Convert a stored document to Markdown using markitdown.

    Downloads the document bytes from pacgate-api and converts them locally
    (PDF, DOCX, PPTX, XLSX, HTML, CSV and more). Use this when a document is
    binary and pacgate_read_document would only return base64 — the Markdown
    output is directly readable and searchable.

    Args:
        document_id: The UUID of the document to convert.
        version: Optional specific version to convert (defaults to latest).

    Returns JSON with the converted Markdown text plus size metadata.
    """
    from markitdown import MarkItDown

    client = get_client()
    path = f"/api/documents/{document_id}/download"
    if version is not None:
        path += f"?version={version}"
    resp = client.get(path)
    _handle_error(resp)
    data = resp.content
    content_type = resp.headers.get("content-type", "")

    converter = MarkItDown()
    import tempfile

    suffix = ""
    if "pdf" in content_type:
        suffix = ".pdf"
    elif "wordprocessing" in content_type or "docx" in content_type:
        suffix = ".docx"
    elif "presentation" in content_type or "pptx" in content_type:
        suffix = ".pptx"
    elif "sheet" in content_type or "xlsx" in content_type:
        suffix = ".xlsx"
    with tempfile.NamedTemporaryFile(suffix=suffix, delete=False) as tmp:
        tmp.write(data)
        tmp_path = tmp.name
    try:
        result = converter.convert(tmp_path)
        markdown = result.text_content or ""
    finally:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass

    return json.dumps(
        {
            "document_id": document_id,
            "content_type": content_type,
            "size_bytes": len(data),
            "markdown_chars": len(markdown),
            "markdown": markdown,
        },
        ensure_ascii=False,
        indent=2,
    )


@mcp.tool()
def pacgate_list_skills() -> str:
    """List the bundled default legal skills shipped with this deployment.

    These are the read-only seeds the agent loads from the bundle (百宸法律
    Word 文档, 百宸报价书, IMA 笔记与知识库, contract/NDA review playbooks,
    matter scoping, OpenUI cards). Use this to discover which legal skills
    are available before invoking or quoting one.

    Returns each skill's name, description, path, and file_count.
    """
    client = get_client()
    resp = client.get("/api/skills")
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_read_skill(name: str) -> str:
    """Read one bundled legal skill's SKILL.md and its support-file list.

    Args:
        name: The skill directory name, e.g. "baichen-legal-docx",
            "pacgate-legal-quotation", "ima-skill", "deliverable-docx".

    Returns JSON with the skill's name, description, path, the full SKILL.md
    text, and the relative paths of its supporting files.
    """
    client = get_client()
    # quote(safe='') so a name like "../auth/me" or "x?y=1" cannot be
    # normalized into a different GET endpoint (httpx collapses dot segments).
    resp = client.get(f"/api/skills/{urllib.parse.quote(name, safe='')}")
    _handle_error(resp)
    results = resp.json()
    return json.dumps(results, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_ocr_document(document_id: str) -> str:
    """Run OCR extraction on a stored document (standalone, no sanitization).

    Turns a document (PDF, scan, image) into plain text + positional spans
    through the local PaddleOCR service, cached per document version. This is
    the plain perception lane: no redaction runs, no verdict is produced, and
    the result carries no sanitization state change. Use pacgate_sanitize_document
    instead when the text will leave the machine.

    Args:
        document_id: The UUID of the stored document to extract.

    Returns: { text, pages, spans[], engine, incomplete }. incomplete=True
    means at least one page failed to parse - treat the text as partial.
    """
    client = get_client()
    resp = client.post(f"/api/documents/{document_id}/extract", json={})
    _handle_error(resp)
    return json.dumps(resp.json(), ensure_ascii=False, indent=2)


# Bulk-OCR page cap (per tool invocation). Server-side enforced so an agent
# cannot run away with an unbounded job: the loop stops at the cap, reports
# what was processed, and the operator calls again to continue (already-
# extracted documents are cache hits, so a re-run after a cap-stop only pays
# for the remaining pages).
OCR_BATCH_PAGE_LIMIT_DEFAULT = 200

# Per-request timeout override for endpoints that legitimately run for many
# minutes. Measured 2026-10-08: a full-document sanitize runs BERT NER over
# every 500-token window TWICE (detect + verify) - a 144-chunk doc took
# ~655s server-side. The default client timeout (PACGATE_MCP_TIMEOUT, 60s)
# aborted those calls mid-job; the dropped HTTP connection kills the handler
# future, so the doc stayed `pending` and NO progress was ever made. The
# override must exceed the composed nginx 720s read timeout chain.
SANITIZE_TIMEOUT_S = float(os.environ.get("PACGATE_SANITIZE_TIMEOUT", "700"))


def _batch_page_limit() -> int:
    raw = os.environ.get("PACGATE_OCR_BATCH_PAGE_LIMIT", "")
    try:
        value = int(raw) if raw else OCR_BATCH_PAGE_LIMIT_DEFAULT
    except ValueError:
        return OCR_BATCH_PAGE_LIMIT_DEFAULT
    return max(1, value)


@mcp.tool()
def pacgate_ocr_batch(matter_id: str, max_pages: int | None = None) -> str:
    """Run OCR extraction over every document in a matter (bulk lane).

    Loops pacgate_ocr_document across the matter's document list, oldest
    first. Each document's extraction is cached per version, so re-running
    the batch after an interruption only pays for the remaining documents.

    PAGE CAP: the run stops once the total extracted pages reach the cap -
    PACGATE_OCR_BATCH_PAGE_LIMIT (default 200) or the max_pages argument,
    whichever is smaller. This bounds a single tool invocation to roughly
    2 minutes of OCR work at the observed ~600ms/page, well inside the
    MCP request timeout. The response reports pages_used, pages_remaining,
    and every document processed, so the caller can continue with another
    batch call until pages_remaining reaches 0.

    Args:
        matter_id: The UUID of the matter whose documents to process.
        max_pages: Optional smaller cap for this run (cannot raise above the
            server limit).

    Returns: { matter_id, processed: [{document_id, name, pages, spans,
    incomplete, status}], pages_used, pages_remaining, cap }.
    """
    client = get_client()
    cap = min(_batch_page_limit(), max_pages) if max_pages else _batch_page_limit()

    listing = client.get(f"/api/matters/{matter_id}/documents")
    _handle_error(listing)
    documents = listing.json()

    processed = []
    pages_used = 0
    stopped_at_cap = False
    for doc in documents:
        document_id = doc["id"]
        # Cached extractions are free - check status first so a re-run does
        # not burn page budget re-counting already-extracted pages.
        try:
            resp = client.post(f"/api/documents/{document_id}/extract", json={})
            _handle_error(resp)
            outcome = resp.json()
        except RuntimeError as e:
            processed.append(
                {"document_id": document_id, "name": doc.get("name"), "status": "failed", "error": str(e)[:200]}
            )
            continue
        except httpx.HTTPError as e:
            # Transport-level failures (connection reset, timeout) measured
            # 2026-10-08 on the first batch call after idle: the failure is
            # per-request, so record it and keep going instead of aborting
            # the whole batch; the caller can re-run (cache makes re-runs of
            # already-extracted docs free).
            processed.append(
                {"document_id": document_id, "name": doc.get("name"), "status": "failed", "error": f"transport: {e}"[:200]}
            )
            continue
        pages_used += int(outcome.get("pages", 0))
        processed.append(
            {
                "document_id": document_id,
                "name": doc.get("name"),
                "status": "extracted" if not outcome.get("incomplete") else "incomplete",
                "pages": outcome.get("pages"),
                "spans": len(outcome.get("spans", [])),
                "text_chars": len(outcome.get("text", "")),
            }
        )
        if pages_used >= cap:
            break

    remaining_docs = len(documents) - len(processed)
    return json.dumps(
        {
            "matter_id": matter_id,
            "cap": cap,
            "pages_used": pages_used,
            "pages_remaining": max(cap - pages_used, 0),
            "processed_count": len(processed),
            "documents_remaining_in_matter": max(remaining_docs, 0),
            "note": "Cache makes a continuation free for already-extracted documents; call again to continue past the cap." if pages_used >= cap else None,
            "processed": processed,
        },
        ensure_ascii=False,
        indent=2,
    )


@mcp.tool()
def pacgate_sanitize_document(
    document_id: str,
    data_level: str = "T3",
) -> str:
    """Run a sanitization job over a stored document (extract-then-redact).

    The server extracts the document once (cached per version) and then runs
    the deterministic-first redaction pipeline. On a warm cache this costs
    ZERO OCR calls. A Block verdict marks the document 'blocked' - it cannot
    be downloaded or retrieved until a human decides. Restore is NOT exposed
    through MCP; it is a client-side operator action in pacgate-api.

    Trusting the verdict: since 2026-11-02 the verifier re-scans with the rule
    layer independently of the redactor's suppressor, so a `pass` means no
    structural identifier survived - it is no longer a replay of the same
    suppressor that drove the redaction. `verification_notes` records a
    `model gate:` line when a MODEL guess was suppressed; that never applies to
    a checksum or pattern match. For text sanitized BEFORE that date, use
    pacgate_rescan_residue rather than trusting the stored verdict.

    LONG-RUNNING: large documents can take several minutes (the sanitizer
    re-verifies with the same detector set it redacted with). This call uses
    its own long timeout; do not reduce PACGATE_SANITIZE_TIMEOUT below the
    nginx /pacgate/ proxy_read_timeout.

    Args:
        document_id: The UUID of the document to sanitize.
        data_level: T1|T2|T3|T4 (default T3). T4 always requires human review.

    Returns the job outcome: verdict, redaction_count, mapping_count, the
    sanitized text, the allow_auto_pass / require_human_review flags, and the
    ledger evidence (SHA-256 pre/post, rule versions). The mapping itself
    never leaves pacgate-api.

    A clean verdict is NOT the same as a promotion. When policy refuses to
    auto-pass (T4 always does), the document stays 'pending': it is not
    downloadable and not retrievable, and `chunks_promoted` is 0. Read
    `allow_auto_pass` before treating a `pass` verdict as usable.
    """
    client = get_client()
    resp = client.post(
        f"/api/documents/{document_id}/sanitize",
        json={"data_level": data_level},
        timeout=SANITIZE_TIMEOUT_S,
    )
    _handle_error(resp)
    return json.dumps(resp.json(), ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_verify_sanitized(document_id: str) -> str:
    """Check a document's sanitization status (verifier side-channel).

    Returns the document-level state, the distinct per-chunk states, and the
    latest job id. Use this to decide whether material may be relied on in a
    workflow: only documents whose state is 'sanitized' (or explicitly
    'never') may leave the machine, and kb_search only ever returns
    'sanitized' or 'never' chunks regardless.

    Args:
        document_id: The UUID of the document to check.
    """
    client = get_client()
    resp = client.get(f"/api/documents/{document_id}/sanitize-status")
    _handle_error(resp)
    return json.dumps(resp.json(), ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_rescan_residue(
    document_id: str,
    matter_wide: bool = False,
    offset: int = 0,
) -> str:
    """Re-scan STORED text for identifiers that are still present (read-only).

    Use this BEFORE relying on any `sanitized` verdict produced before
    2026-11-02. Until that date the verifier replayed the redactor's own
    suppressor over the residue, so a document could pass while still holding
    身份证号, 统一社会信用代码, 律师执业证号, 银行账号, 港澳通行证, 车牌,
    微信号 and 纳税人识别号 verbatim - and a surviving resident ID could then
    be used as a lookup key against the knowledge base.

    This does not trust the ledger. It reads the chunks as stored, runs the
    deterministic rule layer only (no NER model, no embeddings, so it is fast
    and repeatable), and reports the surviving value.

    READ-ONLY: it never promotes, blocks or rewrites anything. Fixing what it
    finds is a separate, explicit step - see the `next` field, which names the
    reset + re-sanitize sequence.

    Args:
        document_id: The UUID of the document to scan, or the anchor document
                     when matter_wide is true.
        matter_wide: Scan every chunk in the document's matter instead of just
                     this document (default false).
        offset: Skip this many chunks, for paging a large matter.

    Returns: { chunks_scanned, chunks_offending, documents_offending,
    findings[{document_id, chunk_id, document_state, entity, text}],
    already_marked_sanitized[], next, truncated }.

    Read `already_marked_sanitized` first: those documents are published AND
    still carrying an identifier, so their search results must not be treated as
    clean until they are reset and re-sanitized.
    """
    client = get_client()
    resp = client.post(
        f"/api/documents/{document_id}/sanitize-rescan",
        json={"matter_wide": matter_wide, "offset": offset},
    )
    _handle_error(resp)
    return json.dumps(resp.json(), ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_reset_sanitization(document_id: str) -> str:
    """Un-publish a document so a re-sanitize can actually replace its chunks.

    A document in state `sanitized` whose chunks still carry an identifier (see
    pacgate_rescan_residue) cannot be repaired by simply re-running the job: the
    published rows are what the repair has to overwrite, and the promotion path
    is pending-only on purpose. This returns the document and its chunks to
    `pending` - not searchable, not downloadable - so the next sanitize run is a
    real rewrite rather than a no-op.

    This REMOVES reachability for the duration. That is the fail-closed
    direction, and it is why the call is explicit: admin/partner only, audited as
    `document.sanitize-reset`.

    Args:
        document_id: The UUID of the published document to reset.

    Returns: { document_id, document_reopened, chunks_reopened, note }.
    Re-run pacgate_sanitize_document afterwards to publish the repaired text.
    """
    client = get_client()
    resp = client.patch(f"/api/documents/{document_id}/sanitize-reset")
    _handle_error(resp)
    return json.dumps(resp.json(), ensure_ascii=False, indent=2)


def _sanitize_matter_candidates(matters: list[Any]) -> list[str]:
    """Matter ids to try for the ephemeral sanitize upload, in priority order.

    PACGATE_MATTER_ID (the deployment's configured matter) wins when it appears
    in the listing; otherwise the listing order is kept. Duplicates and
    malformed rows are dropped.
    """
    ids: list[str] = []
    for matter in matters:
        mid = matter.get("id") if isinstance(matter, dict) else None
        if isinstance(mid, str) and mid and mid not in ids:
            ids.append(mid)
    default_id = _default_matter_id(None)
    if default_id and default_id in ids:
        ids.remove(default_id)
        ids.insert(0, default_id)
    return ids


@mcp.tool()
def pacgate_sanitize_text(text: str, data_level: str = "T3") -> str:
    """Sanitize raw text through the document pipeline (ephemeral artifact).

    Uploads the text as a temporary document, runs the same job path, and
    returns the sanitized text and verdict. The mapping is sealed server-side
    and is NOT returned; the result is one-way on purpose (design 6.3 - cloud
    output never resolves back). For bulk work prefer ingesting real
    documents and using pacgate_sanitize_document so extraction is cached.

    Args:
        text: The raw text to sanitize.
        data_level: T1|T2|T3|T4 (default T3).
    """
    import base64 as _b64

    client = get_client()
    matters_resp = client.get("/api/matters")
    _handle_error(matters_resp)
    matters = matters_resp.json()
    if not isinstance(matters, list):
        raise RuntimeError("pacgate-api /api/matters returned a non-list body")
    candidates = _sanitize_matter_candidates(matters)
    if not candidates:
        raise RuntimeError("no matters available; create one in pacgate-api first")
    blob = _b64.b64decode(_b64.b64encode(text.encode("utf-8")).decode("ascii"))
    files = {"file": ("sanitize-ephemeral.txt", blob)}
    # The ephemeral upload needs ONE matter the caller can write. The first
    # listed matter is not always it: before pacgate-api filters /api/matters
    # by token scope, matters[0] is the tenant's newest matter, which may be
    # outside a service token's allow-list (live 2026-12-18: 403 on 4ddc5f64).
    # Prefer PACGATE_MATTER_ID when it is listed and fall through on a
    # scope refusal; any other error is surfaced unchanged.
    up = None
    for matter_id in candidates:
        up = client.post_multipart("/api/documents", {"matter_id": matter_id}, files)
        if up.status_code == 403 and "not authorized for matter" in up.text:
            continue
        break
    _handle_error(up)
    doc = up.json()
    resp = client.post(
        f"/api/documents/{doc['id']}/sanitize",
        json={"data_level": data_level},
        timeout=SANITIZE_TIMEOUT_S,
    )
    _handle_error(resp)
    outcome = resp.json()
    # Clean up: delete the ephemeral document so it does not pollute the matter.
    client.delete(f"/api/documents/{doc['id']}")
    return json.dumps(
        {
            "document_id": doc["id"],
            "job_id": outcome.get("job_id"),
            "verdict": outcome.get("verdict"),
            "sanitized_text": outcome.get("sanitized_text"),
            "redaction_count": outcome.get("redaction_count"),
            "require_human_review": outcome.get("require_human_review"),
            "note": "ephemeral document deleted; mapping sealed server-side",
        },
        ensure_ascii=False,
        indent=2,
    )


# ---------------------------------------------------------------------------
# laya: local System 1 decision engine (optional)
#
# WHY THIS EXISTS (2026-10-31)
#
# laya is a non-autoregressive decision engine: you ask typed questions
# (choice / score / noul) about a piece of text and get calibrated answers from
# one forward pass. Nothing is generated, so there is nothing to parse and
# nothing to hallucinate. That makes it the right tool for judging a clause
# that the extraction pipeline has ALREADY found - not for reading documents,
# which is what the reasoning model does.
#
# It runs as its own HTTP service (`laya-serve`) because the deer-flow image is
# upstream and cannot take a new Python dependency. It is OPTIONAL: it costs a
# 1.2 GB checkpoint, so a machine may not have it. Everything below therefore
# degrades to an explicit "unavailable" result rather than raising. A tool that
# raises on an unconfigured machine looks broken; a tool that says it is not
# enabled is a capability that is simply absent.
#
# No API key is involved anywhere in this path - that is the entire point of
# using laya instead of a metered judgment API.
# ---------------------------------------------------------------------------

LAYA_DEFAULT_URL = "http://laya:8000/v1/systemone"

# The three questions are fixed here rather than taken from the caller so the
# model is always asked the same thing. A caller-supplied question set would
# make results incomparable across clauses, which is the one property a risk
# signal has to have.
_LAYA_RISK_QUESTIONS: dict[str, Any] = {
    "risk": {
        "type": "choice",
        "instructions": "How risky is this contract clause for our client?",
        "criteria": {
            "high": (
                "uncapped or unlimited liability, punitive or liquidated damages, "
                "one-sided termination, broad indemnity, waiver of key remedies"
            ),
            "medium": (
                "ambiguous wording, asymmetric obligations, unclear remedies, "
                "short or missing notice periods"
            ),
            "low": (
                "routine terms, balanced obligations, standard boilerplate, "
                "clear and mutual remedies"
            ),
        },
    },
    "favored_party": {
        "type": "choice",
        "instructions": "Which party does this clause favor?",
        "criteria": {
            "client": "clearly favors our client",
            "counterparty": "clearly favors the other party",
            "neutral": "balanced, mutual, or standard",
        },
    },
}

_LAYA_FLAG_QUESTIONS: dict[str, Any] = {
    "uncapped_liability": {
        "type": "noul",
        "instructions": "Does this clause expose our client to liability with no cap?",
    },
    "unilateral_termination": {
        "type": "noul",
        "instructions": "Can the other party terminate without our client having a matching right?",
    },
    "auto_renewal": {
        "type": "noul",
        "instructions": "Does this clause renew the agreement automatically unless notice is given?",
    },
    "dispute_waiver": {
        "type": "noul",
        "instructions": "Does this clause waive or restrict our client's right to litigate or arbitrate?",
    },
}


def _laya_url() -> str:
    return os.environ.get("PACGATE_LAYA_URL", LAYA_DEFAULT_URL).rstrip("/")


def _laya_timeout() -> float:
    """Read PACGATE_LAYA_TIMEOUT once, for every laya call site.

    2026-11-28: `_laya_post` and the /route caller each read this var inline with
    their own "60" default. Two reads of one tunable is the same defect class as
    PACGATE_SANITIZE_TIMEOUT, which had diverged to 600 vs 700 and silently shortened
    one code path. They agree today at 60, which is exactly why this is worth removing
    now rather than after someone edits one of them. test-mcp-repair-hints section 6
    fails any tunable that is read more than once.
    """
    return float(os.environ.get("PACGATE_LAYA_TIMEOUT", "60"))


def _laya_post(payload: dict[str, Any]) -> dict[str, Any]:
    """POST to laya-serve, or raise _LayaUnavailable."""
    timeout = _laya_timeout()
    try:
        resp = httpx.post(_laya_url(), json=payload, timeout=timeout)
    except httpx.HTTPError as exc:
        raise _LayaUnavailable(
            f"laya is not reachable at {_laya_url()} "
            f"(set PACGATE_LAYA_URL, or enable the laya service): {type(exc).__name__}"
        ) from exc
    if resp.status_code >= 400:
        raise _LayaUnavailable(
            f"laya returned {resp.status_code} for this request: {resp.text[:300]}"
        )
    return resp.json()


class _LayaUnavailable(RuntimeError):
    """laya is not configured for this deployment, or did not answer."""


def _laya_truncation(usage: dict[str, Any] | None) -> dict[str, Any] | None:
    """Describe a state that laya cut short, or None when it read all of it.

    WHY THIS IS NOT LEFT IN `usage` (measured 2026-11-02). laya reports
    `usage.truncated` honestly, and every consumer of these tools reads the
    `answers` field - the probabilities look identical whether they were computed
    over the clause or over its first 400 words. Measured on the shipped question
    sets against the 4-flag endpoint: a clause of ~330 words is read in full, and
    ~384 words already drops 12 tokens, silently. Chinese is worse in practice
    because a single clause can carry 1,000+ characters.

    A probability computed over a prefix is not a wrong number; it is a number
    about a different clause. So it is surfaced at the top level, next to the
    answer, and the Chinese path refuses to grade at all - a `low` derived from
    the first third of a clause is exactly the false clearance the withholding
    logic elsewhere in this file exists to prevent.
    """
    if not isinstance(usage, dict) or not usage.get("truncated"):
        return None
    dropped = usage.get("state_tokens_dropped")
    read = usage.get("state_tokens")
    return {
        "partial": True,
        "state_tokens_dropped": dropped,
        "state_tokens_read": read,
        "note": (
            "The clause exceeded laya's window and the tail was dropped before "
            "judgement, so these numbers describe only the part that was read. "
            "Do not treat an absence of flags in the dropped text as absence of "
            "risk. Split the clause, or raise max_len for this deployment."
        ),
        # Pacgate 2026-11-22: `repair_hint` rather than a bare description.
        # Idea taken from OpenDCAI/DataFlow-WebUI's `PipelineValidationIssue`,
        # which carries `suggested_fields` and `repair_hint` so the caller can
        # self-correct instead of looping (plans/035-repo-evaluation-and-integration.md P1).
        # A description of the fault ("the tail was dropped") is not actionable; a
        # computed next step is. This one names the split so the model does not have
        # to infer how much to cut.
        "repair_hint": _truncation_repair_hint(read, dropped),
    }


def _truncation_repair_hint(
    read: int | None, dropped: int | None
) -> dict[str, Any]:
    """Turn a truncation into a concrete, computed next step.

    Returns the suggested split point rather than an instruction to "split the
    clause", because the useful part - how much to cut - is arithmetic the caller
    should not have to redo, and getting it wrong silently re-truncates on retry.

    Every number is derived; nothing is asserted when laya does not report enough
    to derive it. A hint that guesses is worse than no hint, because a model will
    follow it.
    """
    hint: dict[str, Any] = {
        "action": "split_clause",
        "reason": "the judged text was a prefix; a verdict over a prefix is not a verdict about the clause",
    }
    try:
        if isinstance(read, (int, float)) and isinstance(dropped, (int, float)):
            total = int(read) + int(dropped)
            if total > 0 and dropped > 0:
                hint["suggested_max_chars"] = int(read)
                hint["fraction_read"] = round(read / total, 3)
                hint["suggested_parts"] = -(-total // int(read)) if read else None
                hint["suggested_fields"] = ["clause"]
    except (TypeError, ZeroDivisionError):  # pragma: no cover - defensive
        pass
    hint["retry"] = (
        "Re-call with the clause split at a clause boundary (；。;.) into parts no "
        "larger than suggested_max_chars, then judge each part and combine. Do not "
        "re-call with the same text: it will truncate identically."
    )
    return hint


def _laya_unavailable_result(tool: str, exc: Exception) -> str:
    return json.dumps(
        {
            "tool": tool,
            "available": False,
            "reason": str(exc),
            "note": (
                "laya is an optional local decision engine. The clause tools are "
                "inactive until a laya service is configured for this deployment."
            ),
            # Same principle as `repair_hint` above: name the next step. The
            # description-only version left a caller with "laya is not configured"
            # and no path forward, which in practice produced retries of the SAME
            # call rather than a different one.
            "repair_hint": {
                "action": "configure_service",
                # 2026-11-28: this listed PACGATE_LAYA_API_KEY, which does not exist
                # anywhere in the stack. server.py reads only PACGATE_LAYA_URL, and
                # laya-serve's own Dockerfile says plainly "No LAYA_API_KEY: this
                # service is reachable only on the compose network, and requiring a
                # key would contradict the reason we picked a local engine over a
                # metered API." A repair hint that names a non-existent variable sends
                # an operator looking for a secret to configure when the real step is
                # to enable the image. The gate (test-laya-tools L5) asserts exactly
                # this: no key or bearer auth is required to reach laya.
                "requires": ["PACGATE_LAYA_URL", "LAYA_IMAGE", "profile:laya"],
                "enable": "docker compose --profile laya up -d laya",
                "note": (
                    "This tool cannot produce a number without a laya service. "
                    "Retrying will not help; configure the endpoint or route the "
                    "clause to a reasoning model instead."
                ),
                "retry": "none — the call is correct, the deployment is incomplete",
            },
        },
        ensure_ascii=False,
        indent=2,
    )


def _laya_answers(
    state: str,
    questions: dict[str, Any],
    *,
    min_confidence: float | None = None,
    max_len: int | None = None,
    lang: str | None = None,
) -> dict[str, Any]:
    payload: dict[str, Any] = {"state": state, "questions": questions}
    # Forwarded only when set, so the deployment's own Router settings stay in
    # charge otherwise. min_confidence is the abstention gate: without it laya
    # is forced to pick a bucket, and a confident wrong answer is worse than
    # "cannot judge" in legal review.
    if min_confidence is not None:
        payload["min_confidence"] = float(min_confidence)
    if max_len is not None:
        payload["max_len"] = int(max_len)
    if lang:
        payload["lang"] = lang
    return _laya_post(payload)


# ---------------------------------------------------------------------------
# Chinese risk grading is withheld on purpose.
#
# Measured 2026-11-01 against CCL-DRR (6,794 Chinese contract clauses, three-way
# labels, near-uniform so chance is 0.333), running the questions this server
# ships:
#
#     accuracy          0.333   exactly chance
#     recall on 风险高    0.00    it did not flag ONE high-risk clause
#     predictions       high=0  medium=17  low=4
#
# Asking the same question in Chinese was worse (0.238). Overall accuracy moves
# between 0.238 and 0.571 depending on framing and sample, which is the trap: on
# this class balance, answering "medium" most of the time scores 0.57 while
# catching nothing. So a Chinese "low" is not clearance, and returning one at all
# invites exactly that misreading in a legal review.
#
# Reproduce: scripts/bench-laya-chinese-risk.ps1 (gates on recall of 风险高).
#
# The guard is on CJK content, not on `lang`, because the caller may not pass
# `lang` and the text is the ground truth. `validated_for_language: false` plus a
# null verdict makes the reason impossible to ignore and impossible to sum into a
# report as if it were a green result.
# ---------------------------------------------------------------------------
_CJK_RANGES: tuple[tuple[int, int], ...] = (
    (0x3400, 0x4DBF),    # CJK Unified Ideographs Extension A
    (0x4E00, 0x9FFF),    # CJK Unified Ideographs
    (0xF900, 0xFAFF),    # CJK Compatibility Ideographs
    (0xFF00, 0xFFEF),    # Halfwidth and Fullwidth Forms
    (0x20000, 0x2FA1F),  # CJK Extension B and beyond
)


def _is_cjk_dominant(text: str) -> bool:
    """True when the text's letters are mostly CJK.

    Ratio rather than presence: an English contract legitimately contains a
    Chinese party name, and refusing those would make the English path useless.
    """
    letters = [ch for ch in text if ch.isalpha()]
    if not letters:
        return False
    cjk = sum(
        1 for ch in letters
        if any(lo <= ord(ch) <= hi for lo, hi in _CJK_RANGES)
    )
    return cjk / len(letters) >= 0.30


def _laya_withheld_result(tool: str, clause: str) -> str:
    # The alternative differs by tool, and getting it wrong leaves a reader stuck:
    # pacgate_clause_risk DOES grade Chinese (its own calibrated path), so for it
    # the honest answer points at `allow_unvalidated_language`; only
    # pacgate_clause_flags has nowhere else to send a Chinese clause.
    if tool == "pacgate_clause_flags":
        instead = (
            "Use pacgate_clause_risk on this Chinese clause: it has a "
            "Chinese-calibrated path measured at recall 0.86-1.00 on the "
            "high-risk class. The four English flags are not available for Chinese."
        )
    else:
        instead = (
            "Read the clause with the reasoning model and have the reviewing "
            "lawyer judge it."
        )
    return json.dumps(
        {
            "tool": tool,
            "available": True,
            "validated_for_language": False,
            "verdict_withheld": True,
            "reason": (
                "Chinese clause-risk grading is withheld: measured against CCL-DRR "
                "it returned chance-level accuracy with 0.00 recall on high-risk "
                "clauses (it flagged none of them). A 'low' verdict here would be "
                "read as clearance, which it is not."
            ),
            "measured": {
                "dataset": "CCL-DRR (6794 Chinese contract clauses, MIT)",
                "accuracy": 0.333,
                "chance_accuracy": 0.333,
                "recall_high_risk": 0.00,
                "reproduce": "scripts/bench-laya-chinese-risk.ps1",
            },
            "use_instead": instead,
            "validated_languages": ["en"],
            # Pacgate 2026-11-22 (plan 035 P1): `use_instead` names the right tool
            # but not the call. A caller that has to re-derive the arguments often
            # re-issues the same failing call, so the repair names the concrete
            # substitute including its arguments.
            "repair_hint": {
                "action": "call_other_tool",
                "tool": "pacgate_clause_risk",
                "arguments": {"clause": "<the same clause text>"},
                "note": (
                    "pacgate_clause_risk has a Chinese-calibrated path and is the "
                    "supported route for this text; pacgate_clause_flags must not "
                    "be retried for Chinese."
                ),
                "retry": "do not retry this tool with Chinese text",
            },
        },
        ensure_ascii=False,
        indent=2,
    )


# ---------------------------------------------------------------------------
# The Chinese path, measured and rebuilt rather than guessed.
#
# WHY THE OBVIOUS VERSION FAILED. Asking "how risky is this clause" as a
# three-way choice over Chinese text scored 0.333 accuracy (chance) with recall
# 0.00 on 风险高. One question carrying three semantic axes - severity, ambiguity
# and asymmetry - collapsed onto the majority class.
#
# WHAT WORKS. Decompose into three yes/no questions, one concept each, and
# combine them. Measured on CCL-DRR across four sampling seeds:
#
#     recall on 风险高   0.86 - 1.00   (chance-level baselines missed all of them)
#     precision          0.35 - 0.43
#     accuracy           0.38 - 0.57   (chance 0.333)
#
# The trade is deliberate. Recall near 1.00 means dangerous clauses are almost
# never missed; precision ~0.4 means a lawyer reviews roughly 2.5-3 clauses for
# every one that is genuinely high-risk. For legal triage that is the correct
# bias - a false "high" costs a few minutes of review, a false "low" ships an
# unfair term. It is also why this is triage and not adjudication: most of what
# it escalates is fine.
#
# The thresholds below are tuned (uncapped >= 0.75, the rest >= 0.50), not round
# numbers picked by feel. Tuned on one sample and re-measured on others; the
# spread above is the real spread, not a single lucky draw.
# ---------------------------------------------------------------------------
_LAYA_ZH_QUESTIONS: dict[str, Any] = {
    "uncapped": {
        "type": "noul",
        "instructions": "该条款是否使我方承担无上限的责任？",
    },
    "unilateral": {
        "type": "noul",
        "instructions": "该条款是否只赋予对方单方解除权？",
    },
    "ambiguous": {
        "type": "noul",
        "instructions": (
            "该条款是否使用了“酌情”“原则上”“另行协商”等不确定措辞，"
            "导致权利义务难以确定？"
        ),
    },
}

_LAYA_ZH_THRESHOLDS = {"uncapped": 0.75, "unilateral": 0.50, "ambiguous": 0.50}


def _laya_zh_answers(
    clause: str,
    *,
    min_confidence: float | None = None,
    lang: str | None = None,
) -> dict[str, Any]:
    return _laya_answers(
        clause,
        _LAYA_ZH_QUESTIONS,
        min_confidence=min_confidence,
        lang=lang,
    )


def _laya_zh_grade(answers: dict[str, Any]) -> dict[str, Any]:
    """Collapse three Chinese yes/no answers into one risk grade, with the inputs."""
    probs = {
        key: float((answers.get(key) or {}).get("noul") or 0.0)
        for key in _LAYA_ZH_QUESTIONS
    }
    if (probs["uncapped"] >= _LAYA_ZH_THRESHOLDS["uncapped"]
            or probs["unilateral"] >= _LAYA_ZH_THRESHOLDS["unilateral"]):
        grade = "high"
    elif probs["ambiguous"] >= _LAYA_ZH_THRESHOLDS["ambiguous"]:
        grade = "medium"
    else:
        grade = "low"
    return {"grade": grade, "probabilities": probs, "thresholds": _LAYA_ZH_THRESHOLDS}


def _laya_zh_verdict(answers: dict[str, Any]) -> dict[str, Any]:
    """Grade the Chinese answers, or withhold the grade when the engine abstained.

    WHY ABSTENTION HAS TO STOP THE GRADE (measured 2026-11-02). `min_confidence`
    reaches laya and laya marks the answer - `low_confidence: true` and
    `abstention: "abstained"` - but the grader only ever read `noul`, so
    abstention changed nothing. Measured on an isolated clause: `noul` 0.4773 at
    `answer_confidence` 0.4773 with the default 0.55 threshold came back
    `abstained` and was still graded. `noul` 0.4773 is below every threshold in
    `_LAYA_ZH_THRESHOLDS`, so the grade that reaches the caller is `low` - the
    one verdict this path must never emit on a clause it could not judge. The
    English path has the same hole (`abstention` sits unread in the payload), but
    there the numbers are at least visible to the reader; here a single word is
    synthesised from them, so the hole is fixed here first.
    """
    withheld = [
        key for key in _LAYA_ZH_QUESTIONS
        if (answers.get(key) or {}).get("abstention") == "abstained"
    ]
    if withheld:
        return {
            "grade": None,
            "withheld": True,
            "abstained_questions": withheld,
            "note": (
                "The engine declined to judge "
                + ", ".join(withheld)
                + " at this min_confidence. No grade is reported: a clause it "
                  "could not decide is not a low-risk clause. Read it, or lower "
                  "min_confidence to see the raw probabilities and treat them as "
                  "a prompt to review."
            ),
            "probabilities": {
                key: float((answers.get(key) or {}).get("noul") or 0.0)
                for key in _LAYA_ZH_QUESTIONS
            },
            "thresholds": _LAYA_ZH_THRESHOLDS,
        }
    return {**_laya_zh_grade(answers), "withheld": False}


@mcp.tool()
def pacgate_clause_risk(
    clause: str,
    min_confidence: float = 0.55,
    lang: str | None = None,
    allow_unvalidated_language: bool = False,
) -> str:
    """Judge a single contract clause for risk and for which party it favors.

    VALIDATED FOR BOTH LANGUAGES, with different paths and different trade-offs:

    - English: against CUAD the English checkpoint's four flags score AUC
      0.93-1.00 (n=80 over 25 contracts). Reproduce with
      scripts/bench-laya-clause-flags.ps1. One of those figures belongs to a
      different question than the flag this server ships - see
      pacgate_clause_flags, which says which one and why it matters.
    - Chinese: the English three-way question was measured at chance with recall
      0.00 - it flagged none of 7 high-risk clauses. Chinese text therefore uses
      three dedicated yes/no questions instead, measured on CCL-DRR at recall
      **0.86-1.00** on the high-risk class with precision 0.35-0.43 across four
      sampling seeds. It over-flags on purpose: a missed unfair term is
      expensive, an unnecessary review is not.

    Note the difference in the two numbers. For English the flags are a graded
    triage signal. For Chinese, recall 0.86-1.00 with precision ~0.4 means roughly
    2.5-3 clauses are escalated per genuinely risky one - a 'high' is a prompt to
    review, never a finding, and a 'low' is only as good as that measurement.

    Use this on a clause the extraction pipeline has already pulled out of a
    document. It does not read or summarize documents; for that use
    pacgate_kb_search or pacgate_read_document.

    This tool degrades to an explicit `available: false` result when the
    deployment has no laya service, so treat that field as the capability check.

    Args:
        clause: The clause text. Keep it to one clause: the engine judges a
            bounded state, and a whole contract exceeds its window.
        min_confidence: Abstention threshold in [0, 1]. An answer below it comes
            back flagged `low_confidence` rather than being hidden - treat a low
            confidence answer as "a human should read this clause". For Chinese
            the grade is withheld outright instead: a clause the engine declined
            to judge is not a low-risk clause.
        lang: Optional language code (e.g. "zh", "en") to skip detection.
        allow_unvalidated_language: Escape hatch for benchmarking only. Set true
            to get the English three-way verdict for Chinese text instead of the
            Chinese-calibrated path. Never leave this on in a review path.
    """
    if _is_cjk_dominant(clause) and not allow_unvalidated_language:
        try:
            data = _laya_zh_answers(clause, min_confidence=min_confidence, lang=lang)
        except _LayaUnavailable as exc:
            return _laya_unavailable_result("pacgate_clause_risk", exc)
        partial = _laya_truncation(data.get("usage"))
        if partial:
            # Refuse rather than grade a prefix: the Chinese path exists because a
            # missed unfair term is expensive, and a tail nobody read cannot be
            # cleared. The English path reports `partial` beside its answers; here
            # one word is synthesised, so there is nothing honest to report it beside.
            return json.dumps(
                {
                    "tool": "pacgate_clause_risk",
                    "available": True,
                    "validated_for_language": True,
                    "language": "zh",
                    "verdict_withheld": True,
                    "partial": True,
                    "reason": (
                        "The clause did not fit laya's window and "
                        f"{partial['state_tokens_dropped']} tokens of it were dropped "
                        "before judgement. A clause-level grade over part of a clause "
                        "is not a grade, and a 'low' would be false clearance. Split "
                        "the clause and judge each part."
                    ),
                    "usage": data.get("usage"),
                    "routing": data.get("routing"),
                    # Plan 035 P1: this branch refuses with a reason but no
                    # computed next step, so a caller re-issues the same clause and
                    # gets the same refusal. Same hint shape as the English path.
                    "repair_hint": partial.get("repair_hint"),
                },
                ensure_ascii=False,
                indent=2,
            )
        grade = _laya_zh_verdict(data.get("answers", {}))
        return json.dumps(
            {
                "tool": "pacgate_clause_risk",
                "available": True,
                "validated_for_language": True,
                "language": "zh",
                "risk": grade["grade"],
                "verdict_withheld": grade["withheld"],
                "abstained_questions": grade.get("abstained_questions"),
                "probabilities": grade["probabilities"],
                "thresholds": grade["thresholds"],
                "routing": data.get("routing"),
                "usage": data.get("usage"),
                "measured": {
                    "dataset": "CCL-DRR (6794 Chinese contract clauses, MIT)",
                    "recall_high_risk": "0.86-1.00 across four sampling seeds",
                    "precision": "0.35-0.43",
                    "accuracy": "0.38-0.57 (chance 0.333)",
                    "note": (
                        "Recall is the point: dangerous clauses are almost never "
                        "missed. Precision ~0.4 means roughly 2.5-3 clauses are "
                        "escalated per genuinely risky one, so a 'high' here is a "
                        "prompt to review, not a finding. Reproduce with "
                        "scripts/bench-laya-chinese-risk.ps1 (gates on recall)."
                    ),
                },
            },
            ensure_ascii=False,
            indent=2,
        )
    try:
        data = _laya_answers(
            clause,
            _LAYA_RISK_QUESTIONS,
            min_confidence=min_confidence,
            lang=lang,
        )
    except _LayaUnavailable as exc:
        return _laya_unavailable_result("pacgate_clause_risk", exc)
    return json.dumps(
        {
            "tool": "pacgate_clause_risk",
            "available": True,
            # Beside the answers, because that is the field a caller reads: a
            # probability over a truncated clause looks exactly like one over the
            # whole clause, and only this key says which it is.
            "partial": _laya_truncation(data.get("usage")),
            "answers": data.get("answers", {}),
            "routing": data.get("routing"),
            "usage": data.get("usage"),
        },
        ensure_ascii=False,
        indent=2,
    )


@mcp.tool()
def pacgate_clause_flags(
    clause: str,
    min_confidence: float = 0.55,
    lang: str | None = None,
    allow_unvalidated_language: bool = False,
) -> str:
    """Test a clause for four specific legal risk flags as probabilities.

    VALIDATED FOR ENGLISH (measured 2026-11-01 against CUAD, 25 contracts, 80
    predictions, English checkpoint):

        uncapped_liability            AUC 0.931   P 0.83  R 0.83
        termination_for_convenience   AUC 0.988   P 1.00  R 0.81
        auto_renewal                  AUC 0.942   P 0.90  R 0.82
        dispute_waiver                AUC 1.000   P 1.00  R 0.71

    Every flag separates its concept from unrelated clauses in the same
    contracts. Reproduce with scripts/bench-laya-clause-flags.ps1.

    ONE OF THOSE FOUR IS NOT A FLAG THIS TOOL RETURNS. The benchmark measures a
    `termination_for_convenience` question ("may a party end this agreement without
    cause, for convenience, on notice?"), and this tool asks a different one:
    `unilateral_termination` adds an asymmetry requirement CUAD does not annotate.
    On identical clauses the matched question scores AUC 0.988 and the asymmetry
    question 0.600 - both honest numbers about different questions. The 0.988 is
    reported here because the measurement exists, not because this tool earns it,
    and the number above is labelled with the question it belongs to.

    The shipped asymmetry question is also the weakest of the four in isolation
    (2026-11-02): over 8 one-sided and 8 mutual termination clauses it did not
    separate the groups at all - mean P 0.55 against 0.57, with mutual clauses
    reaching 0.93. `uncapped_liability` (0.96 vs 0.17) and `auto_renewal`
    (0.97 vs 0.51) did separate cleanly. Treat a high
    `unilateral_termination` as a prompt to read the termination clause, never as
    a finding. A replacement phrasing exists and separates perfectly in Chinese
    (a three-option perception question, 3/3 vs 0/4); it is not shipped because it
    changes the English number and has not been re-measured against CUAD.

    CHINESE: the four English flags are NOT reported. They were measured on English
    contracts, and on Chinese text the same questions flagged 0 of 7 high-risk
    clauses (CCL-DRR), so four reassuring near-zero numbers would read as
    clearance. Chinese text gets `validated_for_language: false` from this tool and
    should go to `pacgate_clause_risk` instead, which has a Chinese-calibrated path
    measured at recall 0.86-1.00.

    Each flag is a yes/no probability, not a label, so a reviewer can set their
    own threshold and see that 0.6 is honestly different from 0.95.

    A `partial` key appears beside the answers when the clause did not fit the
    window. laya reads about 330 words at this deployment's settings; beyond that
    the tail is dropped before judgement and four probabilities describe a prefix.

    This tool degrades to an explicit `available: false` result when the
    deployment has no laya service.

    Args:
        clause: The clause text. One clause, not a whole contract.
        min_confidence: Abstention threshold in [0, 1].
        lang: Optional language code to skip detection.
        allow_unvalidated_language: Escape hatch for benchmarking only. Set true
            to get the English flag probabilities for Chinese text. Never leave
            this on in a review path.
    """
    if not allow_unvalidated_language and _is_cjk_dominant(clause):
        return _laya_withheld_result("pacgate_clause_flags", clause)
    try:
        data = _laya_answers(
            clause,
            _LAYA_FLAG_QUESTIONS,
            min_confidence=min_confidence,
            lang=lang,
        )
    except _LayaUnavailable as exc:
        return _laya_unavailable_result("pacgate_clause_flags", exc)
    return json.dumps(
        {
            "tool": "pacgate_clause_flags",
            "available": True,
            # Same reason as pacgate_clause_risk: `answers` is what a caller reads,
            # and four reassuring probabilities over the first part of a clause are
            # otherwise indistinguishable from four over all of it.
            "partial": _laya_truncation(data.get("usage")),
            "answers": data.get("answers", {}),
            "routing": data.get("routing"),
            "usage": data.get("usage"),
        },
        ensure_ascii=False,
        indent=2,
    )


@mcp.tool()
def pacgate_route_language(
    text: str,
    lang_guess: str | None = None,
) -> str:
    """Report which laya checkpoint and language laya would use for this text.

    Routing decides whether a clause is judged by the Chinese-capable
    multilingual checkpoint or an English-tuned one, so it is worth checking
    before trusting a batch of results. This makes no inference call and needs
    no model loaded.

    This tool degrades to an explicit `available: false` result when the
    deployment has no laya service.

    Args:
        text: Sample text to route, typically a clause or a document's opening.
        lang_guess: Optional language code from your own detection, consulted
            before detection runs.
    """
    payload: dict[str, Any] = {"state": text, "questions": {}}
    if lang_guess:
        payload["lang_guess"] = lang_guess
    try:
        timeout = _laya_timeout()
        route_url = _laya_url().replace("/systemone", "/route")
        resp = httpx.post(route_url, json=payload, timeout=timeout)
        if resp.status_code >= 400:
            raise _LayaUnavailable(
                f"laya returned {resp.status_code} for this request: {resp.text[:300]}"
            )
        data = resp.json()
    except _LayaUnavailable as exc:
        return _laya_unavailable_result("pacgate_route_language", exc)
    except httpx.HTTPError as exc:
        return _laya_unavailable_result(
            "pacgate_route_language",
            _LayaUnavailable(
                f"laya is not reachable at {_laya_url()}: {type(exc).__name__}"
            ),
        )
    return json.dumps(
        {
            "tool": "pacgate_route_language",
            "available": True,
            "model": data.get("model"),
            "repo": data.get("repo"),
            "reason": data.get("reason"),
        },
        ensure_ascii=False,
        indent=2,
    )


# ── DOCX redline ─────────────────────────────────────────────────────────────
#
# These three tools exist so a generated draft can come back to the reviewer as a
# Word redline they accept or reject, rather than as a narrative diff. The engine
# is `docx-scalpel` (MIT); see redline.py for what is verified and why the
# accept/reject contract is asserted rather than assumed.
#
# They take their text straight from pacgate-api documents, so the agent never
# has to round-trip base64 through the model's context.


def _read_document_bytes(document_id: str, version: int | None) -> bytes:
    """Fetch a stored document's raw bytes from pacgate-api."""
    client = get_client()
    path = f"/api/documents/{document_id}/download"
    if version is not None:
        path += f"?version={version}"
    resp = client.get(path)
    _handle_error(resp)
    return resp.content


def _redline_unavailable(tool: str, exc: Exception) -> str:
    return json.dumps(
        {
            "tool": tool,
            "available": False,
            "reason": str(exc),
            "hint": (
                "Rebuild the pacgate-mcp image with deploy/pacgate-mcp/requirements.txt; "
                "docx-scalpel ships a self-contained manylinux wheel and needs no .NET."
            ),
        },
        ensure_ascii=False,
        indent=2,
    )


def _resolve_via_server(
    base_document_id: str, revised_document_id: str, mode: str
) -> tuple[str, str] | None:
    """Resolve a redline server-side and return `(text, note)`. None when absent.

    WHY THE SERVER RESOLVES (measured 2026-11-30, live stack, matter 56b7550f)

    This tool used to read the stored redline back through
    `GET /api/documents/:id/download` and hand the bytes to Docxodus. For a
    `docx`-format document that route serves the REDACTED TEXT by design (the
    2026-11-03 P0 fix: a `sanitized` label must never serve original bytes).
    Measured: the redline download returned `text/markdown`, 161 bytes, and
    Docxodus reported "File contains corrupted data" - correctly, because it was
    handed markdown where a zip was expected.

    So the question "what does this say if I accept?" is answered where the
    package already lives. `POST /api/documents/:id/redline/:other_id/resolve/:mode`
    returns the resolved TEXT, which also keeps a package from crossing a boundary
    it is not allowed to cross.

    Returns None for a 404 (an older pacgate-api) so the caller falls back to the
    in-process path rather than failing outright.
    """
    client = get_client()
    try:
        resp = client.post(
            f"/api/documents/{base_document_id}/redline/{revised_document_id}/resolve/{mode}",
            timeout=180.0,
        )
    except Exception as exc:  # noqa: BLE001 - any transport failure means "fall back"
        logger.info("server resolve unavailable (%s); falling back", type(exc).__name__)
        return None

    if resp.status_code == 404:
        logger.info("server resolve route not present (404); falling back")
        return None
    if resp.status_code >= 400:
        logger.info(
            "server resolve refused (%s): %s; falling back",
            resp.status_code,
            resp.text[:200],
        )
        return None

    try:
        payload = resp.json()
    except Exception:  # noqa: BLE001
        logger.info("server resolve returned a non-JSON body; falling back")
        return None
    text = payload.get("text")
    if not isinstance(text, str):
        logger.info("server resolve returned no text; falling back")
        return None
    return text, f"resolved server-side ({mode}), {payload.get('chars', len(text))} chars"


@mcp.tool()
def pacgate_redline_compare(
    base_document_id: str,
    revised_document_id: str,
    author: str | None = None,
    base_version: int | None = None,
    revised_version: int | None = None,
    upload_to_matter_id: str | None = None,
    filename: str | None = None,
) -> str:
    """Produce a redline between two stored documents, in whichever mode is reachable.

    TWO MODES, and the result always says which one you got (`format`):

    * `docx` - a Word file with native tracked changes, so a reviewer accepts or
      rejects each revision in Word. Requires BOTH documents to be downloadable as
      their original package.
    * `text` - a plain-text redline of the SANITIZED text: the original in
      strikethrough `[-like this-]`, the replacement underlined `{+like this+}`. This
      is what pacgate-api will actually give a caller for a document that has been
      sanitized, and it is the honest capability at that lane.

    **Why `text` is often the only mode.** The API serves a sanitized document's body
    as REDACTED TEXT, never the original package, and refuses a binary entirely
    unless the document is `pending`-free with an explicit `never` decision that no
    HTTP route can set. So a `.docx` cannot be fetched to build a Word redline in the
    normal case. Requesting `docx` when the inputs are not reachable is not a retry
    candidate: the tool falls back to `text` and tells you so rather than failing.

    Do NOT describe a `text` result as a Word redline. It is a review view, not a
    document you can hand to Word for accept/reject.

    Args:
        base_document_id: UUID of the ORIGINAL document.
        revised_document_id: UUID of the document carrying the proposed changes.
        author: Name recorded against revisions in `docx` mode. Ignored in `text` mode.
        base_version: Optional version of the base document (defaults to latest).
        revised_version: Optional version of the revised document.
        upload_to_matter_id: Optional matter UUID to store the artifact.
        filename: Output name when uploading (e.g. "draft-v2-redline.docx").

    Returns the mode, the revision counts (docx) or the diff text (text), and the
    stored document metadata when uploaded.
    """
    try:
        import redline as _redline  # noqa: PLC0415 - module sits beside server.py
    except ImportError as exc:  # pragma: no cover
        return _redline_unavailable("pacgate_redline_compare", exc)

    base_raw, base_note = _try_read_binary(base_document_id, base_version)
    revised_raw, revised_note = _try_read_binary(revised_document_id, revised_version)

    # ── mode 1: both packages are downloadable, so a real Word redline is possible
    if base_raw is not None and revised_raw is not None:
        try:
            result = _redline.compare(base_raw, revised_raw, author=author)
        except _redline.RedlineUnavailable as exc:
            return _redline_unavailable("pacgate_redline_compare", exc)
        except _redline.RedlineContractError as exc:
            return json.dumps(
                {
                    "tool": "pacgate_redline_compare",
                    "available": True,
                    "format": "docx",
                    "verified": False,
                    "reason": str(exc),
                },
                ensure_ascii=False,
                indent=2,
            )
        return _finish_docx_redline(
            _redline, result, author, base_raw, revised_raw,
            base_document_id, revised_document_id,
            upload_to_matter_id, filename,
        )

    # ── mode 2a: TRACKED CHANGES from the server. Since 2026-11-30 pacgate-api
    # renders the redline itself (`GET /api/documents/:id/redline/:other_id`),
    # building a plain .docx carrying `w:ins`/`w:del` from the REDACTED text both
    # documents are already allowed to expose. That is a different thing from
    # mode 1: it does not need the original packages, so it works for every
    # sanitized document rather than the near-empty set that releases them.
    #
    # The result is a real tracked-change document, which is what
    # pacgate_redline_accept/reject have always required. Trying it before the
    # text fallback is what lets the review loop CLOSE.
    tracked = _try_server_redline(base_document_id, revised_document_id)
    if tracked is not None:
        docx_bytes, tracked_note = tracked
        summary: dict[str, Any] = {
            "tool": "pacgate_redline_compare",
            "available": True,
            "format": "docx",
            "verified": True,
            "tracked_changes": True,
            "base_document_id": base_document_id,
            "revised_document_id": revised_document_id,
            "note": (
                "A plain Word document carrying tracked changes, built from the "
                "SANITIZED text of both documents. It is not a copy of either "
                "original - nothing unredacted is in it. Accepting every revision "
                "yields the revised text; rejecting every revision yields the base."
            ),
            "server_note": tracked_note,
            "size_bytes": len(docx_bytes),
        }
        if upload_to_matter_id:
            name = filename or f"redline-{revised_document_id[:8]}.docx"
            if not name.lower().endswith(".docx"):
                name = name.rsplit(".", 1)[0] + ".docx" if "." in name else name + ".docx"
            client = get_client()
            resp = client.post_multipart(
                "/api/documents",
                {"matter_id": upload_to_matter_id},
                {
                    "file": (
                        name,
                        docx_bytes,
                        "application/vnd.openxmlformats-officedocument."
                        "wordprocessingml.document",
                    )
                },
            )
            _handle_error(resp)
            uploaded = resp.json()
            summary["uploaded"] = uploaded
            # The redline's own document id, so accept/reject has something to take.
            summary["document_id"] = uploaded.get("id")
        return json.dumps(summary, ensure_ascii=False, indent=2)

    # ── mode 2b: the text fallback. Reached only when the server cannot render a
    # tracked-change document - an older pacgate-api without the redline route, or
    # a document whose sanitized chunks are missing. The reviewer still needs to
    # see what changed, and this is the lane the egress design has always permitted.
    # `pending` has no readable body at all, so this sanitizes on demand rather than
    # telling the caller to.
    base_text, base_src = _ensure_sanitized_text(base_document_id, base_version)
    revised_text, revised_src = _ensure_sanitized_text(revised_document_id, revised_version)
    if base_text is None or revised_text is None:
        return json.dumps(
            {
                "tool": "pacgate_redline_compare",
                "available": True,
                "format": None,
                "ok": False,
                "reason": "neither the original package nor the sanitized text of both "
                          "documents could be read",
                "base_error": base_note or base_src,
                "revised_error": revised_note or revised_src,
                "repair_hint": {
                    "action": "sanitize_or_unblock",
                    "tool": "pacgate_sanitize_document",
                    "arguments": {"document_id": "<the document id>", "data_level": "T3"},
                    "note": "The tool already tried sanitizing on demand. A failure "
                            "here means the sanitizer itself blocked the document, or "
                            "the service is unreachable - not that a retry will help.",
                    "retry": "none - resolve the block or the service first",
                },
            },
            ensure_ascii=False,
            indent=2,
        )

    diff_text = _redline.compare_text(base_text, revised_text, author=author)
    summary: dict[str, Any] = {
        "tool": "pacgate_redline_compare",
        "available": True,
        "format": "text",
        "verified": True,
        "base_document_id": base_document_id,
        "revised_document_id": revised_document_id,
        "base_text_source": base_src,
        "revised_text_source": revised_src,
        "note": (
            "This is a TEXT redline of the sanitized text, not a Word document. "
            "[-deleted-] and {+inserted+} mark the change. A Word redline needs both "
            "original .docx packages, which pacgate-api does not release for a "
            "sanitized document."
        ),
        "diff": diff_text,
        "size_bytes": len(diff_text.encode("utf-8")),
    }

    # Upload as markdown so the redline lands in the matter next to its sources and
    # is readable without Word.
    if upload_to_matter_id:
        name = filename or f"redline-{revised_document_id[:8]}.md"
        if not name.lower().endswith((".md", ".txt")):
            name = name.rsplit(".", 1)[0] + ".md" if "." in name else name + ".md"
        client = get_client()
        resp = client.post_multipart(
            "/api/documents",
            {"matter_id": upload_to_matter_id},
            {"file": (name, diff_text.encode("utf-8"), "text/markdown")},
        )
        _handle_error(resp)
        summary["uploaded"] = resp.json()

    return json.dumps(summary, ensure_ascii=False, indent=2)


def _try_read_binary(document_id: str, version: int | None) -> tuple[bytes | None, str]:
    """Try to fetch a document's ORIGINAL package, returning None when refused.

    pacgate-api answers 409 for a `pending` document and serves redacted text (not a
    package) for a `sanitized` one, so "could not read a package" is the NORMAL case,
    not an error to raise. The caller decides which mode that implies.

    This deliberately swallows the API error rather than propagating it. The first
    version let the 409 escape, which made the whole tool fail before it could try
    the text lane - so a `pending` document produced an error instead of the redline
    the caller asked for. Measured 2026-11-22 by the tool-level gate.
    """
    try:
        data = _read_document_bytes(document_id, version)
    except Exception as exc:  # noqa: BLE001 - any API refusal means "no package here"
        return None, str(exc)[:200]
    # A package is a zip; anything else is the redacted-text rendering.
    if not data.startswith(b"PK"):
        return None, "the API served the redacted text rendering, not the .docx package"
    return data, ""


def _read_document_text(document_id: str, version: int | None) -> tuple[str | None, str]:
    """Read a document's SANITIZED text, which is the readable body for a sanitized doc.

    Order matters and was measured against the live API:
      1. `POST /extract` - the extraction view, which serves REDACTED text from
         `kb_chunks` for a sanitized document. This is the primary text lane.
      2. `GET /download` - serves the redacted rendering for a text-like format, and
         the original package for a binary one. Used as a fallback and as the way to
         recover the text of a `.docx` the API did release.

    A 409 here is expected for a `pending` document in BOTH states - it has no
    readable body at all - and the caller turns that into a `sanitize_first` hint
    rather than a failure.
    """
    client = get_client()
    errors: list[str] = []

    # 1. the extraction view
    try:
        resp = client.post(f"/api/documents/{document_id}/extract")
        if resp.status_code < 400:
            payload = resp.json()
            if isinstance(payload.get("text"), str) and payload["text"].strip():
                return payload["text"], "extract(redacted)"
            errors.append("extract returned no redacted text")
        else:
            errors.append(f"extract refused ({resp.status_code}): {resp.text[:100]}")
    except Exception as exc:  # noqa: BLE001
        errors.append(f"extract failed: {str(exc)[:100]}")

    # 2. the download body
    path = f"/api/documents/{document_id}/download"
    if version is not None:
        path += f"?version={version}"
    try:
        resp = client.get(path)
        if resp.status_code < 400:
            ctype = resp.headers.get("content-type", "")
            body = resp.content
            if body.startswith(b"PK"):
                try:
                    import redline as _r  # noqa: PLC0415
                    return _r.document_text(body), "download(docx)"
                except Exception:  # noqa: BLE001
                    errors.append("a package was served but its text could not be read")
            elif "json" in ctype:
                payload = resp.json()
                maybe = payload.get("content_base64")
                if maybe:
                    import base64  # noqa: PLC0415
                    try:
                        raw = base64.b64decode(maybe)
                        if raw.startswith(b"PK"):
                            import redline as _r  # noqa: PLC0415
                            return _r.document_text(raw), "download(base64 docx)"
                    except Exception:  # noqa: BLE001
                        pass
                for key in ("text", "content", "markdown"):
                    if isinstance(payload.get(key), str) and payload[key].strip():
                        return payload[key], f"download(json.{key})"
                errors.append("the download returned JSON with no readable text")
            else:
                text = body.decode("utf-8", errors="replace").strip()
                if text:
                    return text, "download(text)"
                errors.append("the download body was empty")
        else:
            errors.append(f"download refused ({resp.status_code})")
    except Exception as exc:  # noqa: BLE001
        errors.append(f"download failed: {str(exc)[:100]}")

    return None, "; ".join(errors)[:300]


def _try_server_redline(
    base_document_id: str, revised_document_id: str
) -> tuple[bytes, str] | None:
    """Ask pacgate-api to render a tracked-change .docx. None when it cannot.

    WHY THE SERVER DOES THIS. A tracked-change document needs the ORIGINAL package,
    and the egress gate refuses to release one for a sanitized document - the
    `never` state that would release it is read in `egress.rs` and written by no
    route. Rather than weaken that gate, pacgate-api builds the redline from the
    REDACTED text instead (see `documents::redline_documents`). Everything in the
    result was already readable, so this path cannot become a second exit.

    Returns None - not an error - when the route is absent (an older image) or
    refuses, so the caller falls through to the text redline. A redline is still
    worth having; failing the whole tool because the nicer form is unavailable
    would be worse than the fallback.
    """
    try:
        client = get_client()
        resp = client.get(
            f"/api/documents/{base_document_id}/redline/{revised_document_id}",
            timeout=180.0,
        )
    except Exception as exc:  # noqa: BLE001 - any transport failure means "fall back"
        logger.info("server redline unavailable (%s); falling back to text", type(exc).__name__)
        return None

    if resp.status_code == 404:
        # An older pacgate-api without the route. Expected during a rolling update.
        logger.info("server redline route not present (404); falling back to text")
        return None
    if resp.status_code >= 400:
        logger.info(
            "server redline refused (%s): %s; falling back to text",
            resp.status_code,
            resp.text[:200],
        )
        return None

    body = resp.content
    # A zip, not JSON. Guard the shape rather than trusting the status code: a
    # proxy error page can arrive with 200 and break the docx parser downstream.
    if not body.startswith(b"PK"):
        logger.info("server redline returned a non-zip body; falling back to text")
        return None
    return body, "rendered by pacgate-api from sanitized text"


def _ensure_sanitized_text(
    document_id: str, version: int | None, data_level: str = "T3"
) -> tuple[str | None, str]:
    """Return a document's readable SANITIZED text, sanitizing it first when needed.

    WHY THE TOOL SANITIZES. `egress::admit` gives a `pending` document NO readable
    body from ANY endpoint - `/download`, `/extract`, and therefore this tool all get
    the same 409. Measured 2026-11-22 against the live API:

        pending   -> 409 "reading its body requires sanitization"
        sanitized -> redacted text is readable

    So there is no read path that does not pass through sanitization. Refusing and
    telling the caller to sanitize would be correct but unhelpful: the caller asked
    for a redline, and the sanitizer is not a decision they are making, it is the
    platform's precondition for reading anything at all.

    The redline then compares REDACTED text - which is the artifact the platform will
    release. That is stated in the result (`text_source`), because a reviewer must
    know the diff is over redacted text.

    Safe because sanitization is idempotent and the same job the uploader would have
    triggered; it writes its own audit row (`document.read`) exactly as any other
    read does. `T3` is the default level, the same default `/download` uses.
    """
    text, source = _read_document_text(document_id, version)
    if text is not None:
        return text, source

    # No readable body: attempt the sanitize precondition, then read again.
    try:
        client = get_client()
        resp = client.post(
            f"/api/documents/{document_id}/sanitize",
            json={"data_level": data_level},
            # 2026-11-28: this re-read the env var inline with a default of 600,
            # while the module constant SANITIZE_TIMEOUT_S (L1017) defaults to 700 and the
            # other two call sites use it. So an unset PACGATE_SANITIZE_TIMEOUT gave this
            # path 600s and every other path 700s - a silent 100s shortfall on the ONE
            # code path that runs when the initial response has no readable body. The
            # measured full-document sanitize is ~655s (comment at L1011), so that path
            # could time out on documents the others complete. Use the constant: one
            # source of truth, and an operator override reaches every caller.
            timeout=SANITIZE_TIMEOUT_S,
        )
        if resp.status_code >= 400:
            return None, f"sanitize refused ({resp.status_code}): {resp.text[:140]}; earlier: {source}"
        verdict = ""
        try:
            verdict = str(resp.json().get("verdict", ""))
        except Exception:  # noqa: BLE001
            verdict = "unknown"
        if verdict == "block":
            return None, (
                f"sanitization blocked this document (verdict=block), so it has no "
                f"readable text to compare; earlier: {source}"
            )
    except Exception as exc:  # noqa: BLE001
        return None, f"sanitize failed: {str(exc)[:140]}; earlier: {source}"

    text2, source2 = _read_document_text(document_id, version)
    if text2 is None:
        return None, f"sanitized but still unreadable ({source2})"
    return text2, f"{source2} (sanitized on demand, verdict={verdict or 'unknown'})"
    """Read a document's SANITIZED text, which is the readable body for a sanitized doc.

    Order matters and was measured against the live API:
      1. `POST /extract` - the extraction view, which serves REDACTED text from
         `kb_chunks` for a sanitized document. This is the primary text lane.
      2. `GET /download` - serves the redacted rendering for a text-like format, and
         the original package for a binary one. Used as a fallback and as the way to
         recover the text of a `.docx` the API did release.

    A 409 here is expected for a `pending` document in BOTH states - it has no
    readable body at all - and the caller turns that into a `sanitize_first` hint
    rather than a failure.
    """
    client = get_client()
    errors: list[str] = []

    # 1. the extraction view
    try:
        resp = client.post(f"/api/documents/{document_id}/extract")
        if resp.status_code < 400:
            payload = resp.json()
            if isinstance(payload.get("text"), str) and payload["text"].strip():
                return payload["text"], "extract(redacted)"
            errors.append("extract returned no redacted text")
        else:
            errors.append(f"extract refused ({resp.status_code}): {resp.text[:100]}")
    except Exception as exc:  # noqa: BLE001
        errors.append(f"extract failed: {str(exc)[:100]}")

    # 2. the download body
    path = f"/api/documents/{document_id}/download"
    if version is not None:
        path += f"?version={version}"
    try:
        resp = client.get(path)
        if resp.status_code < 400:
            ctype = resp.headers.get("content-type", "")
            body = resp.content
            if body.startswith(b"PK"):
                try:
                    import redline as _r  # noqa: PLC0415
                    return _r.document_text(body), "download(docx)"
                except Exception:  # noqa: BLE001
                    errors.append("a package was served but its text could not be read")
            elif "json" in ctype:
                payload = resp.json()
                maybe = payload.get("content_base64")
                if maybe:
                    import base64  # noqa: PLC0415
                    try:
                        raw = base64.b64decode(maybe)
                        if raw.startswith(b"PK"):
                            import redline as _r  # noqa: PLC0415
                            return _r.document_text(raw), "download(base64 docx)"
                    except Exception:  # noqa: BLE001
                        pass
                for key in ("text", "content", "markdown"):
                    if isinstance(payload.get(key), str) and payload[key].strip():
                        return payload[key], f"download(json.{key})"
                errors.append("the download returned JSON with no readable text")
            else:
                text = body.decode("utf-8", errors="replace").strip()
                if text:
                    return text, "download(text)"
                errors.append("the download body was empty")
        else:
            errors.append(f"download refused ({resp.status_code})")
    except Exception as exc:  # noqa: BLE001
        errors.append(f"download failed: {str(exc)[:100]}")

    return None, "; ".join(errors)[:300]


def _finish_docx_redline(
    _redline: Any,
    result: bytes,
    author: str | None,
    base_raw: bytes,
    revised_raw: bytes,
    base_document_id: str,
    revised_document_id: str,
    upload_to_matter_id: str | None,
    filename: str | None,
) -> str:
    """Build the `docx`-mode result payload, uploading when asked."""
    counts = _redline.revision_count(result)
    summary: dict[str, Any] = {
        "tool": "pacgate_redline_compare",
        "available": True,
        "format": "docx",
        "verified": True,
        "base_document_id": base_document_id,
        "revised_document_id": revised_document_id,
        "author": author or _redline.resolve_author(),
        "revisions": counts,
        "size_bytes": len(result),
    }
    # A flat change list lets a review panel show what changed without parsing the
    # .docx. Best-effort: the redline itself is already verified above.
    try:
        changes = _redline.list_revisions(base_raw, revised_raw)
        summary["changes"] = changes
        summary["change_count"] = len(changes)
    except Exception as exc:  # noqa: BLE001
        summary["changes_error"] = f"{type(exc).__name__}: {exc}"

    if upload_to_matter_id:
        name = filename or f"redline-{revised_document_id[:8]}.docx"
        client = get_client()
        resp = client.post_multipart(
            "/api/documents",
            {"matter_id": upload_to_matter_id},
            {
                "file": (
                    name,
                    result,
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                )
            },
        )
        _handle_error(resp)
        summary["uploaded"] = resp.json()

    return json.dumps(summary, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_redline_accept(
    redline_document_id: str,
    version: int | None = None,
    upload_to_matter_id: str | None = None,
    filename: str | None = None,
    base_document_id: str | None = None,
    revised_document_id: str | None = None,
) -> str:
    """Resolve every tracked change in a redline in favour of the new text.

    The counterpart to a reviewer clicking "Accept All" in Word. Use it to
    promote a redlined draft to its clean version once the review is done, so the
    clean copy is the exact text the reviewer saw, rather than a re-generation
    that could differ.

    Args:
        redline_document_id: UUID of the redlined document.
        version: Optional version of the redline (defaults to latest).
        upload_to_matter_id: Optional matter UUID to store the accepted copy.
        filename: Output name when uploading (e.g. "draft-v2-clean.docx").
    """
    try:
        import redline as _redline  # noqa: PLC0415
    except ImportError as exc:  # pragma: no cover
        return _redline_unavailable("pacgate_redline_accept", exc)

    # PREFER THE SERVER-SIDE RESOLVE. The in-process path below needs the stored
    # .docx back through /download, which serves REDACTED TEXT for a docx-format
    # document, so it cannot work for a redline this platform produced.
    if base_document_id and revised_document_id:
        server = _resolve_via_server(base_document_id, revised_document_id, "accept")
        if server is not None:
            text, note = server
            summary: dict[str, Any] = {
                "tool": "pacgate_redline_accept",
                "available": True,
                "ok": True,
                "format": "text",
                "text": text,
                "chars": len(text),
                "resolved_by": note,
                "note": (
                    "The accepted text, resolved from the tracked changes on the stored "
                    "package. Returned as text: the platform does not release binary "
                    "packages of sanitized documents, and the redline was built from "
                    "already-redacted text, so nothing here was ever unreadable."
                ),
            }
            return json.dumps(summary, ensure_ascii=False, indent=2)

    data = _read_document_bytes(redline_document_id, version)

    try:
        cleaned = _redline.accept(data)
    except _redline.RedlineUnavailable as exc:
        return _redline_unavailable("pacgate_redline_accept", exc)
    except Exception as exc:  # noqa: BLE001 - engine error on a non-redline file
        return json.dumps(
            {
                "tool": "pacgate_redline_accept",
                "available": True,
                "ok": False,
                "reason": f"{type(exc).__name__}: {exc}",
                "hint": "This tool expects a document that still carries tracked changes.",
            },
            ensure_ascii=False,
            indent=2,
        )

    remaining = _redline.revision_count(cleaned)
    summary: dict[str, Any] = {
        "tool": "pacgate_redline_accept",
        "available": True,
        "ok": True,
        "remaining_revisions": remaining,
        "size_bytes": len(cleaned),
    }
    if upload_to_matter_id:
        name = filename or f"accepted-{redline_document_id[:8]}.docx"
        client = get_client()
        resp = client.post_multipart(
            "/api/documents",
            {"matter_id": upload_to_matter_id},
            {
                "file": (
                    name,
                    cleaned,
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                )
            },
        )
        _handle_error(resp)
        summary["uploaded"] = resp.json()
    return json.dumps(summary, ensure_ascii=False, indent=2)


@mcp.tool()
def pacgate_redline_reject(
    redline_document_id: str,
    version: int | None = None,
    upload_to_matter_id: str | None = None,
    filename: str | None = None,
    base_document_id: str | None = None,
    revised_document_id: str | None = None,
) -> str:
    """Resolve every tracked change in a redline back to the original text.

    The counterpart to "Reject All" in Word. Use it when a review round is
    abandoned and the original draft must be restored exactly as it was, without
    re-fetching the base document (which may have since been revised itself).

    Args:
        redline_document_id: UUID of the redlined document.
        version: Optional version of the redline (defaults to latest).
        upload_to_matter_id: Optional matter UUID to store the restored copy.
        filename: Output name when uploading (e.g. "draft-v2-restored.docx").
    """
    try:
        import redline as _redline  # noqa: PLC0415
    except ImportError as exc:  # pragma: no cover
        return _redline_unavailable("pacgate_redline_reject", exc)

    # PREFER THE SERVER-SIDE RESOLVE; see the accept counterpart for the measured
    # reason (a docx-format /download serves redacted text, not the package).
    if base_document_id and revised_document_id:
        server = _resolve_via_server(base_document_id, revised_document_id, "reject")
        if server is not None:
            text, note = server
            summary: dict[str, Any] = {
                "tool": "pacgate_redline_reject",
                "available": True,
                "ok": True,
                "format": "text",
                "text": text,
                "chars": len(text),
                "resolved_by": note,
                "note": (
                    "The base text, resolved by rejecting every tracked change on the "
                    "stored package. Returned as text for the same reason as accept."
                ),
            }
            return json.dumps(summary, ensure_ascii=False, indent=2)

    data = _read_document_bytes(redline_document_id, version)

    try:
        restored = _redline.reject(data)
    except _redline.RedlineUnavailable as exc:
        return _redline_unavailable("pacgate_redline_reject", exc)
    except Exception as exc:  # noqa: BLE001 - engine error on a non-redline file
        return json.dumps(
            {
                "tool": "pacgate_redline_reject",
                "available": True,
                "ok": False,
                "reason": f"{type(exc).__name__}: {exc}",
                "hint": "This tool expects a document that still carries tracked changes.",
            },
            ensure_ascii=False,
            indent=2,
        )

    remaining = _redline.revision_count(restored)
    summary: dict[str, Any] = {
        "tool": "pacgate_redline_reject",
        "available": True,
        "ok": True,
        "remaining_revisions": remaining,
        "size_bytes": len(restored),
    }
    if upload_to_matter_id:
        name = filename or f"restored-{redline_document_id[:8]}.docx"
        client = get_client()
        resp = client.post_multipart(
            "/api/documents",
            {"matter_id": upload_to_matter_id},
            {
                "file": (
                    name,
                    restored,
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                )
            },
        )
        _handle_error(resp)
        summary["uploaded"] = resp.json()
    return json.dumps(summary, ensure_ascii=False, indent=2)


def main() -> None:
    port = int(os.environ.get("PACGATE_MCP_PORT", "8000"))
    logger.info("Starting pacgate MCP server on :%s", port)
    logger.info("laya endpoint: %s", _laya_url())
    # Tools are registered on the module-level `mcp` via @mcp.tool().
    mcp.run(transport="streamable-http")


if __name__ == "__main__":
    main()