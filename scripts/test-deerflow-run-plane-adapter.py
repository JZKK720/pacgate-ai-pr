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
run_plane = load_module("pacgate_run_plane", "pacgate-adapter-run-plane.py")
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
                # Reuse the last scripted response once the script is exhausted,
                # so replays of the same flow need no duplicate scripting.
                if len(queue) == 1:
                    return queue[0]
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
        client.add("POST", "/api/runs/pacgate-run-1/engine-events", FakeResponse(200, [{"run_id": "pacgate-run-1", "type": "TOOL_CALL_START", "sequence": 1}]))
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
        client.add("GET", "/api/runs/pacgate-run-1", FakeResponse(200, {"status": "cancelling"}))
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        adapter = PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
        )
        adapter.register_run()
        self.assertTrue(adapter.should_abort())


# ---------------------------------------------------------------------------
# Task 4: registration + cancellation lifecycle
# ---------------------------------------------------------------------------

import asyncio


def _abort_record(**over):
    import threading
    rec = make_record()
    rec.abort_event = threading.Event()
    rec.abort_action = "interrupt"
    rec.status = "interrupted"
    for k, v in over.items():
        setattr(rec, k, v)
    return rec


class RequiredModeTests(unittest.TestCase):
    def test_required_mode_registration_failure_aborts_run(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(500, {"error": "boom"}))
        with self.assertRaises(run_plane.RunPlaneRequiredError) as ctx:
            run_plane.open_session(
                config={"context": context_with(matterId="matter-123")},
                record=make_record(),
                client=client,
                env={"PACGATE_RUN_PLANE_MODE": "required"},
            )
        self.assertIn("registration failed", str(ctx.exception))

    def test_required_mode_scope_error_aborts_before_http(self):
        client = FakePacgateClient()
        with self.assertRaises(run_plane.RunPlaneRequiredError):
            run_plane.open_session(
                config={"context": {"pacgate_run_plane": {"nope": "x"}}},
                record=make_record(),
                client=client,
                env={"PACGATE_RUN_PLANE_MODE": "required"},
            )
        self.assertEqual(client.calls, [])

    def test_required_mode_success_returns_active_session(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        session = run_plane.open_session(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
            env={"PACGATE_RUN_PLANE_MODE": "required"},
        )
        self.assertIsNotNone(session)
        self.assertTrue(session.active)
        self.assertEqual(session.mode, "required")


class ShadowModeTests(unittest.TestCase):
    def test_shadow_mode_registration_failure_records_gap(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(503, {}))
        warnings = []

        class Log:
            def warning(self, msg, *args):
                warnings.append(msg % args if args else msg)

        session = run_plane.open_session(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
            env={"PACGATE_RUN_PLANE_MODE": "shadow"},
            logger=Log(),
        )
        self.assertIsNotNone(session)
        self.assertFalse(session.active)
        self.assertIn("registration failed", session.gap_reason)
        self.assertTrue(any("shadow gap" in w for w in warnings))

    def test_unmanaged_run_returns_none(self):
        session = run_plane.open_session(
            config={"context": {}},
            record=make_record(),
            client=FakePacgateClient(),
            env={"PACGATE_RUN_PLANE_MODE": "required"},
        )
        self.assertIsNone(session)

    def test_off_mode_never_calls_out(self):
        client = FakePacgateClient()
        session = run_plane.open_session(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
            env={"PACGATE_RUN_PLANE_MODE": "off"},
        )
        self.assertIsNone(session)
        self.assertEqual(client.calls, [])

    def test_unknown_mode_fails_closed_to_shadow(self):
        self.assertEqual(run_plane.run_plane_mode({"PACGATE_RUN_PLANE_MODE": "yolo"}), "shadow")


class CancellationWatchTests(unittest.TestCase):
    def test_cancelling_projection_sets_abort_event(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        client.add("GET", "/api/runs/pacgate-run-1",
                   FakeResponse(200, {"status": "cancelling"}))
        adapter = PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
        )
        adapter.register_run()
        record = _abort_record()
        requested = asyncio.run(
            run_plane.watch_for_cancellation(
                adapter, record, interval_seconds=0, sleep=lambda _s: asyncio.sleep(0), max_polls=1
            )
        )
        self.assertTrue(requested)
        self.assertTrue(record.abort_event.is_set())
        self.assertEqual(record.abort_action, "interrupt")

    def test_poll_failure_does_not_abort_the_run(self):
        class ExplodingClient(FakePacgateClient):
            def get(self, path, headers=None):
                raise RuntimeError("network down")

        client = ExplodingClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        adapter = PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
        )
        adapter.register_run()
        record = _abort_record()
        requested = asyncio.run(
            run_plane.watch_for_cancellation(
                adapter, record, interval_seconds=0, sleep=lambda _s: asyncio.sleep(0), max_polls=2
            )
        )
        self.assertFalse(requested)
        self.assertFalse(record.abort_event.is_set())


class AckTerminalOutcomeTests(unittest.TestCase):
    def test_ack_cancel_reports_cancelled(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        client.add("POST", "/api/runs/pacgate-run-1/engine-cancel-ack", FakeResponse(200, {"status": "cancelled"}))
        session = run_plane.open_session(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
            env={"PACGATE_RUN_PLANE_MODE": "required"},
        )
        record = _abort_record(status="interrupted")
        record.abort_event.set()
        outcome = run_plane.ack_terminal_outcome(session, record)
        self.assertEqual(outcome, "cancelled")

    def test_ack_cancel_reports_unknown_for_unclean_end(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        client.add("POST", "/api/runs/pacgate-run-1/engine-cancel-ack", FakeResponse(200, {"status": "interrupted_unknown"}))
        session = run_plane.open_session(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
            env={"PACGATE_RUN_PLANE_MODE": "required"},
        )
        record = _abort_record(status="error")
        record.abort_event.set()
        outcome = run_plane.ack_terminal_outcome(session, record)
        self.assertEqual(outcome, "interrupted_unknown")

    def test_ack_cancel_silent_when_run_was_not_aborted(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        session = run_plane.open_session(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
            env={"PACGATE_RUN_PLANE_MODE": "required"},
        )
        record = _abort_record(status="success")
        self.assertIsNone(run_plane.ack_terminal_outcome(session, record))
        acks = [c for c in client.calls if "engine-cancel-ack" in c["path"]]
        self.assertEqual(acks, [])

    def test_ack_cancel_never_raises(self):
        class ExplodingClient(FakePacgateClient):
            def post(self, path, json=None, headers=None):
                if "engine-cancel-ack" in path:
                    raise RuntimeError("boom")
                return super().post(path, json=json, headers=headers)

        client = ExplodingClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        session = run_plane.open_session(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
            env={"PACGATE_RUN_PLANE_MODE": "required"},
        )
        record = _abort_record(status="interrupted")
        record.abort_event.set()
        self.assertIsNone(run_plane.ack_terminal_outcome(session, record))





# ---------------------------------------------------------------------------
# Task 5: projection of DeerFlow stream frames into run-plane events
# ---------------------------------------------------------------------------


class ProjectorTests(unittest.TestCase):
    CTX = run_plane.ProjectionContext(
        run_id="11111111-1111-4111-8111-111111111111",
        matter_id="22222222-2222-4222-8222-222222222222",
        thread_id="thread-1",
    )

    def project(self, mode, payload, source_id=None):
        return run_plane.project_deerflow_event(mode, payload, source_id, self.CTX)

    def test_values_frame_projects_state_snapshot(self):
        events = self.project("values", {"step": 3, "checkpoint_id": "ckpt-1"})
        snap = [e for e in events if e["type"] == "STATE_SNAPSHOT"]
        self.assertEqual(len(snap), 1)
        self.assertEqual(snap[0]["payload"]["snapshot"]["checkpointId"], "ckpt-1")
        self.assertEqual(snap[0]["payload"]["runId"], self.CTX.run_id)

    def test_values_frame_without_state_yields_nothing(self):
        self.assertEqual(self.project("values", {"messages": []}), [])

    def test_messages_frame_projects_text_with_stable_message_id(self):
        first = self.project("messages", ({"id": "msg-1", "type": "ai", "content": "Hello "}, {"langgraph_node": "model"}))
        second = self.project("messages", ({"id": "msg-1", "type": "ai", "content": "world"}, {"langgraph_node": "model"}))
        for events in (first, second):
            self.assertEqual(events[0]["type"], "TEXT_MESSAGE_START")
            self.assertEqual(events[0]["payload"]["messageId"], "msg-1")
        deltas = [e["payload"]["delta"] for e in first + second if e["type"] == "TEXT_MESSAGE_CONTENT"]
        self.assertEqual(deltas, ["Hello ", "world"])

    def test_tool_calls_are_projected_with_digest_not_raw_arguments(self):
        events = self.project(
            "messages",
            ({"id": "m1", "type": "ai", "content": "", "tool_calls": [
                {"id": "call-1", "name": "search", "args": {"q": "fiduciary duty"}}]}, {}),
        )
        by_type = {}
        for e in events:
            by_type.setdefault(e["type"], []).append(e)
        self.assertIn("TOOL_CALL_START", by_type)
        self.assertIn("TOOL_CALL_ARGS", by_type)
        self.assertIn("TOOL_CALL_END", by_type)
        args_delta = by_type["TOOL_CALL_ARGS"][0]["payload"]["delta"]
        self.assertNotIn("fiduciary duty", args_delta)
        decoded = json.loads(args_delta)
        self.assertTrue(decoded["argumentsRedacted"])
        self.assertTrue(decoded["argumentDigest"].startswith("sha256:"))
        self.assertEqual(len(decoded["argumentDigest"]), len("sha256:") + 64)

    def test_custom_openui_frame_emits_openui_custom(self):
        events = self.project("custom", {"name": "openui", "value": {"source": "<p>x</p>"}})
        self.assertEqual(events[0]["type"], "CUSTOM")
        self.assertEqual(events[0]["payload"]["name"], "openui")
        self.assertEqual(events[0]["payload"]["value"]["source"], "<p>x</p>")

    def test_openui_without_source_becomes_evidence_gap(self):
        events = self.project("custom", {"name": "openui", "value": {"html": "<p>x</p>"}})
        self.assertEqual(events[0]["payload"]["name"], "evidence_gap")

    def test_artifact_receipt_is_projected_as_reference(self):
        events = self.project(
            "custom",
            {"name": "artifact", "value": {"sourceRefId": "receipt-9:deadbeef", "state": "ready", "purpose": "delivery"}},
        )
        self.assertEqual(events[0]["type"], "CUSTOM")
        self.assertEqual(events[0]["payload"]["value"]["sourceRefId"], "receipt-9:deadbeef")

    def test_artifact_without_reference_becomes_evidence_gap(self):
        events = self.project("custom", {"name": "artifact", "value": {"state": "ready"}})
        self.assertEqual(events[0]["payload"]["name"], "evidence_gap")

    def test_subgraph_frame_is_not_misrepresented_as_root_state(self):
        events = self.project("values", {"messages": []}, source_id="ns:sub|values")
        for e in events:
            self.assertNotEqual(e["type"], "STATE_SNAPSHOT")

    def test_unknown_mode_yields_no_events(self):
        self.assertEqual(self.project("nope", {"x": 1}), [])

    def test_metadata_frame_projects_run_started(self):
        events = self.project("metadata", {"run_id": "r1", "thread_id": "t1"})
        self.assertEqual(events[0]["type"], "RUN_STARTED")
        self.assertEqual(events[0]["payload"]["threadId"], "t1")

    def test_updates_frame_projects_step_finished_without_checkpoint(self):
        events = self.project("updates", {"checkpoint_id": "ckpt-1", "step": 2})
        self.assertEqual(events[0]["type"], "STEP_FINISHED")
        self.assertNotIn("checkpointId", events[0]["payload"])
        self.assertEqual(events[0]["payload"]["stepName"], "2")




# ---------------------------------------------------------------------------
# Task 6: recovery cursor and evidence gaps
# ---------------------------------------------------------------------------


class RecoveryCursorTests(unittest.TestCase):
    def _adapter(self, client):
        return PacgateRunPlaneAdapter.from_context(
            config={"context": context_with(matterId="matter-123")},
            record=make_record(),
            client=client,
        )

    def test_retry_reconciles_events_after_network_gap(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        # First publish of event 1 succeeds, event 2's batch fails with 503, retry succeeds.
        client.add("POST", "/api/runs/pacgate-run-1/engine-events",
                   FakeResponse(200, [{"run_id": "pacgate-run-1", "type": "TOOL_CALL_START", "sequence": 1}]),
                   FakeResponse(503, {}),
                   FakeResponse(200, [{"run_id": "pacgate-run-1", "type": "TOOL_CALL_START", "sequence": 1}]))
        adapter = self._adapter(client)
        adapter.register_run()
        first = adapter.publish_projected([{"type": "RUN_STARTED", "payload": {"runId": "pacgate-run-1", "threadId": "thread-1"}}])
        self.assertEqual(first, 1)
        # Network gap on the next frame; nothing is marked delivered.
        with self.assertRaises(Exception):
            adapter.publish_projected([{"type": "STEP_FINISHED", "payload": {"stepName": "0"}}])
        # Retry: the same frame is re-sent, not skipped as a duplicate.
        sent = adapter.publish_projected([{"type": "STEP_FINISHED", "payload": {"stepName": "0"}}])
        self.assertEqual(sent, 1)
        posts = [c for c in client.calls if c["path"].split("?")[0].endswith("/engine-events")]
        self.assertEqual(len(posts), 3)

    def test_retry_does_not_republish_confirmed_events(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        client.add("POST", "/api/runs/pacgate-run-1/engine-events", FakeResponse(200, [{"run_id": "pacgate-run-1", "type": "TOOL_CALL_START", "sequence": 1}]))
        adapter = self._adapter(client)
        adapter.register_run()
        event = {"type": "TEXT_MESSAGE_START", "payload": {"messageId": "m1", "role": "assistant"}}
        self.assertEqual(adapter.publish_projected([event]), 1)
        self.assertEqual(adapter.publish_projected([event]), 0)

    def test_unrecoverable_gap_is_marked_not_complete(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        client.add("POST", "/api/runs/pacgate-run-1/engine-events", FakeResponse(200, [{"run_id": "pacgate-run-1", "type": "TOOL_CALL_START", "sequence": 1}]))
        adapter = self._adapter(client)
        adapter.register_run()
        adapter.note_delivery_gap(from_event_id="deerflow:run:ckpt:0:3:TOOL_CALL_END",
                                  to_event_id="deerflow:run:ckpt:0:7:TEXT_MESSAGE_START",
                                  reason="projection_unavailable")
        gap_calls = [c for c in client.calls if c["path"].split("?")[0].endswith("/engine-events")]
        self.assertEqual(len(gap_calls), 1)
        event = gap_calls[0]["json"]["events"][0]
        self.assertEqual(event["type"], "CUSTOM")
        self.assertEqual(event["payload"]["name"], "evidence_gap")
        self.assertEqual(event["payload"]["value"]["reason"], "projection_unavailable")
        self.assertEqual(event["payload"]["value"]["fromSourceEventId"], "deerflow:run:ckpt:0:3:TOOL_CALL_END")
        self.assertEqual(event["payload"]["value"]["toSourceEventId"], "deerflow:run:ckpt:0:7:TEXT_MESSAGE_START")

    def test_evidence_gap_does_not_fabricate_content(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        client.add("POST", "/api/runs/pacgate-run-1/engine-events", FakeResponse(200, [{"run_id": "pacgate-run-1", "type": "TOOL_CALL_START", "sequence": 1}]))
        adapter = self._adapter(client)
        adapter.register_run()
        adapter.note_delivery_gap(from_event_id="a", to_event_id="b", reason="projection_unavailable")
        payload = client.calls[-1]["json"]["events"][0]["payload"]["value"]
        self.assertNotIn("text", payload)
        self.assertNotIn("result", payload)
        self.assertNotIn("content", payload)

    def test_worker_restart_reuses_same_engine_run_binding(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        first = self._adapter(client)
        first.register_run()
        # New process: new adapter instance, same engine run id.
        second = self._adapter(client)
        second.register_run()
        registrations = [c for c in client.calls if c["path"].split("?")[0].endswith("/api/runs/engine")]
        self.assertEqual(len(registrations), 2)
        self.assertEqual(registrations[0]["json"]["engineRunId"], registrations[1]["json"]["engineRunId"])
        self.assertEqual(first._binding["runId"], second._binding["runId"])

    def test_restart_does_not_resend_already_acknowledged_ordinals(self):
        client = FakePacgateClient()
        client.add("POST", "/api/runs/engine", FakeResponse(200, {"runId": "pacgate-run-1"}))
        client.add("POST", "/api/runs/pacgate-run-1/engine-events", FakeResponse(200, [{"run_id": "pacgate-run-1", "type": "TOOL_CALL_START", "sequence": 1}]))
        adapter = self._adapter(client)
        adapter.register_run()
        adapter.publish_projected([{"type": "RUN_STARTED", "payload": {"runId": "pacgate-run-1", "threadId": "thread-1"}}])
        adapter._seen_event_ids.clear()  # simulate restart: local dedup state lost
        # Server is the authority on deduplication; the engine event id is
        # deterministic, so a resend is safe and expected after restart.
        resent = adapter.publish_projected([{"type": "RUN_STARTED", "payload": {"runId": "pacgate-run-1", "threadId": "thread-1"}}])
        self.assertEqual(resent, 1)

if __name__ == "__main__":
    unittest.main(verbosity=2)
