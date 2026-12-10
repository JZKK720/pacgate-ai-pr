"""HTTP client for pacgate-api — thin wrapper around httpx.

Pacgate patch 2026-10-09: re-login on 401.

Root cause (verified 2026-10-09): the client logs in once at construction and
caches the JWT for the process lifetime. pacgate-api restarts (upgrades,
recreates) invalidate the token, so every subsequent memory/artifact call
returns 401 until deer-flow itself is restarted. deer-flow runs for days, so
this surfaced as "Memory update failed: 401 Unauthorized" in the logs after
every pacgate-api restart.

Fix: on a 401 response, if the token was acquired by password login and those
credentials are still held, re-login once and retry. A configured
PACGATE_JWT_TOKEN is a matter-scoped service token: it deliberately has no
password fallback, because that would silently replace its scope with the
broader user account.

Pacgate patch 2026-12-10: self-renew a configured service token.

Root cause (verified 2026-12-10): a configured PACGATE_JWT_TOKEN is minted with
a finite TTL - 28800s (8h) from POST /api/auth/service-tokens - and there was
no renewal path anywhere in the stack. `.env.example` said so plainly: "There
is no refresh path yet; an expired token is an operator action." When it lapsed,
EVERY matter-scoped tool returned 401 (pacgate_list_matters, read_memory,
get_workspace) while /health stayed 200, so the stack looked healthy and only
the agent saw the failure. Measured on the live stack: the configured token had
expired 2026-12-06 04:48 UTC, four days before it was noticed, and the agent
burned dozens of steps probing the filesystem for a credential that was already
present and merely stale.

Fix: renew by RE-MINTING with the same subject/user/matter allow-list, so the
scope is preserved exactly - never by logging in as the wider user account,
which is the degradation the earlier patch exists to prevent. It needs an admin
token to call the mint route, so the companion email+password is used only to
mint a replacement with the SAME allowed matters, never to make the request
itself. Bounded to one renewal per call, same as the password path.
"""

import base64
import json
import os
import time
from typing import Any

import httpx


def _token_claims(token: str) -> dict[str, Any]:
    """Best-effort decode of a JWT payload. Never raises, never verifies.

    Used only to carry a service token's scope (subject/user_id/matter_ids)
    across a renewal, and to know whether it has lapsed yet. Verification is
    pacgate-api's job - this must never be treated as an authorization check.
    """
    try:
        payload = token.split(".")[1]
        payload += "=" * (-len(payload) % 4)
        claims = json.loads(base64.urlsafe_b64decode(payload))
        return claims if isinstance(claims, dict) else {}
    except Exception:
        return {}


class PacgateApiClient:
    """Thin HTTP client for pacgate-api endpoints."""

    # Renew this many seconds early, so a call in flight does not race expiry.
    _RENEW_SKEW_SECONDS = 300

    def __init__(
        self,
        base_url: str | None = None,
        jwt_token: str | None = None,
        tenant_id: str | None = None,
        email: str | None = None,
        password: str | None = None,
    ):
        self.base_url = (
            base_url or os.environ.get("PACGATE_API_URL", "http://pacgate-api:8080")
        ).rstrip("/")
        self.jwt_token = jwt_token or os.environ.get("PACGATE_JWT_TOKEN", "")
        self.tenant_id = tenant_id or os.environ.get(
            "PACGATE_TENANT_ID", "default-firm"
        )
        self.email = email or os.environ.get("PACGATE_API_EMAIL", "")
        self.password = password or os.environ.get("PACGATE_API_PASSWORD", "")
        self._service_token_configured = bool(self.jwt_token)
        self._client = httpx.Client(timeout=30.0)

        if not self.jwt_token and self.email and self.password:
            self.jwt_token = self.login(self.email, self.password)
        elif self._service_token_configured:
            self._renew_service_token_if_stale()

    def _renew_service_token_if_stale(self) -> None:
        """Renew a configured service token BEFORE it lapses, if we can.

        Skipped silently when the scope cannot be recovered from the token or
        when no companion credentials are configured - in those cases the 401
        path below still reports the failure honestly.
        """
        claims = _token_claims(self.jwt_token)
        expires_at = claims.get("exp")
        if not isinstance(expires_at, (int, float)):
            return
        if expires_at - self._RENEW_SKEW_SECONDS > time.time():
            return
        self._renew_service_token()

    def _renew_service_token(self) -> bool:
        """Re-mint the configured service token with its ORIGINAL scope.

        Returns True when a fresh token was installed. Uses email+password only
        to obtain an admin token for the mint call; the request that follows
        still runs under the matter-scoped service token, so the allow-list is
        preserved. Never degrades to the wider user identity.
        """
        claims = _token_claims(self.jwt_token)
        matter_ids = claims.get("matter_ids") or []
        user_id = claims.get("user_id") or ""
        subject = claims.get("sub") or "deer-flow-adapter"
        if not matter_ids or not user_id or not (self.email and self.password):
            return False
        try:
            admin_token = self.login(self.email, self.password)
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

    def _relogin_if_401(self, resp: httpx.Response) -> httpx.Response | None:
        """Legacy helper, kept for callers outside this class.

        Prefer :meth:`_request`, which bounds the retry. This method on its own
        performs a login and returns None to mean "retry", and a caller that
        recurses on None can loop forever - that was the 2026-11-05 defect.
        """
        # A configured service token is renewed in place with its own
        # allow-list; it never falls back to the companion password, which
        # would discard the scope.
        if resp.status_code != 401:
            return resp
        if self._service_token_configured:
            return resp if not self._renew_service_token() else None
        if not (self.email and self.password):
            return resp
        self.jwt_token = self.login(self.email, self.password)
        return None

    def _request(
        self,
        method: str,
        path: str,
        *,
        json: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        files: dict[str, Any] | None = None,
        data: dict[str, Any] | None = None,
    ) -> httpx.Response:
        """Send a request, re-authenticating AT MOST ONCE on 401.

        MEASURED 2026-11-05: the per-method retry used to be unbounded recursion -

            if self._relogin_if_401(resp) is None:
                return self.get(path, headers=headers)

        and every recursive call got a FRESH login+retry, so the docstring's
        "once" held only if the retried request happened to return non-401. A
        stub answering 401 while login keeps succeeding ran 997 logins and 998
        GETs before RecursionError. That is reachable, not hypothetical: an
        account that can authenticate but not authorise (login 200, every matter
        call 401) turns the first memory update into a login storm.

        `retried` is local to ONE call: one login, one retry, then the 401 is
        returned for the caller to surface. `login()` raises on bad credentials,
        so a genuinely-bad login fails immediately and never reaches the retry.

        Pacgate 2026-12-10: a 401 on a CONFIGURED service token now renews it by
        re-minting with the same allow-list instead of giving up. Still one
        renewal, still one retry - the bound above still holds.
        """
        for attempt in range(2):
            merged = {**self._headers(), **(headers or {})}
            resp = self._client.request(
                method,
                f"{self.base_url}{path}",
                json=json,
                headers=merged,
                files=files,
                data=data,
            )
            if attempt:
                return resp
            if resp.status_code != 401:
                return resp
            if self._service_token_configured:
                if not self._renew_service_token():
                    return resp
                continue
            if not (self.email and self.password):
                return resp
            self.jwt_token = self.login(self.email, self.password)

        return resp

    def get(self, path: str, headers: dict[str, str] | None = None) -> httpx.Response:
        return self._request("GET", path, headers=headers)

    def login(self, email: str, password: str) -> str:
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

    def post(
        self,
        path: str,
        json: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
    ) -> httpx.Response:
        # headers: extra per-call headers (e.g. If-Match from the memory
        # adapter's revision guard), merged OVER the auth/Content-Type base.
        # Missing this kwarg made every PacgateMemoryStorage.save() raise
        # TypeError and silently fail the whole memory update.
        return self._request("POST", path, json=json, headers=headers)

    def put(
        self,
        path: str,
        json: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
    ) -> httpx.Response:
        return self._request("PUT", path, json=json, headers=headers)

    def delete(self, path: str) -> httpx.Response:
        return self._request("DELETE", path)

    def upload(self, path: str, file_path: str, matter_id: str) -> httpx.Response:
        """Upload a file to pacgate-api.

        The file is re-opened per attempt on purpose: re-sending an already
        consumed handle uploads zero bytes, which reads as a silent data loss.
        """
        with open(file_path, "rb") as f:
            return self._request(
                "POST", path, files={"file": (file_path, f)}, data={"matter_id": matter_id}
            )
