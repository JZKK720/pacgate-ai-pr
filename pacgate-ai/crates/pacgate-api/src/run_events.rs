use std::sync::Arc;

use async_trait::async_trait;
use pacgate_agent::{
    is_mutating_tool, AgentEventEnvelope, AgentEventKind, AgentEventSink, ToolDispatchContext,
    ToolDispatcher,
};
use pacgate_core::{PacgateError, Result, ToolResult};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::{
    run_store::{OwnedDispatchCompletion, RunStore},
    run_types::{
        RunActor, RunEventDraft as StoreRunEventDraft, RunEventRedaction,
        RunEventSource, RunScope,
    },
    runs::ValidatedOpenUrl,
};

pub(crate) const CLIENT_ACTION_ENGINE_EVENT_PREFIX: &str = "client:action:";

#[derive(Clone, Debug, PartialEq)]
pub struct RunEventDraft {
    pub run_id: Uuid,
    pub kind: String,
    pub payload: Value,
    pub engine_event_id: Option<String>,
    pub operation_id: Option<String>,
    pub event_source: RunEventSource,
    pub redaction_class: RunEventRedaction,
}

impl RunEventDraft {
    pub fn from_agent_event(run_id: Uuid, event: &AgentEventEnvelope) -> Result<Vec<Self>> {
        let drafts = match &event.kind {
            AgentEventKind::RoundStart { round } => {
                let mut payload = common_payload(run_id, event);
                payload.insert("round".to_string(), json!(round));
                vec![Self::new(
                    run_id,
                    "STEP_STARTED",
                    Value::Object(payload),
                    Some(event.engine_event_id.clone()),
                    None,
                )]
            }
            AgentEventKind::ToolArgs { .. } => {
                let mut payload = tool_payload(run_id, event)?;
                let argument_digest =
                    required_field(event.argument_digest.as_deref(), "argument digest")?;
                payload.insert(
                    "delta".to_string(),
                    json!(serde_json::to_string(&json!({
                        "argumentDigest": argument_digest,
                        "argumentsRedacted": true
                    }))?),
                );
                vec![Self::new(
                    run_id,
                    "TOOL_CALL_ARGS",
                    Value::Object(payload),
                    Some(event.engine_event_id.clone()),
                    event.operation_id.clone(),
                )]
            }
            AgentEventKind::ToolStart => {
                let payload = tool_payload(run_id, event)?;
                vec![Self::new(
                    run_id,
                    "TOOL_CALL_START",
                    Value::Object(payload),
                    Some(event.engine_event_id.clone()),
                    event.operation_id.clone(),
                )]
            }
            AgentEventKind::ToolEnd { is_error } => {
                let result_digest =
                    required_field(event.result_digest.as_deref(), "result digest")?;
                let mut payload = tool_payload(run_id, event)?;
                payload.insert(
                    "result".to_string(),
                    json!({
                        "ok": !is_error,
                        "resultDigest": result_digest
                    }),
                );
                vec![Self::new(
                    run_id,
                    "TOOL_CALL_END",
                    Value::Object(payload),
                    Some(event.engine_event_id.clone()),
                    event.operation_id.clone(),
                )]
            }
            AgentEventKind::RoundEnd {
                tool_call_count,
                had_error,
            } => {
                let mut payload = common_payload(run_id, event);
                payload.insert("toolCallCount".to_string(), json!(tool_call_count));
                payload.insert("hadError".to_string(), json!(had_error));
                vec![Self::new(
                    run_id,
                    "STEP_FINISHED",
                    Value::Object(payload),
                    Some(event.engine_event_id.clone()),
                    None,
                )]
            }
            AgentEventKind::Final { result } => {
                let message_id = result.message_id.to_string();
                let mut start = common_payload(run_id, event);
                start.insert("messageId".to_string(), json!(message_id));
                start.insert("role".to_string(), json!("assistant"));

                let mut drafts = vec![Self::new(
                    run_id,
                    "TEXT_MESSAGE_START",
                    Value::Object(start),
                    Some(format!("{}:text:start", event.engine_event_id)),
                    None,
                )];

                if let Some(text) = &result.content {
                    let mut content = common_payload(run_id, event);
                    content.insert("messageId".to_string(), json!(message_id));
                    content.insert("delta".to_string(), json!(text));
                    drafts.push(Self::new(
                        run_id,
                        "TEXT_MESSAGE_CONTENT",
                        Value::Object(content),
                        Some(format!("{}:text:content", event.engine_event_id)),
                        None,
                    ));
                }

                let mut end = common_payload(run_id, event);
                end.insert("messageId".to_string(), json!(message_id));
                drafts.push(Self::new(
                    run_id,
                    "TEXT_MESSAGE_END",
                    Value::Object(end),
                    Some(format!("{}:text:end", event.engine_event_id)),
                    None,
                ));
                drafts
            }
        };

        Ok(drafts)
    }

    fn new(
        run_id: Uuid,
        kind: &str,
        payload: Value,
        engine_event_id: Option<String>,
        operation_id: Option<String>,
    ) -> Self {
        Self {
            run_id,
            kind: kind.to_string(),
            payload,
            engine_event_id,
            operation_id,
            event_source: RunEventSource::Engine,
            redaction_class: RunEventRedaction::Safe,
        }
    }
}

pub(crate) fn open_url_action_draft(
    run_id: Uuid,
    scope: RunScope,
    actor: &RunActor,
    action_id: &str,
    action_type: &str,
    validated: &ValidatedOpenUrl,
) -> StoreRunEventDraft {
    StoreRunEventDraft {
        run_id,
        scope,
        kind: "CUSTOM".to_string(),
        payload: json!({
            "name": "openui_action",
            "actionId": action_id,
            "actor": actor.subject,
            "actionType": action_type,
            "origin": validated.origin,
            "path": validated.path,
            "urlDigest": validated.url_digest,
        }),
        engine_event_id: Some(client_action_engine_event_id(action_id)),
        operation_id: None,
        event_source: RunEventSource::Client,
        redaction_class: RunEventRedaction::Safe,
    }
}

/// Build the audited client-side OpenUI action event for a conversational
/// card click. `body_sha256` is the digest of the sanitized prompt the caller
/// will dispatch as a continuation, so the audit row proves what was sent
/// without storing the prompt text itself (prompts can carry matter facts).
pub(crate) fn openui_action_draft(
    run_id: Uuid,
    scope: RunScope,
    actor: &RunActor,
    action_id: &str,
    action_type: &str,
    label: &str,
    body_sha256: &str,
    thread_id: &str,
    continuation_action_id: &str,
) -> StoreRunEventDraft {
    StoreRunEventDraft {
        run_id,
        scope,
        kind: "CUSTOM".to_string(),
        payload: json!({
            "name": "openui_action",
            "actionId": action_id,
            "actor": actor.subject,
            "actionType": action_type,
            "label": label,
            "threadId": thread_id,
            "bodySha256": body_sha256,
            "continuationActionId": continuation_action_id,
        }),
        engine_event_id: Some(client_action_engine_event_id(action_id)),
        operation_id: None,
        event_source: RunEventSource::Client,
        redaction_class: RunEventRedaction::Safe,
    }
}

pub(crate) fn client_action_engine_event_id(action_id: &str) -> String {
    format!("{CLIENT_ACTION_ENGINE_EVENT_PREFIX}{action_id}")
}

#[derive(Clone)]
pub struct RunEventSink {
    pub run_id: Uuid,
    pub store: Arc<RunStore>,
    lease_owner: Option<String>,
}

impl RunEventSink {
    pub fn new(run_id: Uuid, store: Arc<RunStore>) -> Self {
        Self {
            run_id,
            store,
            lease_owner: None,
        }
    }

    pub fn owned(run_id: Uuid, store: Arc<RunStore>, lease_owner: impl Into<String>) -> Self {
        Self {
            run_id,
            store,
            lease_owner: Some(lease_owner.into()),
        }
    }
}

#[async_trait]
impl AgentEventSink for RunEventSink {
    async fn append(&self, event: AgentEventEnvelope) -> Result<()> {
        self.append_many(vec![event]).await
    }

    async fn append_many(&self, events: Vec<AgentEventEnvelope>) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }

        let drafts = self.map_events(events).await?;

        let append = if let Some(lease_owner) = self.lease_owner.as_deref() {
            self.store.append_batch_owned(drafts, lease_owner).await
        } else {
            self.store.append_batch(drafts).await
        };
        append.map_err(durable_sink_store_error)?;

        Ok(())
    }

    async fn dispatch_tool(
        &self,
        dispatcher: &ToolDispatcher,
        call: &pacgate_core::ToolCall,
        context: &ToolDispatchContext,
        dispatch_events: Vec<AgentEventEnvelope>,
        completion_event: AgentEventEnvelope,
    ) -> Result<pacgate_core::ToolResult> {
        if !is_mutating_tool(&call.tool_name) || self.lease_owner.is_none() {
            self.append_many(dispatch_events).await?;
            let result = dispatcher.dispatch_in_run(call, context).await;
            self.append(completion_event.complete_tool_result(&result))
                .await?;
            return Ok(result);
        }

        let scope = self
            .store
            .event_scope(self.run_id)
            .await
            .map_err(|_| durable_sink_error())?;
        let drafts = Self::map_events_in_scope(self.run_id, dispatch_events, &scope)?;
        let completion_scope = scope.clone();
        self.store
            .append_batch_dispatch_and_complete_owned(
                drafts,
                self.lease_owner
                    .as_deref()
                    .expect("owned dispatch checked lease_owner above"),
                || dispatcher.dispatch_in_run(call, context),
                |result| {
                    dispatch_completion(
                        self.run_id,
                        &completion_scope,
                        call,
                        context,
                        completion_event,
                        result,
                    )
                    .map_err(|_| {
                        crate::RunStoreError::InvalidData(
                            "mutating tool completion could not be mapped safely".into(),
                        )
                    })
                },
            )
            .await
            .map_err(durable_sink_store_error)
    }
}

impl RunEventSink {
    async fn map_events(&self, events: Vec<AgentEventEnvelope>) -> Result<Vec<StoreRunEventDraft>> {
        let scope = self
            .store
            .event_scope(self.run_id)
            .await
            .map_err(|_| durable_sink_error())?;
        Self::map_events_in_scope(self.run_id, events, &scope)
    }

    fn map_events_in_scope(
        run_id: Uuid,
        events: Vec<AgentEventEnvelope>,
        scope: &RunScope,
    ) -> Result<Vec<StoreRunEventDraft>> {
        let mut drafts = Vec::new();
        for event in events {
            if scope.matter_id != event.matter_id {
                return Err(PacgateError::ValidationError(
                    "durable event matter does not match the bound run".to_string(),
                ));
            }
            drafts.extend(
                RunEventDraft::from_agent_event(run_id, &event)?
                    .into_iter()
                    .map(|draft| StoreRunEventDraft {
                        run_id: draft.run_id,
                        scope: scope.clone(),
                        kind: draft.kind,
                        payload: draft.payload,
                        engine_event_id: draft.engine_event_id,
                        operation_id: draft.operation_id,
                        event_source: draft.event_source,
                        redaction_class: draft.redaction_class,
                    }),
            );
        }
        Ok(drafts)
    }
}

fn dispatch_completion(
    run_id: Uuid,
    scope: &RunScope,
    call: &pacgate_core::ToolCall,
    context: &ToolDispatchContext,
    completion_event: AgentEventEnvelope,
    result: &ToolResult,
) -> Result<OwnedDispatchCompletion> {
    let mut events = RunEventSink::map_events_in_scope(
        run_id,
        vec![completion_event.complete_tool_result(result)],
        scope,
    )?;
    if result.is_error {
        return Ok(OwnedDispatchCompletion {
            events,
            artifacts: Vec::new(),
        });
    }

    for candidate in artifact_candidates(&call.tool_name, &result.content)? {
        let source_ref_id = format!(
            "{}:{}:{}",
            context.operation_id, candidate.purpose, candidate.document_id
        );
        let mut lineage = serde_json::json!({
            "engine": "pacgate",
            "toolCallId": call.id,
            "toolCallName": call.tool_name,
            "operationId": context.operation_id
        });
        if let Some(version) = candidate.version {
            lineage["version"] = json!(version);
        }
        if let Some(source_document_id) = call
            .arguments
            .get("document_id")
            .and_then(Value::as_str)
            .and_then(|value| Uuid::parse_str(value).ok())
        {
            lineage["sourceDocumentId"] = json!(source_document_id);
        }

        let artifact_value = json!({
            "sourceRefId": source_ref_id.clone(),
            "documentId": candidate.document_id,
            "purpose": candidate.purpose,
            "state": "completed",
            "lineage": lineage
        });
        let payload = json!({
            "name": "artifact",
            "runId": run_id,
            "matterId": scope.matter_id,
            "value": artifact_value,
        });
        events.push(StoreRunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "CUSTOM".to_string(),
            payload,
            engine_event_id: Some(format!("{run_id}:artifact:{source_ref_id}")),
            operation_id: Some(context.operation_id.clone()),
            event_source: RunEventSource::Engine,
            redaction_class: RunEventRedaction::Safe,
        });

    }

    Ok(OwnedDispatchCompletion {
        events,
        artifacts: Vec::new(),
    })
}

struct ArtifactCandidate {
    document_id: Uuid,
    purpose: String,
    version: Option<u64>,
}

fn artifact_candidates(tool_name: &str, content: &Value) -> Result<Vec<ArtifactCandidate>> {
    match tool_name {
        "generate_docx" | "edit_document" => {
            let document_id = content
                .get("document_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    PacgateError::ValidationError(format!(
                        "successful {tool_name} result is missing document_id"
                    ))
                })?;
            let document_id = Uuid::parse_str(document_id).map_err(|error| {
                PacgateError::ValidationError(format!(
                    "successful {tool_name} result has invalid document_id: {error}"
                ))
            })?;
            let version = content
                .get(if tool_name == "generate_docx" {
                    "version"
                } else {
                    "new_version"
                })
                .and_then(Value::as_u64);
            Ok(vec![ArtifactCandidate {
                document_id,
                purpose: if tool_name == "generate_docx" {
                    "generated".to_string()
                } else {
                    "edited".to_string()
                },
                version,
            }])
        }
        "replicate_document" => {
            let copies = content
                .get("copies")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    PacgateError::ValidationError(
                        "successful replicate_document result is missing copies".to_string(),
                    )
                })?;
            copies
                .iter()
                .enumerate()
                .map(|(index, copy)| {
                    let raw_id = copy.get("id").and_then(Value::as_str).ok_or_else(|| {
                        PacgateError::ValidationError(format!(
                            "replicated copy {index} is missing document id"
                        ))
                    })?;
                    Ok(ArtifactCandidate {
                        document_id: Uuid::parse_str(raw_id).map_err(|error| {
                            PacgateError::ValidationError(format!(
                                "replicated copy {index} has invalid document id: {error}"
                            ))
                        })?,
                        purpose: "replicated".to_string(),
                        version: copy.get("version").and_then(Value::as_u64),
                    })
                })
                .collect()
        }
        _ => Ok(Vec::new()),
    }
}

fn common_payload(run_id: Uuid, event: &AgentEventEnvelope) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert("runId".to_string(), json!(run_id));
    payload.insert("matterId".to_string(), json!(event.matter_id));
    payload.insert("stepName".to_string(), json!(event.round_id));
    payload
}

fn tool_payload(run_id: Uuid, event: &AgentEventEnvelope) -> Result<Map<String, Value>> {
    let tool_call_id = required_field(event.tool_call_id.as_deref(), "tool call ID")?;
    let tool_name = required_field(event.tool_name.as_deref(), "tool name")?;
    let operation_id = required_field(event.operation_id.as_deref(), "operation ID")?;
    let mut payload = common_payload(run_id, event);
    payload.insert("toolCallId".to_string(), json!(tool_call_id));
    payload.insert("toolCallName".to_string(), json!(tool_name));
    payload.insert("operationId".to_string(), json!(operation_id));
    Ok(payload)
}

fn required_field<'a>(value: Option<&'a str>, label: &str) -> Result<&'a str> {
    match value.filter(|value| !value.is_empty()) {
        Some(value) => Ok(value),
        None => Err(PacgateError::ValidationError(format!(
            "durable tool event is missing {label}"
        ))),
    }
}

fn durable_sink_error() -> PacgateError {
    PacgateError::StorageError("failed to persist required durable run event".to_string())
}

fn durable_sink_store_error(error: crate::RunStoreError) -> PacgateError {
    tracing::error!(error = %error, "durable event sink rejected write");
    match error {
        crate::RunStoreError::LeaseLost => PacgateError::StorageError(
            "durable event append rejected because the run lease was lost".to_string(),
        ),
        crate::RunStoreError::CancellationRequested => PacgateError::StorageError(
            "durable event append rejected because cancellation was requested".to_string(),
        ),
        crate::RunStoreError::Inactive(status) => PacgateError::StorageError(format!(
            "durable event append rejected because run status is {status}"
        )),
        other => {
            tracing::error!(error = %other, "durable event sink failure");
            durable_sink_error()
        }
    }
}

#[cfg(test)]
mod event_sink_tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        },
    };

    use async_trait::async_trait;
    use pacgate_agent::{
        AgentEventEnvelope, AgentEventKind, AgentEventSink, AgentLoop, AgentRunContext,
        AgentTurnResult, RunCancellation, ToolDispatcher,
    };
    use pacgate_core::{
        AgentMessage, Document, DocumentId, FindResult, KbChunk, LlmProvider, LlmTier, MatterId,
        MessageId, ModelConfig, PacgateError, Result,
    };
    use pacgate_llm::LlmRouter;
    use uuid::Uuid;

    use super::{RunEventDraft, RunEventRedaction, RunEventSource};

    const MATTER_ID: &str = "bfb3f4fd-7ee6-4c7e-9ea2-11a4b0c1d1aa";

    fn tool_envelope(kind: AgentEventKind) -> AgentEventEnvelope {
        let engine_event_id = match &kind {
            AgentEventKind::ToolArgs { .. } => "run-1:call-7".to_string(),
            AgentEventKind::ToolStart => "run-1:call-7:start".to_string(),
            AgentEventKind::ToolEnd { .. } => "run-1:call-7:end".to_string(),
            _ => unreachable!("test helper accepts tool events only"),
        };
        AgentEventEnvelope {
            engine_event_id,
            matter_id: MatterId(Uuid::parse_str(MATTER_ID).unwrap()),
            round_id: "round-2".to_string(),
            tool_call_id: Some("call-7".to_string()),
            tool_name: Some("edit_document".to_string()),
            operation_id: Some("operation-7".to_string()),
            argument_digest: Some("argument-digest-7".to_string()),
            result_digest: matches!(kind, AgentEventKind::ToolEnd { .. })
                .then(|| "result-digest-7".to_string()),
            kind,
        }
    }

    #[test]
    fn tool_events_share_stable_id() {
        let run_id = Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap();
        let drafts = [
            AgentEventKind::ToolStart,
            AgentEventKind::ToolArgs {
                arguments: serde_json::json!({
                    "document_id": "not replayable",
                    "replace": "not replayable either"
                }),
            },
            AgentEventKind::ToolEnd { is_error: false },
        ]
        .into_iter()
        .flat_map(|kind| {
            RunEventDraft::from_agent_event(run_id, &tool_envelope(kind))
                .expect("tool event should map")
        })
        .collect::<Vec<_>>();

        assert_eq!(
            drafts
                .iter()
                .map(|draft| draft.payload["toolCallId"].as_str())
                .collect::<Vec<_>>(),
            vec![Some("call-7"), Some("call-7"), Some("call-7")]
        );
        assert_eq!(
            drafts
                .iter()
                .map(|draft| draft.kind.as_str())
                .collect::<Vec<_>>(),
            ["TOOL_CALL_START", "TOOL_CALL_ARGS", "TOOL_CALL_END"]
        );
        assert!(drafts
            .iter()
            .all(|draft| draft.payload["toolCallName"] == "edit_document"));
        assert!(drafts
            .iter()
            .all(|draft| draft.payload["operationId"] == "operation-7"));
        assert!(drafts
            .iter()
            .all(|draft| draft.payload["stepName"] == "round-2"));
        let args_delta = drafts[1].payload["delta"]
            .as_str()
            .expect("TOOL_CALL_ARGS delta must be a JSON string");
        let args_payload: serde_json::Value =
            serde_json::from_str(args_delta).expect("valid redacted argument JSON");
        assert_eq!(
            args_payload,
            serde_json::json!({
                "argumentDigest": "argument-digest-7",
                "argumentsRedacted": true
            })
        );
        assert_eq!(
            drafts[2].payload["result"],
            serde_json::json!({
                "ok": true,
                "resultDigest": "result-digest-7"
            })
        );
        assert!(drafts[2].payload.get("resultDigest").is_none());
        assert!(drafts
            .iter()
            .all(|draft| draft.event_source == RunEventSource::Engine));
        assert!(drafts
            .iter()
            .all(|draft| draft.redaction_class == RunEventRedaction::Safe));
        assert_ne!(
            drafts[0].engine_event_id, drafts[1].engine_event_id,
            "multiple persisted rows from one logical tool call need distinct retry IDs"
        );
        assert_ne!(drafts[1].engine_event_id, drafts[2].engine_event_id);
    }

    #[test]
    fn internal_payload_never_becomes_replayable() {
        let run_id = Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap();
        let secret = "PRIVATE TOOL ARGUMENT BODY";
        let event = tool_envelope(AgentEventKind::ToolArgs {
            arguments: serde_json::json!({
                "authorization": format!("Bearer {secret}"),
                "body": secret
            }),
        });

        let drafts = RunEventDraft::from_agent_event(run_id, &event).expect("tool args should map");
        let serialized = serde_json::to_string(
            &drafts
                .iter()
                .map(|draft| &draft.payload)
                .collect::<Vec<_>>(),
        )
        .unwrap();

        assert_eq!(drafts.len(), 1);
        assert!(!serialized.contains(secret));
        assert_eq!(drafts[0].kind, "TOOL_CALL_ARGS");
        let delta = drafts[0].payload["delta"]
            .as_str()
            .expect("TOOL_CALL_ARGS delta must be a JSON string");
        let delta: serde_json::Value =
            serde_json::from_str(delta).expect("valid replay-safe argument delta");
        assert_eq!(
            delta,
            serde_json::json!({
                "argumentDigest": "argument-digest-7",
                "argumentsRedacted": true
            })
        );
        assert_eq!(
            delta.as_object().expect("argument delta object").len(),
            2,
            "the ARGS delta contains only classified digest/redaction fields"
        );
        assert!(
            drafts
                .iter()
                .all(|draft| draft.redaction_class != RunEventRedaction::Internal),
            "internal provider payload is omitted, not journaled as replayable content"
        );
    }

    #[test]
    fn final_event_sink_persists_message_before_terminal_boundary() {
        let run_id = Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap();
        let event = AgentEventEnvelope {
            engine_event_id: format!("{run_id}:final"),
            matter_id: MatterId(Uuid::parse_str(MATTER_ID).unwrap()),
            round_id: "round-2".to_string(),
            tool_call_id: None,
            tool_name: None,
            operation_id: None,
            argument_digest: None,
            result_digest: None,
            kind: AgentEventKind::Final {
                result: AgentTurnResult {
                    message_id: MessageId::new(),
                    content: Some("public final answer".to_string()),
                    citations: Vec::new(),
                    tool_calls_made: vec!["edit_document".to_string()],
                    tool_calls_failed: Vec::new(),
                    tool_calls_resolved: Vec::new(),
                    max_rounds_reached: false,
                },
            },
        };

        let drafts =
            RunEventDraft::from_agent_event(run_id, &event).expect("final event should map");

        assert_eq!(
            drafts
                .iter()
                .map(|draft| draft.kind.as_str())
                .collect::<Vec<_>>(),
            [
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END"
            ]
        );
        assert_eq!(
            drafts[1].payload["delta"].as_str(),
            Some("public final answer")
        );
        let replay_payloads = drafts
            .iter()
            .map(|draft| &draft.payload)
            .collect::<Vec<_>>();
        assert!(
            !serde_json::to_string(&replay_payloads)
                .unwrap()
                .contains("edit_document"),
            "only explicit final text is replayable, not the internal turn result metadata"
        );
        assert!(drafts
            .iter()
            .all(|draft| draft.payload["runId"] == run_id.to_string()));
        assert!(drafts
            .iter()
            .all(|draft| draft.redaction_class == RunEventRedaction::Safe));
        assert!(
            drafts
                .iter()
                .all(|draft| draft.kind != "RUN_FINISHED" && draft.kind != "RUN_ERROR"),
            "terminal lifecycle belongs to the worker boundary after content append"
        );
    }

    struct CountingStore {
        dispatches: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl pacgate_core::DocumentStore for CountingStore {
        async fn read(&self, _: &DocumentId) -> Result<String> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Ok(String::new())
        }

        async fn read_version(&self, _: &DocumentId, _: u32) -> Result<String> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Ok(String::new())
        }

        async fn list_for_matter(&self, _: &MatterId) -> Result<Vec<Document>> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }

        async fn find_in(&self, _: &DocumentId, _: &str) -> Result<Vec<FindResult>> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }

        async fn create_from_structure(
            &self,
            _: &MatterId,
            _: &str,
            _: &serde_json::Value,
        ) -> Result<Document> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Err(PacgateError::StorageError("unreachable in test".into()))
        }

        async fn apply_edit(
            &self,
            _: &DocumentId,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<Document> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Err(PacgateError::StorageError("unreachable in test".into()))
        }

        async fn replicate(&self, _: &DocumentId, _: u32) -> Result<Vec<Document>> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
    }

    #[async_trait]
    impl pacgate_core::WorkflowStore for CountingStore {
        async fn get_prompt(&self, _: &str) -> Result<String> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Ok(String::new())
        }
    }

    #[async_trait]
    impl pacgate_core::KbStore for CountingStore {
        async fn sanitised_text(&self, _: &DocumentId) -> Result<Option<String>> {
            Ok(Some(String::new()))
        }

        async fn search(&self, _: &MatterId, _: &str, _: u32) -> Result<Vec<KbChunk>> {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
    }

    struct RejectToolStartSink {
        batches: Arc<Mutex<Vec<Vec<&'static str>>>>,
    }

    #[async_trait]
    impl AgentEventSink for RejectToolStartSink {
        async fn append(&self, event: AgentEventEnvelope) -> Result<()> {
            if matches!(event.kind, AgentEventKind::ToolStart) {
                return Err(PacgateError::StorageError(
                    "durable TOOL_CALL_START append failed".into(),
                ));
            }
            Ok(())
        }

        async fn append_many(&self, events: Vec<AgentEventEnvelope>) -> Result<()> {
            let labels = events
                .iter()
                .map(|event| match event.kind {
                    AgentEventKind::ToolStart => "tool_start",
                    AgentEventKind::ToolArgs { .. } => "tool_args",
                    _ => "other",
                })
                .collect();
            self.batches.lock().unwrap().push(labels);
            Err(PacgateError::StorageError(
                "durable TOOL_CALL_START batch append failed".into(),
            ))
        }
    }

    struct ActiveRun;

    #[async_trait]
    impl RunCancellation for ActiveRun {
        async fn stop_requested(&self) -> Result<bool> {
            Ok(false)
        }
    }

    fn spawn_single_tool_calling_server() -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0u8; 65536];
            let _ = stream.read(&mut request);
            let body = format!(
                r#"{{"choices":[{{"message":{{"role":"assistant","content":null,"tool_calls":[{{"id":"call-1","type":"function","function":{{"name":"list_documents","arguments":"{{\"matter_id\":\"{MATTER_ID}\"}}"}}}}]}}}}]}}"#
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    fn test_router(base_url: &str) -> LlmRouter {
        let model = |tier| ModelConfig {
            tier,
            provider: LlmProvider::Ollama {
                base_url: base_url.to_string(),
            },
            model_name: "event-sink-test".to_string(),
            max_tokens: 128,
            temperature: 0.1,
        };
        LlmRouter::new(
            vec![
                model(LlmTier::Main),
                model(LlmTier::Mid),
                model(LlmTier::Low),
            ],
            std::collections::HashMap::new(),
        )
    }

    #[tokio::test]
    async fn append_failure_stops_before_tool_dispatch() {
        let dispatches = Arc::new(AtomicUsize::new(0));
        let batches = Arc::new(Mutex::new(Vec::new()));
        let store = Arc::new(CountingStore {
            dispatches: dispatches.clone(),
        });
        let dispatcher = Arc::new(ToolDispatcher::new(store.clone(), store.clone(), store));
        let (base_url, server) = spawn_single_tool_calling_server();
        let router = Arc::new(test_router(&base_url));
        let agent = AgentLoop::new(router.clone(), dispatcher);
        let context = AgentRunContext {
            run_id: Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap(),
            matter_id: MatterId(Uuid::parse_str(MATTER_ID).unwrap()),
        };

        let result = agent
            .run_with_router_and_control(
                &router,
                Vec::<AgentMessage>::new(),
                "list the matter documents",
                None,
                &context,
                &RejectToolStartSink {
                    batches: batches.clone(),
                },
                &ActiveRun,
            )
            .await;
        server.join().unwrap();

        assert!(result.is_err(), "the durable append error must propagate");
        assert_eq!(
            dispatches.load(Ordering::SeqCst),
            0,
            "tool dispatch must not occur after TOOL_CALL_START persistence fails"
        );
        assert_eq!(
            *batches.lock().unwrap(),
            vec![vec!["tool_start", "tool_args"]],
            "each call must persist START then ARGS as one pre-dispatch batch"
        );
    }
}
