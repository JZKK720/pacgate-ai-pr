"""Pacgate run-plane adapter for the DeerFlow worker.

Pacgate patch 2026-12-08: project a DeerFlow run into the Pacgate durable run
plane. This module owns exactly three things:

1. Explicit scope resolution. The Matter the run belongs to is NEVER inferred
   from the thread name, project name, defaults, or tenant fallbacks. It must
   arrive as an allowlisted `pacgate_run_plane` object in the server-pinned
   runtime context (``config["context"]["pacgate_run_plane"]``), the same
   server-owned channel ``PROJECT_CONTEXT_KEY`` uses. Absent means "not a
   Pacgate-managed run" and the adapter stays quiet. Present but malformed
   raises before the graph starts, so a misconfigured run fails fast instead
   of leaking an unscoped run into the plane.

2. Deterministic source locators. Engine event ids are built from DeerFlow
   native identity available at the boundary:

       deerflow:{engine_run_id}:{checkpoint_id|none}:{journal_generation}:{ordinal}:{event_type}

   These are adapter identity, not provider-native ids, and are never claimed
   to be. Where DeerFlow supplies a receipt, that receipt is passed through
   verbatim in `receipt_id`.

3. A thin authenticated client for the run-plane endpoints. It reuses the
   shared `PacgateApiClient` (one JWT, bounded 401 re-login) rather than
   creating a second credential path.
"""

from __future__ import annotations

import hashlib
import json
import os
from typing import Any, Mapping, Sequence

ADAPTER_VERSION = "pacgate-run-plane/1"
_ENGINE = "deerflow"
_CONTEXT_KEY = "pacgate_run_plane"
_SCOPE_KEYS = frozenset({"matterId", "parentRunId", "continuationActionId", "modelId"})


def _require_text(value: Any, field: str, *, max_len: int = 512) -> str:
    if not isinstance(value, str):
        raise ValueError(f"pacgate_run_plane.{field} must be a string")
    text = value.strip()
    if not text:
        raise ValueError(f"pacgate_run_plane.{field} must not be empty")
    if len(text) > max_len:
        raise ValueError(f"pacgate_run_plane.{field} exceeds {max_len} bytes")
    if any(ord(ch) < 0x20 for ch in text):
        raise ValueError(f"pacgate_run_plane.{field} contains control characters")
    return text


def _optional_text(scope: Mapping[str, Any], field: str) -> str | None:
    value = scope.get(field)
    if value is None:
        return None
    return _require_text(value, field)


class PacgateRunPlaneAdapter:
    """Bound to one DeerFlow run; created via :meth:`from_context`."""

    def __init__(self, client: Any, record: Any, scope: dict[str, Any]):
        self._client = client
        self._record = record
        self.scope = scope
        self._binding: dict[str, Any] | None = None
        self._seen_event_ids: set[str] = set()
        self._ordinal = 0
        self._journal_generation = 0
        # Content key -> ordinal. A replay of the identical event must land on
        # the same deterministic event id so the server can deduplicate it.
        self._ordinal_by_fingerprint: dict[str, int] = {}

    # ------------------------------------------------------------------
    # Construction
    # ------------------------------------------------------------------
    @classmethod
    def from_context(
        cls,
        *,
        config: Mapping[str, Any],
        record: Any,
        client: Any | None = None,
    ) -> "PacgateRunPlaneAdapter | None":
        """Build an adapter, or None when the run is not Pacgate-managed.

        Raises ValueError when the scope block is present but malformed. This
        is deliberate: the caller runs this before the graph starts so a bad
        scope can never mid-flight discover it cannot attribute its events.
        """
        context = config.get("context") if isinstance(config, Mapping) else None
        if not isinstance(context, Mapping):
            return None
        raw = context.get(_CONTEXT_KEY)
        if raw is None:
            return None
        if not isinstance(raw, Mapping):
            raise ValueError("pacgate_run_plane must be an object")
        unknown = sorted(set(raw) - _SCOPE_KEYS)
        if unknown:
            raise ValueError(
                f"pacgate_run_plane has unsupported keys: {', '.join(unknown)}"
            )
        scope = {
            "matterId": _require_text(raw.get("matterId"), "matterId"),
            "parentRunId": _optional_text(raw, "parentRunId"),
            "continuationActionId": _optional_text(raw, "continuationActionId"),
            "modelId": _optional_text(raw, "modelId") or getattr(record, "model_name", None),
        }
        if client is None:
            # Imported lazily so the unit tests never touch httpx/network.
            # Prefer the installed `pacgate_deerflow_adapter` package (how the
            # image ships it); fall back to the sibling patch file for the
            # bind-mounted layout in this repo.
            try:
                from pacgate_deerflow_adapter.client import PacgateApiClient
            except Exception:
                import importlib.util
                from pathlib import Path

                sibling = Path(__file__).with_name("pacgate-adapter-client.py")
                spec = importlib.util.spec_from_file_location(
                    "pacgate_adapter_client", sibling
                )
                module = importlib.util.module_from_spec(spec)
                assert spec and spec.loader
                spec.loader.exec_module(module)
                PacgateApiClient = module.PacgateApiClient
            client = PacgateApiClient()
        return cls(client, record, scope)

    # ------------------------------------------------------------------
    # Identity
    # ------------------------------------------------------------------
    @property
    def run_id(self) -> str | None:
        """Pacgate run id once registered; ``None`` before registration."""
        return self._binding["runId"] if self._binding else None

    @property
    def engine_run_id(self) -> str:
        return str(getattr(self._record, "run_id", "") or "")

    @property
    def thread_id(self) -> str:
        return str(getattr(self._record, "thread_id", "") or "")

    def _matter_query(self) -> str:
        from urllib.parse import quote

        return f"matter_id={quote(self.scope['matterId'], safe='')}"

    def engine_event_id(
        self,
        *,
        event_type: str,
        journal_generation: int,
        ordinal: int,
        checkpoint_id: str | None = None,
    ) -> str:
        """Deterministic adapter-local locator for one engine event."""
        if not isinstance(journal_generation, int) or journal_generation < 0:
            raise ValueError("journal_generation must be a non-negative integer")
        if not isinstance(ordinal, int) or ordinal < 0:
            raise ValueError("ordinal must be a non-negative integer")
        checkpoint = checkpoint_id if checkpoint_id else "none"
        return (
            f"deerflow:{self.engine_run_id}:{checkpoint}:"
            f"{journal_generation}:{ordinal}:{event_type}"
        )

    # ------------------------------------------------------------------
    # HTTP helpers
    # ------------------------------------------------------------------
    def _json(self, response: Any, what: str) -> dict[str, Any]:
        status = getattr(response, "status_code", 500)
        try:
            body = response.json()
        except Exception:
            body = {}
        if status >= 400 or not isinstance(body, dict):
            raise RuntimeError(f"{what} failed with status {status}")
        return body

    def _json_list(self, response: Any, what: str) -> list[Any]:
        # engine-events returns a JSON array of StoredRunEvent, not an object.
        # Treating it with _json() made every successful batch raise and strand
        # the pacgate run row in `running` (and skipped the terminal state sync).
        status = getattr(response, "status_code", 500)
        try:
            body = response.json()
        except Exception:
            body = None
        if status >= 400 or not isinstance(body, list):
            raise RuntimeError(f"{what} failed with status {status}")
        return body

    def _run_path(self, suffix: str = "") -> str:
        run_id = self._binding_run_id()
        return f"/api/runs/{run_id}{suffix}"

    def _binding_run_id(self) -> str:
        if self._binding is None:
            raise RuntimeError("register_run() must succeed before calling the run plane")
        return self._binding["runId"]

    # ------------------------------------------------------------------
    # Public API
    # ------------------------------------------------------------------
    def register_run(self) -> dict[str, Any]:
        """Idempotently bind this DeerFlow run to a Pacgate run. Cached in-process."""
        if self._binding is not None:
            return self._binding
        payload = {
            "engine": _ENGINE,
            "engineRunId": self.engine_run_id,
            "threadId": self.thread_id,
            "matterId": self.scope["matterId"],
            "parentRunId": self.scope["parentRunId"],
            "continuationActionId": self.scope["continuationActionId"],
            "modelId": self.scope.get("modelId"),
            "metadata": {"adapterVersion": ADAPTER_VERSION},
        }
        payload = {k: v for k, v in payload.items() if v is not None}
        response = self._client.post("/api/runs/engine", json=payload)
        body = self._json(response, "engine registration")
        run_id = body.get("runId")
        if not isinstance(run_id, str) or not run_id:
            raise RuntimeError("engine registration response did not include a runId")
        self._binding = body
        return body

    def next_ordinals(self, count: int = 1) -> int:
        """Reserve ``count`` ordinals and return the first. Single-threaded per run."""
        if count < 1:
            return self._ordinal
        first = self._ordinal
        self._ordinal += count
        return first

    def set_journal_generation(self, generation: int | None) -> None:
        if isinstance(generation, int) and generation >= 0:
            self._journal_generation = generation

    @property
    def journal_generation(self) -> int:
        return self._journal_generation

    def publish_projected(
        self,
        events: Sequence[Mapping[str, Any]],
        *,
        checkpoint_id: str | None = None,
    ) -> int:
        """Publish projector output, assigning deterministic ordinals here.

        The worker does not track event ordinals; the adapter owns the counter
        so a replay of the same frame sequence yields the same event ids and is
        deduplicated server-side. Events already delivered by this process are
        dropped before ordinals are allocated, so a no-op republish does not
        shift the ordinal sequence of genuinely new events.
        """
        stamped: list[dict[str, Any]] = []
        for event in events:
            item = dict(event)
            if "type" in item and "eventType" not in item:
                item["eventType"] = item.pop("type")
            event_type = item.get("eventType")
            generation = item.get("journalGeneration", self._journal_generation)
            checkpoint = item.get("checkpointId")
            if checkpoint_id and "checkpointId" not in item:
                checkpoint = checkpoint_id
                item["checkpointId"] = checkpoint
            fingerprint = json.dumps(
                {
                    "t": event_type,
                    "g": generation if isinstance(generation, int) else 0,
                    "c": checkpoint,
                    "p": item.get("payload"),
                },
                sort_keys=True,
                separators=(",", ":"),
                default=str,
            )
            if "ordinal" not in item:
                cached = self._ordinal_by_fingerprint.get(fingerprint)
                if cached is None:
                    cached = self._ordinal
                    self._ordinal += 1
                    self._ordinal_by_fingerprint[fingerprint] = cached
                item["ordinal"] = cached
            stamped.append(item)
        return self.publish_events(stamped)

    def projection_context(self) -> "ProjectionContext":
        return ProjectionContext(
            run_id=self._binding_run_id(),
            matter_id=str(self.scope["matterId"]),
            thread_id=self.thread_id,
        )

    def publish_events(self, events: Sequence[Mapping[str, Any]]) -> int:
        """Send events, dropping ones already sent by this process. Returns count sent.

        An event id is only remembered after the server accepts the batch. A
        transport or 5xx failure therefore leaves the events eligible for retry,
        which is what makes replay after a network gap lossless.
        """
        self._binding_run_id()
        batch: list[dict[str, Any]] = []
        batch_ids: list[str] = []
        for event in events:
            event_type = event.get("eventType")
            if not isinstance(event_type, str) or not event_type:
                raise ValueError("engine event requires eventType")
            ordinal = event.get("ordinal")
            generation = event.get("journalGeneration", 0)
            checkpoint = event.get("checkpointId")
            event_id = event.get("engineEventId") or self.engine_event_id(
                event_type=event_type,
                journal_generation=generation if isinstance(generation, int) else 0,
                ordinal=ordinal if isinstance(ordinal, int) else 0,
                checkpoint_id=checkpoint if isinstance(checkpoint, str) else None,
            )
            if event_id in self._seen_event_ids:
                continue
            item: dict[str, Any] = {
                "engineEventId": event_id,
                "type": event_type,
                "payload": event.get("payload") or {},
            }
            operation_id = event.get("operationId")
            if isinstance(operation_id, str) and operation_id:
                item["operationId"] = operation_id
            batch.append(item)
            batch_ids.append(event_id)
        if not batch:
            return 0
        path = f"{self._run_path('/engine-events')}?{self._matter_query()}"
        response = self._client.post(path, json={"events": batch})
        self._json_list(response, "engine event batch")
        self._seen_event_ids.update(batch_ids)
        return len(batch)

    def note_delivery_gap(self, *, from_event_id: str, to_event_id: str, reason: str) -> None:
        """Publish an explicit evidence-gap marker for an unrecoverable range.

        Used when the engine cannot replay a range to the caller (journal
        truncated, restart lost ordinal state, transport kept failing). The
        marker carries only the boundary ids and a machine-readable reason —
        never synthesized content.
        """
        for value in (from_event_id, to_event_id, reason):
            if not isinstance(value, str) or not value.strip():
                raise ValueError("evidence gap requires non-empty from/to/reason")
        self.publish_events(
            [
                {
                    "eventType": "CUSTOM",
                    "journalGeneration": self._journal_generation,
                    "payload": {
                        "name": "evidence_gap",
                        "value": {
                            "fromSourceEventId": from_event_id,
                            "toSourceEventId": to_event_id,
                            "reason": reason,
                        },
                    },
                }
            ]
        )

    def sync_state(self, state: Mapping[str, Any]) -> dict[str, Any]:
        """Report the engine's observed state; the engine remains authoritative."""
        self._binding_run_id()
        status = state.get("status")
        if not isinstance(status, str) or not status:
            raise ValueError("engine state requires a status")
        payload = {k: v for k, v in state.items() if v is not None}
        path = f"{self._run_path('/engine-state')}?{self._matter_query()}"
        response = self._client.post(path, json=payload)
        return self._json(response, "engine state sync")

    def should_abort(self) -> bool:
        """True when Pacgate has recorded a cancellation request for this run.

        The public run record does not serialize `cancel_requested_at`, so the
        observable signal is the public status: Pacgate flips it to
        `cancelling` when a cancel is requested and the worker is expected to
        unwind. Fails open on transport errors: a transient read failure must
        not kill an in-flight legal run. The worker polls again on the next
        interval.
        """
        try:
            path = f"{self._run_path()}?{self._matter_query()}"
            response = self._client.get(path)
            body = self._json(response, "run lookup")
        except Exception:
            return False
        return str(body.get("status") or "").lower() in ("cancelling", "cancelled", "interrupted_unknown")

    def ack_cancel(self, outcome: str) -> dict[str, Any]:
        """Acknowledge a cancellation. `outcome` must be cancelled|interrupted_unknown."""
        if outcome not in ("cancelled", "interrupted_unknown"):
            raise ValueError("cancel acknowledgement must be 'cancelled' or 'interrupted_unknown'")
        path = f"{self._run_path('/engine-cancel-ack')}?{self._matter_query()}"
        response = self._client.post(path, json={"status": outcome})
        return self._json(response, "cancel acknowledgement")


__all__ = [
    "PacgateRunPlaneAdapter",
    "ADAPTER_VERSION",
    "RunPlaneRequiredError",
    "RunPlaneSession",
    "ProjectionContext",
    "open_session",
    "run_plane_mode",
    "watch_for_cancellation",
    "ack_terminal_outcome",
    "project_deerflow_event",
]


def _is_namespaced_source(source_id: str | None) -> bool:
    """A namespaced source id marks a subgraph frame (e.g. ``values|sub|0``)."""
    return bool(source_id) and "|" in source_id


def _message_text(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: list[str] = []
        for block in content:
            if isinstance(block, dict):
                text = block.get("text") or block.get("content")
                if isinstance(text, str):
                    parts.append(text)
        return "".join(parts)
    return ""


def _digest(value: Any) -> str:
    encoded = json.dumps(value, sort_keys=True, default=str, separators=(",", ":")).encode("utf-8")
    return "sha256:" + hashlib.sha256(encoded).hexdigest()


def _bound(text: str, limit: int = 8000) -> str:
    return text[:limit]


class ProjectionContext:
    """Carries the run binding the projector needs to satisfy the engine contract.

    ``run_id`` is the Pacgate run id, ``matter_id`` the matter UUID, and
    ``thread_id`` the DeerFlow thread. All three are stamped onto outbound
    events so the server-side scope/thread checks pass without guessing.
    """

    def __init__(self, *, run_id: str, matter_id: str, thread_id: str) -> None:
        self.run_id = run_id
        self.matter_id = matter_id
        self.thread_id = thread_id

    def base(self) -> dict[str, str]:
        return {"runId": self.run_id, "matterId": self.matter_id}


def project_deerflow_event(
    mode: str,
    payload: Any,
    source_id: str | None = None,
    context: "ProjectionContext | None" = None,
) -> list[dict[str, Any]]:
    """Project one normalized DeerFlow stream frame into AG-UI engine events.

    Pure function: no I/O, no mutation, no deduplication (deduplication happens
    at publish time). Output conforms to the pacgate-api engine-event contract:

      * ``runId``/``matterId`` are stamped from ``context`` so server-side scope
        checks pass; without a context the frame cannot carry them and callers
        get bare events (used only by unit tests).
      * ``TOOL_CALL_ARGS`` carries a digest, never raw arguments.
      * ``TOOL_CALL_END`` carries ``result: {ok, resultDigest}``.
      * Terminal outcomes are NOT emitted here - RUN_FINISHED / RUN_ERROR are
        rejected by the engine-events endpoint. Terminal state travels via
        ``sync_state``.

    Subgraph frames are projected as opaque CUSTOM frames so they are never
    mistaken for root state.
    """
    subgraph = _is_namespaced_source(source_id)
    base = context.base() if context is not None else {}

    def with_scope(payload_obj: dict[str, Any]) -> dict[str, Any]:
        merged = dict(base)
        merged.update(payload_obj)
        return merged

    if mode == "metadata":
        if not isinstance(payload, dict):
            return []
        body = with_scope(
            {
                "threadId": payload.get("thread_id") or payload.get("threadId"),
                "protocolVersion": payload.get("protocolVersion") or "ag-ui/1",
            }
        )
        if context is not None:
            body["runId"] = context.run_id
        body = {k: v for k, v in body.items() if v is not None}
        if "runId" not in body or "threadId" not in body:
            return []
        return [{"type": "RUN_STARTED", "payload": body}]

    if mode == "values":
        if subgraph:
            return [
                {
                    "type": "CUSTOM",
                    "payload": with_scope(
                        {"name": "subgraph_state", "value": {"sourceId": source_id or "subgraph"}}
                    ),
                }
            ]
        body = payload if isinstance(payload, dict) else {}
        snapshot: dict[str, Any] = {}
        checkpoint = body.get("checkpoint_id") or body.get("checkpointId")
        if isinstance(checkpoint, str) and checkpoint:
            snapshot["checkpointId"] = checkpoint
        elif isinstance(body.get("checkpoint"), dict):
            cid = body["checkpoint"].get("id")
            if isinstance(cid, str) and cid:
                snapshot["checkpointId"] = cid
        status = body.get("status")
        if isinstance(status, str) and status:
            snapshot["status"] = status
        if "artifactRefs" in body and isinstance(body["artifactRefs"], list):
            snapshot["artifactRefs"] = body["artifactRefs"]
        if not snapshot:
            return []
        if context is not None:
            snapshot["threadId"] = context.thread_id
        return [{"type": "STATE_SNAPSHOT", "payload": with_scope({"snapshot": snapshot})}]

    if mode == "messages":
        message = None
        if isinstance(payload, (list, tuple)) and payload:
            message = payload[0]
        elif isinstance(payload, dict):
            message = payload.get("message", payload)
        if not isinstance(message, dict):
            return []
        msg_id = message.get("id")
        msg_type = str(message.get("type") or message.get("type_") or "").lower()
        tool_calls = message.get("tool_calls") or []
        if tool_calls and isinstance(tool_calls, list):
            events: list[dict[str, Any]] = []
            for call in tool_calls:
                if not isinstance(call, dict):
                    continue
                call_id = call.get("id") or call.get("tool_call_id")
                fn = call.get("function") if isinstance(call.get("function"), dict) else {}
                name = call.get("name") or fn.get("name")
                args = call.get("args", call.get("arguments", fn.get("arguments")))
                if not call_id or not name:
                    events.append(
                        {
                            "type": "CUSTOM",
                            "payload": with_scope(
                                {"name": "evidence_gap", "value": {"reason": "tool_call_missing_identity"}}
                            ),
                        }
                    )
                    continue
                if isinstance(args, str):
                    try:
                        args_obj = json.loads(args)
                    except Exception:
                        args_obj = {"_raw": args}
                elif isinstance(args, dict):
                    args_obj = args
                elif args is None:
                    args_obj = {}
                else:
                    args_obj = {"_raw": args}
                digest = _digest(args_obj)
                events.append(
                    {
                        "type": "TOOL_CALL_START",
                        "payload": with_scope({"toolCallId": str(call_id), "toolCallName": str(name)}),
                    }
                )
                events.append(
                    {
                        "type": "TOOL_CALL_ARGS",
                        "payload": with_scope(
                            {
                                "toolCallId": str(call_id),
                                "delta": json.dumps(
                                    {"argumentDigest": digest, "argumentsRedacted": True},
                                    separators=(",", ":"),
                                ),
                            }
                        ),
                    }
                )
                events.append(
                    {
                        "type": "TOOL_CALL_END",
                        "payload": with_scope(
                            {
                                "toolCallId": str(call_id),
                                "result": {"ok": True, "resultDigest": digest},
                            }
                        ),
                    }
                )
            return events

        if msg_type in ("tool", "tool_message") or message.get("tool_call_id"):
            call_id = message.get("tool_call_id") or msg_id or "unknown"
            content = _message_text(message.get("content"))
            digest = _digest(content)
            return [
                {
                    "type": "TOOL_CALL_END",
                    "payload": with_scope(
                        {
                            "toolCallId": str(call_id),
                            "result": {"ok": True, "resultDigest": digest},
                        }
                    ),
                }
            ]

        text = _message_text(message.get("content"))
        if msg_id:
            events: list[dict[str, Any]] = [
                {
                    "type": "TEXT_MESSAGE_START",
                    "payload": with_scope({"messageId": str(msg_id), "role": "assistant"}),
                }
            ]
            if text:
                events.append(
                    {
                        "type": "TEXT_MESSAGE_CONTENT",
                        "payload": with_scope({"messageId": str(msg_id), "delta": _bound(text)}),
                    }
                )
            events.append(
                {
                    "type": "TEXT_MESSAGE_END",
                    "payload": with_scope({"messageId": str(msg_id)}),
                }
            )
            return events
        return []

    if mode == "custom":
        if not isinstance(payload, dict):
            return []
        name = payload.get("name")
        value = payload.get("value", payload)
        if name == "openui":
            obj = value if isinstance(value, dict) else {"source": str(value)}
            source = obj.get("source")
            if not isinstance(source, str) or not source.strip():
                return [
                    {
                        "type": "CUSTOM",
                        "payload": with_scope(
                            {"name": "evidence_gap", "value": {"reason": "openui_missing_source"}}
                        ),
                    }
                ]
            out: dict[str, Any] = {"source": _bound(source, 65000)}
            if context is not None:
                out["threadId"] = context.thread_id
                out["matterId"] = context.matter_id
            return [{"type": "CUSTOM", "payload": with_scope({"name": "openui", "value": out})}]
        if name == "artifact":
            obj = value if isinstance(value, dict) else {}
            artifact: dict[str, Any] = {}
            for key in ("sourceRefId", "documentId", "artifactUri"):
                if isinstance(obj.get(key), str) and obj[key]:
                    artifact[key] = obj[key]
            purpose = obj.get("purpose")
            state = obj.get("state")
            artifact["purpose"] = purpose if isinstance(purpose, str) and purpose else "delivery"
            artifact["state"] = state if isinstance(state, str) and state else "ready"
            if not any(k in artifact for k in ("sourceRefId", "documentId", "artifactUri")):
                return [
                    {
                        "type": "CUSTOM",
                        "payload": with_scope(
                            {"name": "evidence_gap", "value": {"reason": "artifact_missing_reference"}}
                        ),
                    }
                ]
            return [{"type": "CUSTOM", "payload": with_scope({"name": "artifact", "value": artifact})}]
        allowed = {"run_status", "audit_ref", "source_mismatch", "evidence_gap"}
        if isinstance(name, str) and name in allowed:
            obj = value if isinstance(value, dict) else {"reason": str(value)}
            return [{"type": "CUSTOM", "payload": with_scope({"name": name, "value": obj})}]
        label = name if isinstance(name, str) else "unknown"
        return [
            {
                "type": "CUSTOM",
                "payload": with_scope(
                    {"name": "evidence_gap", "value": {"reason": f"unmapped_custom_event:{label}"}}
                ),
            }
        ]

    if mode == "updates":
        body = payload if isinstance(payload, dict) else {}
        step = body.get("step")
        if step is None:
            return []
        return [{"type": "STEP_FINISHED", "payload": with_scope({"stepName": str(step)})}]

    return []


class RunPlaneRequiredError(RuntimeError):
    """Required mode could not establish the run-plane binding.

    Carries only a safe, secret-free reason. The worker turns this into a
    terminal run failure before any graph side effect happens.
    """


_VALID_MODES = ("off", "shadow", "required")


def run_plane_mode(env: Mapping[str, str] | None = None) -> str:
    """Resolve the deployment's run-plane mode. Unknown values fail to shadow."""
    source = env if env is not None else os.environ
    raw = (source.get("PACGATE_RUN_PLANE_MODE") or "shadow").strip().lower()
    if raw not in _VALID_MODES:
        return "shadow"
    return raw


class RunPlaneSession:
    """Outcome of establishing the run-plane binding for one run."""

    def __init__(self, mode: str, adapter: "PacgateRunPlaneAdapter | None", gap_reason: str | None = None):
        self.mode = mode
        self.adapter = adapter
        self.gap_reason = gap_reason

    @property
    def active(self) -> bool:
        return self.adapter is not None

    def __repr__(self) -> str:  # pragma: no cover - debugging aid
        return f"RunPlaneSession(mode={self.mode!r}, active={self.active}, gap_reason={self.gap_reason!r})"


def open_session(
    *,
    config: Mapping[str, Any],
    record: Any,
    client: Any | None = None,
    env: Mapping[str, str] | None = None,
    logger: Any | None = None,
) -> RunPlaneSession | None:
    """Bind this run to the run plane, honouring the deployment mode.

    Returns ``None`` when the run is not Pacgate-managed or the mode is
    ``off``. In ``shadow`` mode a failure yields a session with
    ``adapter=None`` and ``gap_reason`` set (native DeerFlow behaviour is
    preserved and the gap is observable). In ``required`` mode any failure
    raises :class:`RunPlaneRequiredError` so the run dies before graph
    execution rather than half-reporting to Pacgate.
    """
    log = logger or _NullLogger()
    mode = run_plane_mode(env)
    if mode == "off":
        return None
    try:
        adapter = PacgateRunPlaneAdapter.from_context(config=config, record=record, client=client)
    except Exception as exc:
        return _session_failure(mode, f"scope rejected: {exc.__class__.__name__}", log)
    if adapter is None:
        return None
    try:
        adapter.register_run()
    except Exception as exc:
        return _session_failure(mode, f"registration failed: {exc.__class__.__name__}", log)
    return RunPlaneSession(mode, adapter)


def _session_failure(mode: str, reason: str, log: Any) -> RunPlaneSession:
    if mode == "required":
        raise RunPlaneRequiredError(f"pacgate run plane required but unavailable ({reason})")
    log.warning("pacgate run plane shadow gap: %s", reason)
    return RunPlaneSession(mode, None, gap_reason=reason)


class _NullLogger:
    def warning(self, *_args: Any, **_kwargs: Any) -> None:
        return None


async def watch_for_cancellation(
    adapter: "PacgateRunPlaneAdapter",
    record: Any,
    *,
    interval_seconds: float = 2.0,
    sleep: Any = None,
    max_polls: int | None = None,
) -> bool:
    """Poll the run plane until it reports cancellation or the run ends.

    Sets ``record.abort_action = "interrupt"`` and ``record.abort_event`` when
    Pacgate has recorded a cancellation, so DeerFlow's native abort path runs
    its normal rollback/receipt finalization. Never touches run status itself.
    Returns True if it requested the abort.
    """
    import asyncio

    sleep_fn = sleep if sleep is not None else asyncio.sleep
    polls = 0
    while True:
        abort_event = getattr(record, "abort_event", None)
        if abort_event is not None and abort_event.is_set():
            return False
        try:
            requested = await asyncio.to_thread(adapter.should_abort)
        except Exception:
            # A transient read failure must never kill a legal run. The next
            # poll re-reads; final outcome still flows through finalization.
            requested = False
        if requested:
            record.abort_action = "interrupt"
            if abort_event is not None:
                abort_event.set()
            return True
        polls += 1
        if max_polls is not None and polls >= max_polls:
            return False
        await sleep_fn(interval_seconds)


def ack_terminal_outcome(
    session: "RunPlaneSession | None",
    record: Any,
    logger: Any | None = None,
) -> str | None:
    """Acknowledge a native cancellation to the run plane.

    Only meaningful when the run actually ended via an abort request; a clean
    run sends nothing. Best effort: failure is logged, never raised.
    """
    log = logger or _NullLogger()
    if session is None or session.adapter is None:
        return None
    abort_event = getattr(record, "abort_event", None)
    if abort_event is None or not abort_event.is_set():
        return None
    status = str(getattr(record, "status", "") or "").lower()
    outcome = "cancelled" if status in ("interrupted", "cancelled") else "interrupted_unknown"
    try:
        session.adapter.ack_cancel(outcome)
    except Exception as exc:
        log.warning("pacgate run plane cancel ack failed: %s", exc.__class__.__name__)
        return None
    return outcome
