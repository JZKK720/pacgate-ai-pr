"""The skill tools must request the EXACT skill name, never a normalized path.

WHY THIS EXISTS
===============
`pacgate_read_skill(name)` builds `GET /api/skills/{quote(name, safe='')}`. The
skill name is caller-supplied, and httpx collapses dot segments and keeps a
query string, so an unquoted name like `../auth/me` or `x?y=1` would be
normalized into a DIFFERENT GET endpoint. The tool surface gate only checks that
the source still contains the `quote(...)` call; it cannot see what URL a name
actually produces over the wire. These tests drive the real tool functions
against a scripted transport and assert on the URL path that was requested.

Also pins the list tool's contract: it must return what the API returned, with
no truncation or name rewriting.

Run: python -m pytest deploy/pacgate-mcp/tests -q
"""

from __future__ import annotations

import httpx
import pytest

from test_actor_identity import (
    SERVICE_EMAIL,
    ScriptedTransport,
    _FakeRequestContext,
    load_server_module,
)


class SkillTransport(ScriptedTransport):
    """Answer the skill routes and record every requested path (plus raw URL)."""

    def __init__(self, accepted: dict[str, str], skills: dict[str, dict]) -> None:
        super().__init__(accepted)
        self.skills = skills
        self.paths: list[str] = []
        self.raw_targets: list[str] = []

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        if request.url.path == "/api/auth/login":
            return super().handle_request(request)
        self.paths.append(request.url.path)
        self.raw_targets.append(request.url.raw_path.decode("ascii", "replace"))
        if request.url.path == "/api/skills" and request.method == "GET":
            return httpx.Response(200, json=list(self.skills.values()))
        prefix = "/api/skills/"
        if request.url.path.startswith(prefix) and request.method == "GET":
            name = request.url.path[len(prefix):]
            skill = self.skills.get(name)
            if skill is None:
                return httpx.Response(
                    404,
                    json={"error": {"code": "not_found", "message": "skill not found"}},
                )
            return httpx.Response(200, json=skill)
        return httpx.Response(404, json={"error": "unscripted path"})


SKILLS = {
    "ima-skill": {
        "name": "ima-skill",
        "description": "IMA notes and knowledge base",
        "path": "/app/skills/ima-skill",
        "file_count": 2,
        "skill_md": "# IMA\n",
        "files": ["GUIDE.md"],
    },
}


@pytest.fixture()
def server(monkeypatch):
    module = load_server_module()
    monkeypatch.setenv("PACGATE_API_URL", "http://pacgate-api:8080")
    monkeypatch.setenv("PACGATE_API_EMAIL", SERVICE_EMAIL)
    monkeypatch.setenv("PACGATE_API_PASSWORD", "service-secret")
    monkeypatch.setenv("PACGATE_JWT_TOKEN", "")
    module._client = None
    module._actor_clients.clear()
    module.mcp.request_context = _FakeRequestContext({})

    transport = SkillTransport({SERVICE_EMAIL: "TOKEN-service"}, SKILLS)
    real_client = httpx.Client

    def fake_client(*args, **kwargs):
        kwargs["transport"] = transport
        return real_client(*args, **kwargs)

    monkeypatch.setattr(module.httpx, "Client", fake_client)
    module.transport = transport
    return module


def test_read_skill_asks_for_the_named_skill(server):
    import json

    body = server.pacgate_read_skill("ima-skill")
    assert json.loads(body)["name"] == "ima-skill"
    assert server.transport.paths[-1] == "/api/skills/ima-skill"


def test_a_dot_segment_name_cannot_reach_another_endpoint(server):
    """`../auth/me` must be requested as a literal skill segment, not normalized."""
    with pytest.raises(Exception):
        server.pacgate_read_skill("../auth/me")

    target = server.transport.raw_targets[-1]
    assert target == "/api/skills/..%2Fauth%2Fme", f"dot segments were normalized: {target}"
    # Every path we actually requested stayed under /api/skills/.
    assert all(p.startswith("/api/skills") for p in server.transport.paths), server.transport.paths


def test_a_query_bearing_name_cannot_change_the_request(server):
    """`x?y=1` must be quoted, so the query string is not interpreted."""
    with pytest.raises(Exception):
        server.pacgate_read_skill("x?y=1")

    target = server.transport.raw_targets[-1]
    assert target.startswith("/api/skills/x%3Fy%3D1"), f"query was not quoted: {target}"
    assert "?" not in target, f"a raw '?' leaked into the target: {target}"


def test_list_skills_returns_the_api_payload(server):
    import json

    body = server.pacgate_list_skills()
    parsed = json.loads(body)
    assert parsed == list(SKILLS.values())
    assert server.transport.paths[-1] == "/api/skills"
