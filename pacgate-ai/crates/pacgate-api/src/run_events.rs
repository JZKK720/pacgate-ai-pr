use std::sync::Arc;

use async_trait::async_trait;
use pacgate_agent::{AgentEventEnvelope, AgentEventKind, AgentEventSink};
use pacgate_core::{PacgateError, Result};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::{
    run_store::RunStore,
    run_types::{RunEventDraft as StoreRunEventDraft, RunEventRedaction, RunEventSource},
};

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
                payload.insert("arguments_redacted".to_string(), json!(true));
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
                payload.insert("result".to_string(), json!({ "ok": !is_error }));
                payload.insert("resultDigest".to_string(), json!(result_digest));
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

#[derive(Clone)]
pub struct RunEventSink {
    pub run_id: Uuid,
    pub store: Arc<RunStore>,
}

#[async_trait]
impl AgentEventSink for RunEventSink {
    async fn append(&self, event: AgentEventEnvelope) -> Result<()> {
        let drafts = RunEventDraft::from_agent_event(self.run_id, &event)?;
        let scope = self
            .store
            .event_scope(self.run_id)
            .await
            .map_err(|_| durable_sink_error())?;

        if scope.matter_id != event.matter_id {
            return Err(PacgateError::ValidationError(
                "durable event matter does not match the bound run".to_string(),
            ));
        }

        for draft in drafts {
            self.store
                .append(StoreRunEventDraft {
                    run_id: draft.run_id,
                    scope: scope.clone(),
                    kind: draft.kind,
                    payload: draft.payload,
                    engine_event_id: draft.engine_event_id,
                    operation_id: draft.operation_id,
                    event_source: draft.event_source,
                    redaction_class: draft.redaction_class,
                })
                .await
                .map_err(|_| durable_sink_error())?;
        }

        Ok(())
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
    let argument_digest = required_field(event.argument_digest.as_deref(), "argument digest")?;
    let mut payload = common_payload(run_id, event);
    payload.insert("toolCallId".to_string(), json!(tool_call_id));
    payload.insert("toolCallName".to_string(), json!(tool_name));
    payload.insert("operationId".to_string(), json!(operation_id));
    payload.insert("argumentDigest".to_string(), json!(argument_digest));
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

#[cfg(test)]
mod event_sink_tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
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
            AgentEventKind::ToolArgs {
                arguments: serde_json::json!({
                    "document_id": "not replayable",
                    "replace": "not replayable either"
                }),
            },
            AgentEventKind::ToolStart,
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
        assert!(drafts
            .iter()
            .all(|draft| draft.payload["toolCallName"] == "edit_document"));
        assert!(drafts
            .iter()
            .all(|draft| draft.payload["operationId"] == "operation-7"));
        assert!(drafts
            .iter()
            .all(|draft| draft.payload["stepName"] == "round-2"));
        assert!(drafts
            .iter()
            .all(|draft| draft.payload["argumentDigest"] == "argument-digest-7"));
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
        assert_eq!(drafts[0].payload["arguments_redacted"], true);
        assert_eq!(drafts[0].payload["argumentDigest"], "argument-digest-7");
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

    struct RejectToolStartSink;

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
                &RejectToolStartSink,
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
    }
}
