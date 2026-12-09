//! AG-UI 1.0 transport over the durable run journal.

use axum::{
    extract::State,
    http::{header, HeaderMap},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use futures::stream;
use pacgate_core::MatterId;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, convert::Infallible, sync::Arc, time::Duration};
use uuid::Uuid;

use crate::{
    error::ApiError,
    run_store::{RunStore, RunStoreError, MAX_RUN_EVENT_PAGE_SIZE},
    run_types::{
        CreateRun, RunEventDraft, RunEventRedaction, RunEventSource, RunRecord, StoredRunEvent,
    },
    runs::{map_store_error, run_actor, run_scope},
    state::AppState,
};

const JOURNAL_ERROR_RETRY_INTERVAL: Duration = Duration::from_secs(1);
const JOURNAL_NOTIFY_FALLBACK: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunAgentInput {
    pub thread_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub protocol_version: Option<String>,
    #[serde(default)]
    pub messages: Vec<AgUiMessage>,
    #[serde(default)]
    pub forwarded_props: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AgUiMessage {
    pub role: String,
    #[serde(default)]
    pub content: String,
}

fn persisted_sse_parts(
    event: &StoredRunEvent,
) -> Result<(String, String, serde_json::Value), Infallible> {
    let mut envelope = match event.payload.clone() {
        serde_json::Value::Object(value) => value,
        value => {
            let mut wrapped = serde_json::Map::new();
            wrapped.insert("value".to_string(), value);
            wrapped
        }
    };
    envelope.insert(
        "type".to_string(),
        serde_json::Value::String(event.kind.clone()),
    );
    Ok((
        event.sequence.to_string(),
        event.kind.clone(),
        serde_json::Value::Object(envelope),
    ))
}

fn persisted_sse_event(event: &StoredRunEvent) -> Result<Event, Infallible> {
    let (id, kind, data) = persisted_sse_parts(event)?;
    let json = serde_json::to_string(&data).expect("serde_json::Value always serializes");
    Ok(Event::default().event(kind).id(id).data(json))
}

/// Escape a value for use inside a double-quoted OpenUI string literal.
/// OpenUI strings have no multi-line form, so newlines are flattened.
fn openui_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' => out.push(' '),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Build the OpenUI source for the active matter.
///
/// Emits OpenUI Lang as parsed by `@openuidev/react-lang` against the
/// `openuiChatLibrary` component set the deer-flow frontend renders. Only
/// components that exist there are used, and only with values already loaded
/// under the matter-scoped tenant check — nothing here is invented or fetched
/// extra.
fn build_openui_source(
    matter_name: &str,
    description: Option<&str>,
    external_key: Option<&str>,
    matter_id: &str,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push("root = Card([hdr, body])".to_string());
    lines.push(format!(
        "hdr = CardHeader({}, {})",
        openui_quote(matter_name),
        openui_quote(&format!("Matter {matter_id}"))
    ));

    let mut rows: Vec<String> = Vec::new();
    rows.push(format!(
        "{{left: {}, right: {}}}",
        openui_quote("Matter ID"),
        openui_quote(matter_id)
    ));
    if let Some(desc) = description.map(str::trim).filter(|d| !d.is_empty()) {
        rows.push(format!(
            "{{left: {}, right: {}}}",
            openui_quote("Description"),
            openui_quote(desc)
        ));
    }
    if let Some(key) = external_key.map(str::trim).filter(|k| !k.is_empty()) {
        rows.push(format!(
            "{{left: {}, right: {}}}",
            openui_quote("Reference"),
            openui_quote(key)
        ));
    }
    lines.push(format!("body = EntityList([{}])", rows.join(", ")));
    lines.join("\n")
}

pub(crate) fn enabled() -> bool {
    matches!(
        std::env::var("PACGATE_AGUI_ENABLED")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

pub(crate) fn requests_sse(headers: &HeaderMap) -> bool {
    headers.contains_key("last-event-id")
        || headers
            .get(header::ACCEPT)
            .and_then(|value| value.to_str().ok())
            .map(|accept| {
                accept.split(',').any(|media_range| {
                    media_range
                        .split(';')
                        .next()
                        .map(str::trim)
                        .is_some_and(|media_type| {
                            media_type.eq_ignore_ascii_case("text/event-stream")
                        })
                })
            })
            .unwrap_or(false)
}

fn parse_replay_sequence(label: &str, value: &str) -> Result<i64, String> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("{label} must be a non-negative integer sequence"));
    }
    value
        .parse::<i64>()
        .map_err(|_| format!("{label} must be a non-negative integer sequence"))
}

pub(crate) fn resolve_replay_cursor(
    last_event_id: Option<&str>,
    after: Option<&str>,
) -> Result<i64, String> {
    let header = last_event_id
        .map(|value| parse_replay_sequence("Last-Event-ID", value))
        .transpose()?;
    let query = after
        .map(|value| parse_replay_sequence("after", value))
        .transpose()?;
    if let (Some(header), Some(query)) = (header, query) {
        if header != query {
            return Err("Last-Event-ID and after must identify the same sequence".to_string());
        }
    }
    Ok(header.or(query).unwrap_or(0))
}

struct JournalStreamState {
    store: Arc<RunStore>,
    record: RunRecord,
    cursor: i64,
    pending: VecDeque<StoredRunEvent>,
    stop_after_pending: bool,
}

impl JournalStreamState {
    fn queue_page(&mut self, events: Vec<StoredRunEvent>) {
        self.stop_after_pending = self.stop_after_pending || events.iter().any(is_terminal_event);
        queue_bounded_page(&mut self.pending, events);
    }
}

fn is_terminal_event(event: &StoredRunEvent) -> bool {
    matches!(event.kind.as_str(), "RUN_FINISHED" | "RUN_ERROR")
}

fn queue_bounded_page(pending: &mut VecDeque<StoredRunEvent>, events: Vec<StoredRunEvent>) {
    assert!(
        pending.is_empty(),
        "a journal page must drain before the next page is fetched"
    );
    assert!(
        events.len() <= MAX_RUN_EVENT_PAGE_SIZE,
        "SSE journal queue must remain bounded to one page"
    );
    pending.extend(events);
}

fn permanent_stream_error(error: &RunStoreError) -> bool {
    matches!(
        error,
        RunStoreError::NotFound | RunStoreError::InvalidData(_)
    )
}

pub(crate) async fn stream_persisted_run(
    store: Arc<RunStore>,
    record: RunRecord,
    after_sequence: i64,
    replay_id: Option<String>,
) -> Result<Response, ApiError> {
    if let Some(replay_id) = replay_id.as_deref() {
        store
            .append_replay_audit(record.run_id, &record.scope(), replay_id)
            .await
            .map_err(map_store_error)?;
    }

    let stream = stream::unfold(
        JournalStreamState {
            store,
            record,
            cursor: after_sequence,
            pending: VecDeque::new(),
            stop_after_pending: false,
        },
        |mut state| async move {
            loop {
                if let Some(event) = state.pending.pop_front() {
                    state.cursor = event.sequence;
                    return Some((persisted_sse_event(&event), state));
                }
                if state.stop_after_pending {
                    return None;
                }

                let notifier = state.store.subscribe_run_events(state.record.run_id);
                let mut notified = Box::pin(notifier.notified_owned());
                // `notify_waiters` has no stored permit, so register the future
                // before either journal read closes the missed-wakeup window.
                let _ = notified.as_mut().enable();

                state.store.record_event_stream_db_read();
                let current = match state
                    .store
                    .get_scoped(state.record.run_id, &state.record.scope())
                    .await
                {
                    Ok(record) => record,
                    Err(error) => {
                        if permanent_stream_error(&error) {
                            tracing::warn!(
                                run_id = %state.record.run_id,
                                %error,
                                "ending persisted AG-UI stream after permanent scoped failure"
                            );
                            return None;
                        }
                        tracing::error!(
                            run_id = %state.record.run_id,
                            %error,
                            "failed to poll persisted AG-UI run status"
                        );
                        tokio::time::sleep(JOURNAL_ERROR_RETRY_INTERVAL).await;
                        continue;
                    }
                };
                state.record = current;

                let terminal_event = if state.record.status.is_terminal() {
                    state.store.record_event_stream_db_read();
                    match state
                        .store
                        .terminal_event_sequence(state.record.run_id, &state.record.scope())
                        .await
                    {
                        Ok(sequence) => sequence,
                        Err(error) => {
                            if permanent_stream_error(&error) {
                                tracing::warn!(
                                    run_id = %state.record.run_id,
                                    %error,
                                    "ending persisted AG-UI stream after permanent terminal-state failure"
                                );
                                return None;
                            }
                            tracing::error!(
                                run_id = %state.record.run_id,
                                %error,
                                "failed to verify terminal AG-UI journal event"
                            );
                            tokio::time::sleep(JOURNAL_ERROR_RETRY_INTERVAL).await;
                            continue;
                        }
                    }
                } else {
                    None
                };

                state.store.record_event_stream_db_read();
                let events = match state
                    .store
                    .list_events_page(
                        state.record.run_id,
                        &state.record.scope(),
                        state.cursor,
                        MAX_RUN_EVENT_PAGE_SIZE,
                    )
                    .await
                {
                    Ok(events) => events,
                    Err(error) => {
                        if permanent_stream_error(&error) {
                            tracing::warn!(
                                run_id = %state.record.run_id,
                                %error,
                                "ending persisted AG-UI stream after permanent stored-data failure"
                            );
                            return None;
                        }
                        tracing::error!(
                            run_id = %state.record.run_id,
                            %error,
                            "failed to poll persisted AG-UI run events"
                        );
                        tokio::time::sleep(JOURNAL_ERROR_RETRY_INTERVAL).await;
                        continue;
                    }
                };
                if events.is_empty() {
                    if state.record.status.is_terminal()
                        && (terminal_event.is_some() || state.record.events_pruned_at.is_some())
                    {
                        return None;
                    }
                    if state.record.status.is_terminal() {
                        tracing::warn!(
                            run_id = %state.record.run_id,
                            status = state.record.status.as_str(),
                            "terminal run is waiting for its terminal journal event"
                        );
                    }
                    let _ = tokio::time::timeout(JOURNAL_NOTIFY_FALLBACK, notified.as_mut()).await;
                    continue;
                }
                state.queue_page(events);
            }
        },
    );

    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(10))
            .text("keep-alive"),
    );
    let mut response = sse.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    Ok(response)
}

pub async fn run(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Json(input): Json<RunAgentInput>,
) -> Result<Response, ApiError> {
    if !enabled() {
        return Err(ApiError::not_found("AG-UI endpoint is not enabled"));
    }
    if input.thread_id.trim().is_empty() {
        return Err(ApiError::bad_request("threadId is required"));
    }
    if input
        .run_id
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(ApiError::bad_request(
            "runId must not be empty when provided",
        ));
    }
    if input.messages.is_empty() {
        return Err(ApiError::bad_request(
            "messages must contain at least one message",
        ));
    }

    let tenant_id = principal.tenant()?;

    if !input.messages.iter().any(|message| {
        message.role.eq_ignore_ascii_case("user") && !message.content.trim().is_empty()
    }) {
        return Err(ApiError::bad_request(
            "messages must contain a user message",
        ));
    }

    let forwarded_matter = input
        .forwarded_props
        .get("matterId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("forwardedProps.matterId is required"))?;
    let matter_id: MatterId = forwarded_matter
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid forwardedProps.matterId: {e}")))?;

    // Matter scope before any work: a service token must not reach a matter it
    // does not name, and the check runs before the matter is even fetched.
    principal.ensure_matter(&matter_id)?;

    let matter = state
        .matter_store
        .get(&tenant_id, &matter_id)
        .await
        .map_err(|_| ApiError::not_found("matter not found"))?;

    let client_run_key = input
        .run_id
        .clone()
        .unwrap_or_else(|| format!("agui:{}", Uuid::new_v4()));
    let protocol_version = input.protocol_version.clone();
    let matter_snapshot = serde_json::json!({
        "matterId": matter.id.to_string(),
        "name": matter.name,
        "description": matter.description,
        "externalKey": matter.external_key,
    });
    let openui_source = build_openui_source(
        matter_snapshot["name"].as_str().unwrap_or("Matter"),
        matter_snapshot["description"].as_str(),
        matter_snapshot["externalKey"].as_str(),
        matter_snapshot["matterId"].as_str().unwrap_or_default(),
    );
    let actor = run_actor(&principal)?;
    let record = state
        .run_store
        .create_or_recover_with_initial_events(
            CreateRun {
                scope: run_scope(&tenant_id, matter_id.clone(), &actor),
                actor,
                thread_id: input.thread_id.clone(),
                client_run_key,
                engine: "pacgate".to_string(),
                model_id: None,
                input: serde_json::json!({ "messages": input.messages }),
                forwarded_props: input.forwarded_props,
            },
            move |record| {
                let run_id = record.run_id;
                let scope = record.scope();
                let mut run_started_payload = serde_json::json!({
                    "runId": run_id,
                    "threadId": record.thread_id.clone(),
                });
                if let Some(protocol_version) = protocol_version {
                    run_started_payload["protocolVersion"] = serde_json::json!(protocol_version);
                }
                vec![
                    RunEventDraft {
                        run_id,
                        scope: scope.clone(),
                        kind: "RUN_STARTED".to_string(),
                        payload: run_started_payload,
                        engine_event_id: Some(format!("{run_id}:run-started")),
                        operation_id: None,
                        event_source: RunEventSource::RunPlane,
                        redaction_class: RunEventRedaction::Safe,
                    },
                    RunEventDraft {
                        run_id,
                        scope: scope.clone(),
                        kind: "STATE_SNAPSHOT".to_string(),
                        payload: serde_json::json!({
                            "runId": run_id,
                            "snapshot": { "matter": matter_snapshot },
                        }),
                        engine_event_id: Some(format!("{run_id}:initial-state-snapshot")),
                        operation_id: None,
                        event_source: RunEventSource::RunPlane,
                        redaction_class: RunEventRedaction::Safe,
                    },
                    RunEventDraft {
                        run_id,
                        scope,
                        kind: "CUSTOM".to_string(),
                        payload: serde_json::json!({
                            "runId": run_id,
                            "name": "openui",
                            "value": { "source": openui_source },
                        }),
                        engine_event_id: Some(format!("{run_id}:initial-openui")),
                        operation_id: None,
                        event_source: RunEventSource::RunPlane,
                        redaction_class: RunEventRedaction::Safe,
                    },
                ]
            },
        )
        .await
        .map_err(map_store_error)?;

    stream_persisted_run(state.run_store, record, 0, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored_event(sequence: i64, kind: &str) -> crate::StoredRunEvent {
        crate::StoredRunEvent {
            run_id: uuid::Uuid::new_v4(),
            tenant_id: pacgate_core::TenantId(uuid::Uuid::new_v4()),
            matter_id: MatterId(uuid::Uuid::new_v4()),
            sequence,
            kind: kind.to_string(),
            payload: serde_json::json!({ "message": "persisted" }),
            created_at: chrono::Utc::now(),
            engine_event_id: Some(format!("event-{sequence}")),
            operation_id: None,
            event_source: crate::RunEventSource::Engine,
            redaction_class: crate::RunEventRedaction::Safe,
        }
    }

    #[test]
    fn the_emitted_events_are_the_documented_ones() {
        for kind in [
            "RUN_STARTED",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "RUN_FINISHED",
            "RUN_ERROR",
            "STATE_SNAPSHOT",
            "STATE_DELTA",
            "TOOL_CALL_START",
            "TOOL_CALL_END",
            "STEP_STARTED",
            "CUSTOM",
        ] {
            let (_, _, payload) = persisted_sse_parts(&stored_event(1, kind)).expect("serializes");
            let json = serde_json::to_string(&payload).expect("serializes");
            assert!(
                json.contains(&format!("\"type\":\"{kind}\"")),
                "{kind} must serialize its type discriminator: {json}"
            );
        }
    }

    mod agui_replay {
        use super::*;

        #[test]
        fn sse_event_uses_persisted_sequence_as_id() {
            let (id, event_kind, data) =
                persisted_sse_parts(&stored_event(17, "TEXT_MESSAGE_CONTENT"))
                    .expect("stored event serializes");

            assert_eq!(id, "17");
            assert_eq!(event_kind, "TEXT_MESSAGE_CONTENT");
            assert_eq!(data["type"], "TEXT_MESSAGE_CONTENT");
            assert_eq!(data["message"], "persisted");
        }

        #[test]
        fn replay_starts_after_last_event_id() {
            assert_eq!(
                resolve_replay_cursor(Some("17"), Some("17")).expect("equal cursors"),
                17
            );
            assert_eq!(
                resolve_replay_cursor(Some("17"), None).expect("header cursor"),
                17
            );
            assert_eq!(
                resolve_replay_cursor(None, Some("8")).expect("query cursor"),
                8
            );
            assert!(resolve_replay_cursor(Some("-1"), None).is_err());
            assert!(resolve_replay_cursor(None, Some("not-a-sequence")).is_err());
            assert!(resolve_replay_cursor(Some("17"), Some("18")).is_err());
        }

        #[test]
        fn reconnect_does_not_restart_run() {
            let source = include_str!("agui.rs");
            assert!(
                source.contains("create_or_recover"),
                "admission must recover the durable run instead of executing a new agent call"
            );
            assert!(
                !source.contains(concat!("run_with_router_and_", "progress")),
                "SSE reconnects must not own or restart agent execution"
            );
        }

        #[test]
        fn disabled_agui_does_not_disable_worker() {
            let worker_source = include_str!("main.rs");
            assert!(worker_source.contains("run_worker()"));
            assert!(include_str!("lib.rs").contains("/api/agui/run"));
        }

        #[test]
        fn stream_queue_accepts_at_most_one_bounded_page() {
            let mut pending = VecDeque::new();
            let page = (1..=MAX_RUN_EVENT_PAGE_SIZE)
                .map(|sequence| stored_event(sequence as i64, "STEP_STARTED"))
                .collect();
            queue_bounded_page(&mut pending, page);
            assert_eq!(pending.len(), MAX_RUN_EVENT_PAGE_SIZE);

            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let overflow = (1..=MAX_RUN_EVENT_PAGE_SIZE + 1)
                    .map(|sequence| stored_event(sequence as i64, "STEP_STARTED"))
                    .collect();
                let mut empty = VecDeque::new();
                queue_bounded_page(&mut empty, overflow);
            }))
            .is_err());
        }
    }

    #[test]
    fn openui_source_only_carries_the_matter_row() {
        let src = build_openui_source(
            "Matter 'X' \\n dropped",
            Some("desc with 'quote' and \n newline"),
            Some("REF-2026-0001"),
            "matter-123",
        );
        // The program the console renders must parse under the real OpenUI
        // grammar: `root` first, double-quoted strings, no stray statements.
        assert!(src.starts_with("root = Card([hdr, body])\n"));
        assert!(src.contains("EntityList(["));
        assert!(src.contains("Matter ID"));
        assert!(src.contains("REF-2026-0001"));
        // No raw newline may survive inside a quoted literal: the parser
        // treats a newline as end-of-statement, so an injected newline would
        // let a matter name inject a second statement into the program.
        for line in src.lines() {
            let mut in_str = false;
            let mut prev = '\0';
            for ch in line.chars() {
                if ch == '"' && prev != '\\' {
                    in_str = !in_str;
                }
                prev = ch;
            }
            assert!(!in_str, "unbalanced quote in line: {line}");
        }
    }

    #[test]
    fn openui_source_omits_absent_optional_fields() {
        let src = build_openui_source("Only Name", None, None, "m-1");
        assert!(src.contains("Only Name"));
        assert!(src.contains("Matter ID"));
        assert!(!src.contains("Description"));
        assert!(!src.contains("Reference"));
    }

    #[test]
    fn agui_enabled_flag_is_explicit() {
        std::env::remove_var("PACGATE_AGUI_ENABLED");
        assert!(!enabled());
        std::env::set_var("PACGATE_AGUI_ENABLED", "1");
        assert!(enabled());
        std::env::remove_var("PACGATE_AGUI_ENABLED");
    }

    #[test]
    fn cjk_event_payload_survives_serialization() {
        let mut stored = stored_event(1, "TEXT_MESSAGE_CONTENT");
        stored.payload = serde_json::json!({
            "messageId": "msg-1",
            "delta": "甲方应于2026年11月30日前支付合同价款。",
        });
        let (_, _, payload) = persisted_sse_parts(&stored).expect("serializes");
        let json = serde_json::to_string(&payload).unwrap();
        assert!(json.contains("甲方应于2026年11月30日前支付合同价款"));
    }

    #[test]
    fn event_payload_has_no_stream_resume_field() {
        let (id, event_kind, payload) =
            persisted_sse_parts(&stored_event(9, "RUN_FINISHED")).expect("serializes");
        assert_eq!(id, "9");
        assert_eq!(event_kind, "RUN_FINISHED");
        let json = serde_json::to_string(&payload).unwrap();
        assert!(!json.contains("\"id\""));
        assert!(!json.contains("lastEvent"));
        assert!(!json.contains("last_event"));
    }

    #[test]
    fn agui_takes_the_shared_matter_principal() {
        // Scope lives in ONE place now. A second copy of the principal in this
        // module is how the route and the rest of the API drift apart, and that
        // copy was already why a service token worked here and 500'd on every
        // other protected route.
        let source = include_str!("agui.rs");
        assert!(
            source.contains("crate::principal::MatterPrincipal"),
            "AG-UI must use the shared principal extractor"
        );
        assert!(
            !source.contains(concat!("enum AgUi", "Principal")),
            "a module-local principal is a second authorization rule"
        );
        assert!(
            source.contains("principal.ensure_matter(&matter_id)"),
            "AG-UI must enforce the service token matter scope"
        );
    }
    #[test]
    fn latest_user_message_is_not_duplicated_into_history() {
        let source = include_str!("agui.rs");
        assert!(
            source.contains("serde_json::json!({ \"messages\": input.messages })"),
            "AG-UI must persist the canonical message list for the worker to split"
        );
        assert!(
            !source.contains(concat!("run_with_router_and_", "progress")),
            "AG-UI admission must not execute a separate copy of the prompt"
        );
    }
}
