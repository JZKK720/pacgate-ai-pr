use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use pacgate_agent::{
    is_mutating_tool, AgentEventSink, AgentLoop, AgentRunContext, AgentTurnResult, RunCancellation,
};
use pacgate_core::{AgentMessage, MessageId, PacgateError};
use pacgate_llm::LlmRouter;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    run_store::RunStore,
    run_types::{RunEventDraft, RunEventRedaction, RunEventSource, RunRecord, RunScope, RunStatus},
    state::AppState,
    RunEventSink,
};

pub const DEFAULT_RUN_WORKER_POLL_MS: u64 = 250;
pub const DEFAULT_RUN_WORKER_LEASE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct PacgateRunInput {
    pub history: Vec<AgentMessage>,
    pub user_message: String,
    pub persona_prompt: Option<String>,
}

impl PacgateRunInput {
    pub fn from_json(value: Value) -> pacgate_core::Result<Self> {
        if let Some(prompt) = value.as_str() {
            return from_prompt(Vec::new(), prompt, None);
        }

        let raw: RawPacgateRunInput = serde_json::from_value(value)?;
        let mut history = raw
            .history
            .into_iter()
            .map(PacgateInputMessage::into_agent_message)
            .collect::<pacgate_core::Result<Vec<_>>>()?;
        let messages = raw
            .messages
            .into_iter()
            .map(PacgateInputMessage::into_agent_message)
            .collect::<pacgate_core::Result<Vec<_>>>()?;

        let prompt = raw
            .prompt
            .or(raw.user_message)
            .or_else(|| {
                raw.action_payload
                    .as_ref()
                    .and_then(action_payload_prompt)
                    .map(str::to_string)
            })
            .or(raw.message);

        if let Some(prompt) = prompt {
            history.extend(messages);
            return from_prompt(history, &prompt, raw.persona_prompt);
        }

        let mut all_messages = messages;
        let Some(last_user) = all_messages
            .iter()
            .rposition(|message| matches!(message, AgentMessage::User { .. }))
        else {
            return Err(PacgateError::ValidationError(
                "durable Pacgate input requires a prompt or a user message".into(),
            ));
        };
        let current = all_messages.remove(last_user);
        let AgentMessage::User { content, .. } = current else {
            unreachable!("the selected position contains a user message")
        };
        history.extend(all_messages);
        from_prompt(history, &content, raw.persona_prompt)
    }
}

fn from_prompt(
    history: Vec<AgentMessage>,
    prompt: &str,
    persona_prompt: Option<String>,
) -> pacgate_core::Result<PacgateRunInput> {
    let user_message = prompt.trim();
    if user_message.is_empty() {
        return Err(PacgateError::ValidationError(
            "durable Pacgate user message must not be empty".into(),
        ));
    }
    Ok(PacgateRunInput {
        history,
        user_message: user_message.to_string(),
        persona_prompt: persona_prompt.and_then(|value| {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_string())
        }),
    })
}

fn action_payload_prompt(value: &Value) -> Option<&str> {
    let object = value.as_object()?;
    ["prompt", "userMessage", "message"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPacgateRunInput {
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default, alias = "user_message")]
    user_message: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    messages: Vec<PacgateInputMessage>,
    #[serde(default)]
    history: Vec<PacgateInputMessage>,
    #[serde(default, alias = "persona")]
    persona_prompt: Option<String>,
    #[serde(default)]
    action_payload: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PacgateInputMessage {
    role: String,
    #[serde(default)]
    content: Option<String>,
}

impl PacgateInputMessage {
    fn into_agent_message(self) -> pacgate_core::Result<AgentMessage> {
        let content = self.content.unwrap_or_default();
        match self.role.to_ascii_lowercase().as_str() {
            "system" => Ok(AgentMessage::System { content }),
            "user" => Ok(AgentMessage::User {
                id: MessageId::new(),
                content,
                attachments: Vec::new(),
            }),
            "assistant" => Ok(AgentMessage::Assistant {
                id: MessageId::new(),
                content: Some(content),
                tool_calls: Vec::new(),
            }),
            role => Err(PacgateError::ValidationError(format!(
                "durable Pacgate history contains unsupported role '{role}'"
            ))),
        }
    }
}

pub enum RunExecutionOutcome {
    Completed(AgentTurnResult),
    Failed(PacgateError),
    /// Test and adapter hook for simulating a process stop without a terminal write.
    Abandoned,
}

#[async_trait]
pub trait RunWorkerExecutor: Send + Sync {
    async fn execute(
        &self,
        router: &Arc<LlmRouter>,
        input: &PacgateRunInput,
        context: &AgentRunContext,
        sink: &dyn AgentEventSink,
        cancellation: &dyn RunCancellation,
    ) -> RunExecutionOutcome;
}

struct AgentLoopRunWorkerExecutor {
    agent_loop: Arc<AgentLoop>,
}

#[async_trait]
impl RunWorkerExecutor for AgentLoopRunWorkerExecutor {
    async fn execute(
        &self,
        router: &Arc<LlmRouter>,
        input: &PacgateRunInput,
        context: &AgentRunContext,
        sink: &dyn AgentEventSink,
        cancellation: &dyn RunCancellation,
    ) -> RunExecutionOutcome {
        match self
            .agent_loop
            .run_with_router_and_control(
                router,
                input.history.clone(),
                &input.user_message,
                input.persona_prompt.as_deref(),
                context,
                sink,
                cancellation,
            )
            .await
        {
            Ok(result) => RunExecutionOutcome::Completed(result),
            Err(error) => RunExecutionOutcome::Failed(error),
        }
    }
}

#[derive(Clone)]
pub struct RunStoreCancellation {
    store: Arc<RunStore>,
    run_id: Uuid,
    scope: RunScope,
    worker_id: String,
}

impl RunStoreCancellation {
    pub fn new(store: Arc<RunStore>, run: &RunRecord, worker_id: impl Into<String>) -> Self {
        Self {
            store,
            run_id: run.run_id,
            scope: run.scope(),
            worker_id: worker_id.into(),
        }
    }
}

#[async_trait]
impl RunCancellation for RunStoreCancellation {
    async fn stop_requested(&self) -> pacgate_core::Result<bool> {
        let run = self
            .store
            .get_scoped(self.run_id, &self.scope)
            .await
            .map_err(|error| {
                PacgateError::StorageError(format!(
                    "failed to poll durable run cancellation: {error}"
                ))
            })?;
        if run.lease_owner.as_deref() != Some(self.worker_id.as_str()) {
            return Err(PacgateError::StorageError(
                "durable run lease is no longer owned by this worker".into(),
            ));
        }
        Ok(run.status.is_cancellation_requested())
    }
}

#[derive(Clone)]
pub struct RunWorker {
    state: AppState,
    worker_id: String,
    lease_ttl: Duration,
    poll_interval: Duration,
    executor: Arc<dyn RunWorkerExecutor>,
}

impl RunWorker {
    pub fn new(state: AppState, worker_id: impl Into<String>, lease_ttl: Duration) -> Self {
        let executor = Arc::new(AgentLoopRunWorkerExecutor {
            agent_loop: state.agent_loop.clone(),
        });
        Self {
            state,
            worker_id: worker_id.into(),
            lease_ttl,
            poll_interval: Duration::from_millis(DEFAULT_RUN_WORKER_POLL_MS),
            executor,
        }
    }

    pub fn from_env(state: AppState) -> Self {
        let poll_ms = std::env::var("PACGATE_RUN_WORKER_POLL_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(DEFAULT_RUN_WORKER_POLL_MS);
        let worker_id = format!("pacgate-api-{}-{}", std::process::id(), Uuid::new_v4());
        Self::new(state, worker_id, DEFAULT_RUN_WORKER_LEASE_TTL)
            .with_poll_interval(Duration::from_millis(poll_ms))
    }

    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        if !poll_interval.is_zero() {
            self.poll_interval = poll_interval;
        }
        self
    }

    pub fn with_executor(mut self, executor: Arc<dyn RunWorkerExecutor>) -> Self {
        self.executor = executor;
        self
    }

    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    pub async fn claim_next(&self) -> Result<Option<RunRecord>, crate::RunStoreError> {
        self.state
            .run_store
            .claim_next(&self.worker_id, self.lease_ttl)
            .await
    }

    pub async fn run_once(&self) -> anyhow::Result<bool> {
        let Some(run) = self.claim_next().await? else {
            return Ok(false);
        };
        self.execute_claimed(run).await?;
        Ok(true)
    }

    pub async fn run(&self) {
        loop {
            match self.run_once().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    tracing::error!(
                        worker_id = %self.worker_id,
                        %error,
                        "Pacgate durable run worker step failed"
                    );
                }
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }

    async fn execute_claimed(&self, run: RunRecord) -> anyhow::Result<()> {
        if !self
            .state
            .run_store
            .heartbeat(run.run_id, &run.scope(), &self.worker_id, self.lease_ttl)
            .await?
        {
            return Err(anyhow::anyhow!(
                "run lease is no longer owned by this worker"
            ));
        }

        self.state.run_store.append(run_started_event(&run)).await?;

        let prior_events = self
            .state
            .run_store
            .list_recovery_tool_starts(run.run_id, &run.scope())
            .await?;
        if contains_mutating_start(&prior_events) {
            self.finalize(
                &run,
                RunStatus::InterruptedUnknown,
                Some("interrupted_unknown"),
                None,
            )
            .await?;
            return Ok(());
        }

        if run.status.is_cancellation_requested() {
            self.finalize(&run, RunStatus::Cancelled, Some("cancelled"), None)
                .await?;
            return Ok(());
        }

        let input = match PacgateRunInput::from_json(run.input_payload.clone()) {
            Ok(input) => input,
            Err(error) => {
                return self
                    .fail_with(&run, "internal_error", &error.to_string())
                    .await;
            }
        };
        let router = match self.state.router_for_tenant(&run.tenant_id).await {
            Ok(router) => router,
            Err(error) => {
                return self
                    .fail_with(&run, "internal_error", &error.to_string())
                    .await;
            }
        };
        let context = AgentRunContext {
            run_id: run.run_id,
            matter_id: run.matter_id.clone(),
        };
        let sink = RunEventSink {
            run_id: run.run_id,
            store: self.state.run_store.clone(),
        };
        let cancellation =
            RunStoreCancellation::new(self.state.run_store.clone(), &run, self.worker_id.clone());

        let outcome = self
            .execute_with_heartbeat(&run, &router, &input, &context, &sink, &cancellation)
            .await?;

        match outcome {
            RunExecutionOutcome::Abandoned => {
                let released = self
                    .state
                    .run_store
                    .release_lease(run.run_id, &run.scope(), &self.worker_id)
                    .await?;
                if !released {
                    return Err(anyhow::anyhow!(
                        "abandoned run lease could not be released because ownership changed"
                    ));
                }
                Ok(())
            }
            RunExecutionOutcome::Completed(_) => {
                let current = self
                    .state
                    .run_store
                    .get_scoped(run.run_id, &run.scope())
                    .await?;
                if current.lease_owner.as_deref() != Some(self.worker_id.as_str()) {
                    return Err(anyhow::anyhow!(
                        "run lease is no longer owned before terminal completion"
                    ));
                }
                if current.status.is_cancellation_requested() {
                    self.finalize(&run, RunStatus::Cancelled, Some("cancelled"), None)
                        .await?;
                    return Ok(());
                }

                let events = self
                    .state
                    .run_store
                    .list_events(run.run_id, &run.scope(), 0)
                    .await?;
                if events.iter().any(|event| event.kind == "TEXT_MESSAGE_END") {
                    self.finalize(&run, RunStatus::Completed, None, None)
                        .await?;
                } else {
                    self.fail_with(
                        &run,
                        "internal_error",
                        "the executor completed without committed final text evidence",
                    )
                    .await?;
                }
                Ok(())
            }
            RunExecutionOutcome::Failed(error) => {
                let current = self
                    .state
                    .run_store
                    .get_scoped(run.run_id, &run.scope())
                    .await?;
                if current.lease_owner.as_deref() != Some(self.worker_id.as_str()) {
                    return Err(anyhow::anyhow!(
                        "run lease is no longer owned before terminal failure"
                    ));
                }
                if current.status.is_cancellation_requested() {
                    self.finalize(&run, RunStatus::Cancelled, Some("cancelled"), None)
                        .await?;
                } else {
                    self.fail_with(&run, error_code(&error), &error.to_string())
                        .await?;
                }
                Ok(())
            }
        }
    }

    async fn execute_with_heartbeat(
        &self,
        run: &RunRecord,
        router: &Arc<LlmRouter>,
        input: &PacgateRunInput,
        context: &AgentRunContext,
        sink: &dyn AgentEventSink,
        cancellation: &dyn RunCancellation,
    ) -> anyhow::Result<RunExecutionOutcome> {
        let interval = (self.lease_ttl / 3).max(Duration::from_millis(100));
        let (lease_tx, mut lease_rx) = tokio::sync::oneshot::channel::<()>();
        let heartbeat = {
            let store = self.state.run_store.clone();
            let run_id = run.run_id;
            let scope = run.scope();
            let worker_id = self.worker_id.clone();
            let lease_ttl = self.lease_ttl;
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(interval).await;
                    match store.heartbeat(run_id, &scope, &worker_id, lease_ttl).await {
                        Ok(true) => {}
                        Ok(false) | Err(_) => {
                            let _ = lease_tx.send(());
                            return;
                        }
                    }
                }
            })
        };

        let execution = tokio::select! {
            outcome = self.executor.execute(router, input, context, sink, cancellation) => Some(outcome),
            _ = &mut lease_rx => None,
        };
        heartbeat.abort();

        execution.ok_or_else(|| {
            anyhow::anyhow!("run lease was lost while the Pacgate executor was active")
        })
    }

    async fn fail_with(
        &self,
        run: &RunRecord,
        code: &str,
        raw_message: &str,
    ) -> anyhow::Result<()> {
        self.finalize(run, RunStatus::Failed, Some(code), Some(raw_message))
            .await?;
        Ok(())
    }

    async fn finalize(
        &self,
        run: &RunRecord,
        status: RunStatus,
        error_code: Option<&str>,
        raw_error_message: Option<&str>,
    ) -> anyhow::Result<RunRecord> {
        Ok(self
            .state
            .run_store
            .finalize_owned(
                run.run_id,
                &run.scope(),
                &self.worker_id,
                status,
                error_code,
                raw_error_message,
            )
            .await?)
    }
}

fn run_started_event(run: &RunRecord) -> RunEventDraft {
    RunEventDraft {
        run_id: run.run_id,
        scope: run.scope(),
        kind: "RUN_STARTED".to_string(),
        payload: json!({
            "runId": run.run_id,
            "threadId": run.thread_id,
            "status": run.status.as_str(),
        }),
        engine_event_id: Some(format!("{}:run-started", run.run_id)),
        operation_id: None,
        event_source: RunEventSource::RunPlane,
        redaction_class: RunEventRedaction::Safe,
    }
}

fn contains_mutating_start(events: &[crate::StoredRunEvent]) -> bool {
    events.iter().any(|event| {
        event.kind == "TOOL_CALL_START"
            && event
                .payload
                .get("toolCallName")
                .and_then(Value::as_str)
                .map(is_mutating_tool)
                .unwrap_or(true)
    })
}

fn error_code(error: &PacgateError) -> &'static str {
    match error {
        PacgateError::LlmError(_) => "model_error",
        PacgateError::StorageError(_) => "journal_unavailable",
        PacgateError::ToolNotFound { .. }
        | PacgateError::DocxError(_)
        | PacgateError::SearchError(_) => "tool_error",
        _ => "internal_error",
    }
}
