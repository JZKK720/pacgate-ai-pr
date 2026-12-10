import base64
import json
import os
import unittest

import httpx

from pacgate_deerflow_adapter.client import PacgateApiClient, _token_claims


def _jwt(payload: dict) -> str:
    """Build an unsigned JWT-shaped string. Decode-only; never verified."""

    def seg(d: dict) -> str:
        raw = json.dumps(d).encode()
        return base64.urlsafe_b64encode(raw).decode().rstrip("=")

    return f"{seg({'alg': 'HS256', 'typ': 'JWT'})}.{seg(payload)}.sig"


SCOPE = {
    "sub": "deer-flow-frontend",
    "user_id": "user-1",
    "matter_ids": ["matter-a"],
}


class _ClientCase(unittest.TestCase):
    """Keeps every case hermetic.

    PacgateApiClient() falls back to PACGATE_* environment variables, so a real
    PACGATE_JWT_TOKEN on the test machine would otherwise leak into these cases
    and make them pass or fail depending on who runs them.
    """

    _ENV_KEYS = (
        "PACGATE_JWT_TOKEN",
        "PACGATE_API_EMAIL",
        "PACGATE_API_PASSWORD",
        "PACGATE_API_URL",
    )

    def setUp(self):
        self._saved = {k: os.environ.pop(k, None) for k in self._ENV_KEYS}

    def tearDown(self):
        for key, value in self._saved.items():
            if value is not None:
                os.environ[key] = value
            else:
                os.environ.pop(key, None)

    def _client(self, handler, token):
        client = PacgateApiClient(
            base_url="http://pacgate-api:8080",
            jwt_token=token,
            email="svc@pacgate.local",
            password="not-a-real-secret",
        )
        client._client = httpx.Client(transport=httpx.MockTransport(handler))
        return client


class ServiceTokenRenewalTests(_ClientCase):
    def test_expired_scoped_token_is_reminted_and_the_call_retried(self):
        """The 2026-12-10 defect: an 8h service token lapsed and nothing renewed it.

        An operator-minted token had no refresh path, so every matter-scoped
        call returned 401 forever while /health stayed 200 - the stack looked
        healthy and only the agent saw the failure. Measured live: the token had
        expired 2026-12-06 04:48 UTC, four days before anyone noticed.
        """
        requests = []

        def handler(request: httpx.Request) -> httpx.Response:
            requests.append(request.url.path)
            if request.url.path == "/api/auth/login":
                return httpx.Response(200, json={"token": "ADMIN-TOKEN"})
            if request.url.path == "/api/auth/service-tokens":
                return httpx.Response(200, json={"token": "RENEWED-SCOPED-TOKEN"})
            if request.headers.get("authorization") == "Bearer RENEWED-SCOPED-TOKEN":
                return httpx.Response(200, json={"items": []})
            return httpx.Response(401, json={"detail": "service token expired"})

        client = self._client(handler, _jwt({**SCOPE, "exp": 1}))
        response = client.get("/api/matters")

        self.assertEqual(response.status_code, 200)
        # Exactly one renewal: original call, login, mint, replay.
        self.assertEqual(
            requests,
            [
                "/api/matters",
                "/api/auth/login",
                "/api/auth/service-tokens",
                "/api/matters",
            ],
        )
        self.assertEqual(client.jwt_token, "RENEWED-SCOPED-TOKEN")

    def test_renewal_reuses_the_original_matter_allow_list(self):
        """Renewal must never widen scope to the companion user account."""
        seen = {}

        def handler(request: httpx.Request) -> httpx.Response:
            if request.url.path == "/api/auth/login":
                return httpx.Response(200, json={"token": "ADMIN-TOKEN"})
            if request.url.path == "/api/auth/service-tokens":
                seen.update(json.loads(request.content))
                return httpx.Response(200, json={"token": "RENEWED"})
            return httpx.Response(401, json={"detail": "expired"})

        token = _jwt(
            {
                "sub": "deer-flow-frontend",
                "user_id": "user-1",
                "matter_ids": ["matter-a", "matter-b"],
                "exp": 1,
            }
        )
        client = self._client(handler, token)

        self.assertTrue(client._renew_service_token())
        self.assertEqual(seen["subject"], "deer-flow-frontend")
        self.assertEqual(seen["user_id"], "user-1")
        self.assertEqual(seen["matter_ids"], ["matter-a", "matter-b"])

    def test_unrenewable_scoped_token_fails_closed(self):
        """If the scope cannot be recovered, never fall back to the wider user.

        Falling back to the password would silently replace the matter
        allow-list with the broader account - a scope escalation.
        """
        requests = []

        def handler(request: httpx.Request) -> httpx.Response:
            requests.append(request.url.path)
            if request.url.path == "/api/auth/login":
                return httpx.Response(200, json={"token": "WIDER-USER-TOKEN"})
            return httpx.Response(401, json={"detail": "service token expired"})

        # An opaque token carries no scope, so no renewal can preserve one.
        client = self._client(handler, "OPAQUE-SERVICE-TOKEN")
        response = client.get("/api/matters")

        self.assertEqual(response.status_code, 401)
        self.assertEqual(requests, ["/api/matters"])

    def test_renewal_is_bounded_to_one_attempt(self):
        """A token that stays 401 must not become a login storm."""
        counts = {"login": 0, "mint": 0, "matter": 0}

        def handler(request: httpx.Request) -> httpx.Response:
            if request.url.path == "/api/auth/login":
                counts["login"] += 1
                return httpx.Response(200, json={"token": "ADMIN-TOKEN"})
            if request.url.path == "/api/auth/service-tokens":
                counts["mint"] += 1
                return httpx.Response(200, json={"token": "STILL-BAD-TOKEN"})
            counts["matter"] += 1
            return httpx.Response(401, json={"detail": "nope"})

        client = self._client(handler, _jwt({**SCOPE, "exp": 1}))
        response = client.get("/api/matters")

        self.assertEqual(response.status_code, 401)
        self.assertEqual(counts, {"login": 1, "mint": 1, "matter": 2})


class ProactiveRenewalTests(_ClientCase):
    def test_stale_token_is_renewed_before_the_first_call(self):
        """A token already past its skew should not cost a wasted 401 round trip."""
        requests = []

        def handler(request: httpx.Request) -> httpx.Response:
            requests.append(request.url.path)
            if request.url.path == "/api/auth/login":
                return httpx.Response(200, json={"token": "ADMIN-TOKEN"})
            if request.url.path == "/api/auth/service-tokens":
                return httpx.Response(200, json={"token": "RENEWED"})
            if request.headers.get("authorization") == "Bearer RENEWED":
                return httpx.Response(200, json={"items": []})
            return httpx.Response(401, json={"detail": "expired"})

        client = self._client(handler, _jwt({**SCOPE, "exp": 1}))
        client._renew_service_token_if_stale()
        response = client.get("/api/matters")

        self.assertEqual(response.status_code, 200)
        self.assertEqual(
            requests,
            ["/api/auth/login", "/api/auth/service-tokens", "/api/matters"],
        )

    def test_a_healthy_token_is_not_renewed(self):
        """Do not mint on every process start - that would be a token storm."""

        def handler(request: httpx.Request) -> httpx.Response:
            if request.url.path == "/api/auth/service-tokens":
                raise AssertionError("minted a token that had not expired")
            return httpx.Response(200, json={"items": []})

        healthy = _jwt({**SCOPE, "exp": 4102444800})  # 2100-01-01
        client = self._client(handler, healthy)

        self.assertEqual(client.get("/api/matters").status_code, 200)
        self.assertEqual(client.jwt_token, healthy)


class PasswordPathTests(_ClientCase):
    def test_password_acquired_token_still_reauthenticates_once(self):
        login_count = 0
        matter_count = 0

        def handler(request: httpx.Request) -> httpx.Response:
            nonlocal login_count, matter_count
            if request.url.path == "/api/auth/login":
                login_count += 1
                return httpx.Response(200, json={"token": "REFRESHED-USER-TOKEN"})
            matter_count += 1
            if matter_count == 1:
                return httpx.Response(401, json={"detail": "user token expired"})
            return httpx.Response(200, json={"items": []})

        client = self._client(handler, "PASSWORD-ACQUIRED-TOKEN")
        client._service_token_configured = False

        response = client.get("/api/matters")

        self.assertEqual(response.status_code, 200)
        self.assertEqual(login_count, 1)
        self.assertEqual(matter_count, 2)


class TokenClaimsTests(unittest.TestCase):
    def test_claims_decode_a_normal_payload(self):
        token = _jwt({"sub": "deer-flow-frontend", "matter_ids": ["m1"], "exp": 123})
        self.assertEqual(_token_claims(token)["sub"], "deer-flow-frontend")
        self.assertEqual(_token_claims(token)["matter_ids"], ["m1"])

    def test_claims_never_raise_on_garbage(self):
        for bad in ("", "not-a-jwt", "a.b", "a.b.c.d", "a.!!!.c"):
            self.assertEqual(_token_claims(bad), {})


if __name__ == "__main__":
    unittest.main()
