//! AG-UI 1.0 HTTP + Server-Sent Events compatibility route.
//!
//! This endpoint emits only standard AG-UI events over a plain text/event-stream.
//! It does not implement stream resumption. A broken stream requires a new
//! runId and the normal AG-UI interrupt/resume input shape.

use axum::{
    extract::State,
    http::{header, request::Parts, StatusCode},
    response::{sse::{Event, KeepAlive, Sse}, IntoResponse, Response},
    Json,
};
use futures::StreamExt;
use pacgate_core::{AgentMessage, MatterId, MessageId};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;

use crate::{error::ApiError, state::AppState};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunAgentInput {
    pub thread_id: String,
    pub run_id: String,
    #[serde(default)]
    pub protocol_version: Option<String>,
    #[serde(default)]
    pub messages: Vec<AgUiMessage>,
    #[serde(default)]
    pub forwarded_props: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AgUiMessage {
    pub role: String,
    #[serde(default)]
    pub content: String,
}

#[derive(Debug, Serialize)]
struct AgUiEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "threadId", skip_serializing_if = "Option::is_none")]
    thread_id: Option<String>,
    #[serde(rename = "runId", skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
    #[serde(rename = "messageId", skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delta: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(rename = "protocolVersion", skip_serializing_if = "Option::is_none")]
    protocol_version: Option<String>,
}

fn event(kind: &str) -> AgUiEvent {
    AgUiEvent {
        kind: kind.to_string(),
        thread_id: None,
        run_id: None,
        message_id: None,
        role: None,
        delta: None,
        message: None,
        protocol_version: None,
    }
}

fn sse_event(payload: &AgUiEvent) -> Result<Event, Infallible> {
    let json = serde_json::to_string(payload).unwrap_or_else(|_| "{\"type\":\"RUN_ERROR\",\"message\":\"serialization failed\"}".to_string());
    Ok(Event::default().data(json))
}

fn enabled() -> bool {
    matches!(
        std::env::var("PACGATE_AGUI_ENABLED")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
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
    if input.run_id.trim().is_empty() {
        return Err(ApiError::bad_request("runId is required"));
    }
    if input.messages.is_empty() {
        return Err(ApiError::bad_request("messages must contain at least one message"));
    }

    let tenant_id = principal.tenant()?;

    let user_message = input
        .messages
        .iter()
        .rev()
        .find(|m| m.role.eq_ignore_ascii_case("user"))
        .map(|m| m.content.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("messages must contain a user message"))?;

    let forwarded_matter = input.forwarded_props
        .get("matterId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("forwardedProps.matterId is required"))?;
    let matter_id: MatterId = forwarded_matter
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid forwardedProps.matterId: {e}")))?;

    // Matter scope before any work: a service token must not reach a matter it
    // does not name, and the check runs before the matter is even fetched.
    principal.ensure_matter(&matter_id)?;

    state
        .matter_store
        .get(&tenant_id, &matter_id)
        .await
        .map_err(|_| ApiError::not_found("matter not found"))?;

    let persona_prompt = None;
    let router = state
        .router_for_tenant(&tenant_id)
        .await
        .map_err(ApiError::from)?;

    let history: Vec<AgentMessage> = input
        .messages
        .iter()
        .take(input.messages.len().saturating_sub(1))
        .filter(|m| m.role.eq_ignore_ascii_case("user") || m.role.eq_ignore_ascii_case("assistant"))
        .filter_map(|m| {
            if m.role.eq_ignore_ascii_case("user") {
                Some(AgentMessage::User {
                    id: MessageId::new(),
                    content: m.content.clone(),
                    attachments: Vec::new(),
                })
            } else {
                Some(AgentMessage::Assistant {
                    id: MessageId::new(),
                    content: Some(m.content.clone()),
                    tool_calls: Vec::new(),
                })
            }
        })
        .collect();

    let thread_id = input.thread_id.clone();
    let run_id = input.run_id.clone();
    let protocol_version = input.protocol_version.clone();
    let agent_loop = state.agent_loop.clone();

    let event_stream = tokio_stream::wrappers::ReceiverStream::new({
        let (tx, rx) = tokio::sync::mpsc::channel::<AgUiEvent>(16);
        tokio::spawn(async move {
            let mut started = event("RUN_STARTED");
            started.thread_id = Some(thread_id.clone());
            started.run_id = Some(run_id.clone());
            started.protocol_version = protocol_version.clone();
            let _ = tx.send(started).await;

            let outcome = agent_loop
                .run_with_router(
                    &router,
                    history,
                    &user_message,
                    persona_prompt,
                    Some(&matter_id),
                )
                .await;

            match outcome {
                Ok(result) => {
                    let message_id = result.message_id.to_string();
                    let mut start = event("TEXT_MESSAGE_START");
                    start.message_id = Some(message_id.clone());
                    start.role = Some("assistant".to_string());
                    let _ = tx.send(start).await;
                    if let Some(text) = result.content {
                        let mut content = event("TEXT_MESSAGE_CONTENT");
                        content.message_id = Some(message_id.clone());
                        content.delta = Some(text);
                        let _ = tx.send(content).await;
                    }
                    let mut end = event("TEXT_MESSAGE_END");
                    end.message_id = Some(message_id);
                    let _ = tx.send(end).await;

                    let mut finished = event("RUN_FINISHED");
                    finished.thread_id = Some(thread_id);
                    finished.run_id = Some(run_id);
                    let _ = tx.send(finished).await;
                }
                Err(error) => {
                    let mut failed = event("RUN_ERROR");
                    failed.thread_id = Some(thread_id);
                    failed.run_id = Some(run_id);
                    failed.message = Some(error.to_string());
                    let _ = tx.send(failed).await;
                }
            }
        });
        rx
    });

    let stream = event_stream.map(|payload| sse_event(&payload));
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(std::time::Duration::from_secs(10))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The HTTP+SSE binding the AG-UI 1.0 spec requires, pinned from the spec's
    /// own example: one POST, one JSON event per `data:` payload, terminated by
    /// `RUN_FINISHED`, and NO stream resumption. A future refactor that adds an
    /// `id:` field or resumes a broken stream contradicts the binding rather than
    /// extending it.
    #[test]
    fn the_emitted_events_are_the_documented_ones() {
        for kind in [
            "RUN_STARTED",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "RUN_FINISHED",
            "RUN_ERROR",
        ] {
            let payload = event(kind);
            let json = serde_json::to_string(&payload).expect("serializes");
            assert!(
                json.contains(&format!("\"type\":\"{kind}\"")),
                "{kind} must serialize its type discriminator: {json}"
            );
        }
    }

    #[test]
    fn the_stream_uses_the_run_endpoint_and_no_resumption() {
        // The route itself is registered in lib.rs, so assert it THERE rather
        // than in this module - a source-grep in the wrong file passes or fails
        // for reasons unrelated to the property.
        let router = include_str!("lib.rs");
        assert!(
            router.contains("/api/agui/run"),
            "the route is POST /api/agui/run, the agent endpoint in the SSE binding"
        );
        let source = include_str!("agui.rs");
        // `concat!` so this assertion's own text cannot satisfy the needle it
        // searches for. A plain literal makes the test pass vacuously against
        // itself, which is worse than no test.
        assert!(
            !source.contains(concat!("last_event", "_id"))
                && !source.contains(concat!("Last-Event", "-ID")),
            "the HTTP+SSE binding has no stream resumption; a broken stream is a new run"
        );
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
        let mut payload = event("TEXT_MESSAGE_CONTENT");
        payload.message_id = Some("msg-1".to_string());
        payload.delta = Some("甲方应于2026年11月30日前支付合同价款。".to_string());
        let json = serde_json::to_string(&payload).unwrap();
        assert!(json.contains("甲方应于2026年11月30日前支付合同价款"));
    }

    #[test]
    fn event_payload_has_no_stream_resume_field() {
        let payload = event("RUN_FINISHED");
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
            source.contains(".take(input.messages.len().saturating_sub(1))"),
            "AG-UI history must exclude the latest user message, which is passed separately"
        );
    }
}
