"""Unit tests for the Pacgate <-> DeerFlow run-plane adapter.

Stdlib-only (unittest + stubs). No network, no real httpx client: the adapter
is injected with a fake Pacgate client that records calls and replays scripted
responses. Run directly:

    python scripts/test-deerflow-run-plane-adapter.py
"""

from __future__ import annotations

import importlib.util
import json
import sys
import types
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
PATCHES = REPO_ROOT / "deploy" / "client-bundle" / "patches"


def load_module(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, PATCHES / filename)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


# pacgate-adapter-client imports httpx at import time; httpx is not required
# for these tests because the transport is injected.
if "httpx" not in sys.modules:
    httpx_stub = types.ModuleType("httpx")

    class _Response:  # pragma: no cover - only shapes the stub
        def __init__(self, status_code=200, json_data=None):
            self.status_code = status_code
            self._json = json_data or {}

        def json(self):
            return self._json

        def raise_for_status(self):
            if self.status_code >= 400:
                raise RuntimeError(f"http {self.status_code}")

    class _Client:
        def __init__(self, *args, **kwargs):
            pass

        def request(self, *args, **kwargs):  # pragma: no cover - replaced in tests
            raise AssertionError("real httpx transport must not be used")

        def post(self, *args, **kwargs):
            raise AssertionError("real httpx transport must not be used")

    httpx_stub.Client = _Client
    httpx_stub.Response = _Response
    sys.modules["httpx"] = httpx_stub


adapter_client = load_module("pacgate_adapter_client", "pacgate-adapter-client.py")
run_plane = load_module("pacgate_run_plane", "pacgate-run-plane.py")
PacgateRunPlaneAdapter = run_plane.PacgateRunPlaneAdapter


class FakeResponse:
    def __init__(self, status_code=200, payload=None):
        self.status_code = status_code
        self._payload = payload if payload is not None else {}

    def json(self):
        return self._payload

    @property
    def text(self):
        return json.dumps(self._payload)


class FakePacgateClient:
    """Records calls; replays scripted responses by (method, path-prefix)."""

    def __init__(self):
        self.calls: list[dict] = []
        self.routes: dict[tuple[str, str], list] = {}

    def add(self, method: str, path_prefix: str, *responses):
        self.routes.setdefault((method.upper(), path_prefix), []).extend(responses)

    def _next(self, method: str, path: str):
        for (m, prefix), queue in self.routes.items():
            if m == method and path.startswith(prefix):
                if not queue:
                    raise AssertionError(f"no scripted response left for {method} {path}")
                return queue.pop(0)
        raise AssertionError(f"unexpected {method} {path}")

    def request(self, method, path, *, json=None, headers=None):
        self.calls.append({"method": method.upper(), "path": path, "json": json})
        return self._next(method.upper(), path)

    # PacgateApiClient surface used by the adapter
    def get(self, path, headers=None):
        return self.request("GET", path, headers=headers)

    def post(self, path, json=None, headers=None):
        return self.request("POST", path, json=json, headers=headers)


def make_record(**overrides):
    record = types.SimpleNamespace(
        run_id="deerflow-run-abc123",
        thread_id="thread-1",
        assistant_id="lead-agent",
        model_name="qwen4:35b-a3b",
        user_id="user-1",
        abort_event=None,
        created_at="2026-12-08T00:00:00Z",
    )
    record.__dict__.update(overrides)
    return record


def context_with(**plane):
    return {"pacgate_run_plane": plane} if plane else {}


VALID_SCOPE = {"matterId": "matter-123"}


class FromContextTests(unittest.TestCase):
    def test_returns_none_when_absent(self):
        self.assertIsNone(
            PacgateRunPlaneAdapter.from_context(config={"context": {}}, record=make_record())
        )

    def test_returns_none_when_context_missing(self):
        self.assertIsNone(PacgateRunPlaneAdapter.from_context(config={}, record=make_record()))

    def test_scope_guess_is_rejected(self):
        # matterId must be explicit; a thread/project name is never a scope.
        with self.assertRaises(ValueError):
            PacgateRunPlaneAdapter.from_context(
                config={"context": context_with(matterId="")},
                record=make_record(thread_id="matter-123"),
            )

    def test_malformed_scope_raises_before_any_http(self):
        client = FakePacgateClient()
        with self.assertRaises(ValueError):
            PacgateRunPlaneAdapter.from_context(
                config={"context": {"pacgate_run_plane": {"nope": "x"}}},
                record=make_record(),
                client=client,
            )
        self.assertEqual(client.calls, [])

    def test_non_object_scope_raises(self):
        with self.assertRaises(ValueError):
            PacgateRunPlaneAdapter.from_context(
                config={"context": {"pacgate_run_plane": "matter-123"}},
                record=make_record(),
            )

    def test_parent_and_continuation_are_optional_but_typed(self):
        adapter = PacgateRunPlaneAdapter.from_context(
            config={
                "context": context_with(
                    matterId="matter-123",
                    parentRunId="parent-1",
                    continuationActionId="action-1",
                )
            },
            record=make_record(),
            client=FakePacgateClient(),
        )
        self.assertEqual(adapter.scope["matterId"], "matter-123")
        self.assertEqual(adapter.scope["parentRunId"], "parent-1")
        self.assertEqual(adapter.scope["continuationActionId"], "action-1")

        with self.assertRaises(ValueError):
            PacgateRunPlaneAdapter.from_context(
                config={
                    "context": context_with(matterId="matter-123", parentRunId=123),
                },
                record=make_record(),
            )


class RegisterRunTests(unittest.TestCase):
    def test_register_uses_explicit_matter_scope(self):
        client = FakePacgateClient()
        client.add(
            "POST",
            "/api/runs/engine",
            FakeResponse(200, {"runId": "pacgate-run-1", "engine": "deerflow", "engineRunId": "deerflow-run-abc123"}),
        )
        adapter = PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
        )
        binding = adapter.register_run()
        self.assertEqual(binding["runId"], "pacgate-run-1")
        body = client.calls[0]["json"]
        self.assertEqual(body["matterId"], "matter-123")
        self.assertEqual(body["engine"], "deerflow")
        self.assertEqual(body["engineRunId"], "deerflow-run-abc123")
        self.assertEqual(body["threadId"], "thread-1")

    def test_register_is_idempotent_per_process(self):
        client = FakePacgateClient()
        client.add(
            "POST",
            "/api/runs/engine",
            FakeResponse(200, {"runId": "pacgate-run-1"}),
        )
        adapter = PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
        )
        first = adapter.register_run()
        second = adapter.register_run()
        self.assertIs(first, second)
        self.assertEqual(len(client.calls), 1)


class EventIdTests(unittest.TestCase):
    def setUp(self):
        self.adapter = PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=FakePacgateClient(),
        )

    def test_engine_event_id_is_stable(self):
        a = self.adapter.engine_event_id(
            event_type="TOOL_CALL_START", checkpoint_id="ckpt-1",
            journal_generation=3, ordinal=7,
        )
        b = self.adapter.engine_event_id(
            event_type="TOOL_CALL_START", checkpoint_id="ckpt-1",
            journal_generation=3, ordinal=7,
        )
        self.assertEqual(a, b)
        self.assertTrue(a.startswith("deerflow:deerflow-run-abc123:"))

    def test_engine_event_id_separates_ordinals_and_types(self):
        base = self.adapter.engine_event_id(
            event_type="TOOL_CALL_START", checkpoint_id="ckpt-1",
            journal_generation=3, ordinal=7,
        )
        other_ordinal = self.adapter.engine_event_id(
            event_type="TOOL_CALL_START", checkpoint_id="ckpt-1",
            journal_generation=3, ordinal=8,
        )
        other_type = self.adapter.engine_event_id(
            event_type="TOOL_CALL_END", checkpoint_id="ckpt-1",
            journal_generation=3, ordinal=7,
        )
        self.assertNotEqual(base, other_ordinal)
        self.assertNotEqual(base, other_type)

    def test_engine_event_id_handles_missing_checkpoint(self):
        value = self.adapter.engine_event_id(
            event_type="RUN_STARTED", checkpoint_id=None,
            journal_generation=0, ordinal=0,
        )
        self.assertIn(":none:", value)


class PublishTests(unittest.TestCase):
    def test_repeated_event_is_not_replayed(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        client.add("POST", "/api/runs/pacgate-run-1/engine-events", FakeResponse(200, {"accepted": 1}))
        adapter = PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
        )
        adapter.register_run()
        event = {
            "eventType": "TOOL_CALL_START",
            "checkpointId": "ckpt-1",
            "journalGeneration": 1,
            "ordinal": 0,
            "payload": {"toolCallId": "call-1", "toolCallName": "search"},
        }
        first = adapter.publish_events([event])
        second = adapter.publish_events([event])
        self.assertEqual(first, 1)
        self.assertEqual(second, 0)
        publish_calls = [c for c in client.calls if c["path"].split("?")[0].endswith("/engine-events")]
        self.assertEqual(len(publish_calls), 1)

    def test_publish_requires_registration(self):
        client = FakePacgateClient()
        adapter = PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
        )
        with self.assertRaises(RuntimeError):
            adapter.publish_events(
                [{"eventType": "RUN_STARTED", "journalGeneration": 0, "ordinal": 0, "payload": {}}]
            )


class AbortTests(unittest.TestCase):
    def test_should_abort_reflects_cancel_state(self):
        client = FakePacgateClient()
        client.add("GET", "/api/runs/pacgate-run-1", FakeResponse(200, {"cancelRequestedAt": "2026-12-08T00:00:00Z"}))
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        adapter = PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
        )
        adapter.register_run()
        self.assertTrue(adapter.should_abort())


if __name__ == "__main__":
    unittest.main(verbosity=2)
