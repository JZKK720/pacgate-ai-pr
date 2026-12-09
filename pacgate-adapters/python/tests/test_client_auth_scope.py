import unittest

import httpx

from pacgate_deerflow_adapter.client import PacgateApiClient


class ClientAuthScopeTests(unittest.TestCase):
    def test_scoped_token_does_not_fall_back_to_password(self):
        requests = []

        def handler(request: httpx.Request) -> httpx.Response:
            requests.append(request)
            if request.url.path == "/api/auth/login":
                return httpx.Response(200, json={"token": "WIDER-USER-TOKEN"})
            return httpx.Response(401, json={"detail": "service token expired"})

        client = PacgateApiClient(
            base_url="http://pacgate-api:8080",
            jwt_token="SCOPED-SERVICE-TOKEN",
            email="svc@pacgate.local",
            password="not-a-real-secret",
        )
        client._client = httpx.Client(transport=httpx.MockTransport(handler))

        response = client.get("/api/matters")

        self.assertEqual(response.status_code, 401)
        self.assertEqual([r.url.path for r in requests], ["/api/matters"])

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

        client = PacgateApiClient(
            base_url="http://pacgate-api:8080",
            jwt_token="PASSWORD-ACQUIRED-TOKEN",
            email="svc@pacgate.local",
            password="not-a-real-secret",
        )
        client._client = httpx.Client(transport=httpx.MockTransport(handler))
        client._service_token_configured = False

        response = client.get("/api/matters")

        self.assertEqual(response.status_code, 200)
        self.assertEqual(login_count, 1)
        self.assertEqual(matter_count, 2)


if __name__ == "__main__":
    unittest.main()
