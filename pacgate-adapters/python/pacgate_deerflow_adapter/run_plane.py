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

import json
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

    def publish_events(self, events: Sequence[Mapping[str, Any]]) -> int:
        """Send events, dropping ones already sent by this process. Returns count sent."""
        self._binding_run_id()
        batch: list[dict[str, Any]] = []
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
            self._seen_event_ids.add(event_id)
            item: dict[str, Any] = {
                "engineEventId": event_id,
                "type": event_type,
                "payload": event.get("payload") or {},
            }
            operation_id = event.get("operationId")
            if isinstance(operation_id, str) and operation_id:
                item["operationId"] = operation_id
            batch.append(item)
        if not batch:
            return 0
        path = f"{self._run_path('/engine-events')}?{self._matter_query()}"
        response = self._client.post(path, json={"events": batch})
        self._json(response, "engine event batch")
        return len(batch)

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

        Fails open on transport errors: a transient read failure must not kill
        an in-flight legal run. The worker polls again on its next boundary.
        """
        try:
            path = f"{self._run_path()}?{self._matter_query()}"
            response = self._client.get(path)
            body = self._json(response, "run lookup")
        except Exception:
            return False
        return bool(body.get("cancelRequestedAt"))

    def ack_cancel(self, outcome: str) -> dict[str, Any]:
        """Acknowledge a cancellation. `outcome` must be cancelled|interrupted_unknown."""
        if outcome not in ("cancelled", "interrupted_unknown"):
            raise ValueError("cancel acknowledgement must be 'cancelled' or 'interrupted_unknown'")
        path = f"{self._run_path('/engine-cancel-ack')}?{self._matter_query()}"
        response = self._client.post(path, json={"status": outcome})
        return self._json(response, "cancel acknowledgement")


__all__ = ["PacgateRunPlaneAdapter", "ADAPTER_VERSION"]
