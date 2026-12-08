use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use pacgate_agent::{
    is_mutating_tool, AgentEventSink, AgentLoop, AgentRunContext, AgentTurnResult, RunCancellation,
};
use pacgate_core::{AgentMessage, MessageId, PacgateError};
use pacgate_llm::LlmRouter;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    sync::watch,
    task::{JoinError, JoinHandle},
};
use uuid::Uuid;

use crate::{
    run_store::RunStore,
    run_types::{RunEventDraft, RunEventRedaction, RunEventSource, RunRecord, RunScope, RunStatus},
    state::{AppState, RunEventRetentionConfig},
    RunEventSink,
};

pub const DEFAULT_RUN_WORKER_POLL_MS: u64 = 250;
pub const DEFAULT_RUN_WORKER_LEASE_TTL: Duration = Duration::from_secs(30);
const RUN_EVENT_RETENTION_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
pub const RUN_EVENT_RETENTION_MAX_CATCHUP_BATCHES: usize = 64;
/// One retention cycle may catch up through at most 64 bounded batches, but it
/// must also relinquish the worker on this finite elapsed-time budget.
pub const RUN_EVENT_RETENTION_CATCHUP_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RunRetentionCycleResult {
    pub batches_run: u64,
    pub runs_examined: u64,
    pub events_deleted: u64,
    pub budget_exhausted: bool,
}

struct AbortOnDrop<T> {
    handle: JoinHandle<T>,
}

impl<T: Send + 'static> AbortOnDrop<T> {
    fn spawn(future: impl Future<Output = T> + Send + 'static) -> Self {
        Self {
            handle: tokio::spawn(future),
        }
    }
}

impl<T> Future for AbortOnDrop<T> {
    type Output = Result<T, JoinError>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.handle).poll(context)
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

enum WorkerStepOutcome {
    Execution(anyhow::Result<()>),
    Shutdown(anyhow::Result<()>),
}

enum ClaimOutcome {
    Resolved(Result<Option<RunRecord>, crate::RunStoreError>),
    Shutdown(Result<Option<RunRecord>, crate::RunStoreError>),
}

async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    loop {
        if *shutdown.borrow() {
            return;
        }
        if shutdown.changed().await.is_err() {
            return;
        }
    }
}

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
        router: Arc<LlmRouter>,
        input: PacgateRunInput,
        context: AgentRunContext,
        sink: Arc<dyn AgentEventSink>,
        cancellation: Arc<dyn RunCancellation>,
    ) -> RunExecutionOutcome;
}

struct AgentLoopRunWorkerExecutor {
    agent_loop: Arc<AgentLoop>,
}

#[async_trait]
impl RunWorkerExecutor for AgentLoopRunWorkerExecutor {
    async fn execute(
        &self,
        router: Arc<LlmRouter>,
        input: PacgateRunInput,
        context: AgentRunContext,
        sink: Arc<dyn AgentEventSink>,
        cancellation: Arc<dyn RunCancellation>,
    ) -> RunExecutionOutcome {
        match self
            .agent_loop
            .run_with_router_and_control(
                &router,
                input.history.clone(),
                &input.user_message,
                input.persona_prompt.as_deref(),
                &context,
                sink.as_ref(),
                cancellation.as_ref(),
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
        Ok(run.cancel_requested_at.is_some() || run.status.is_cancellation_requested())
    }
}

#[derive(Clone)]
pub struct RunWorker {
    state: AppState,
    worker_id: String,
    lease_ttl: Duration,
    poll_interval: Duration,
    retention_days: u64,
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
            retention_days: RunEventRetentionConfig::default().days(),
            executor,
        }
    }

    pub fn from_env(state: AppState) -> Self {
        let poll_ms = std::env::var("PACGATE_RUN_WORKER_POLL_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(DEFAULT_RUN_WORKER_POLL_MS);
        let retention = RunEventRetentionConfig::from_env().unwrap_or_else(|error| {
            panic!("invalid Pacgate run-event retention configuration: {error}")
        });
        let worker_id = format!("pacgate-api-{}-{}", std::process::id(), Uuid::new_v4());
        let mut worker = Self::new(state, worker_id, DEFAULT_RUN_WORKER_LEASE_TTL)
            .with_poll_interval(Duration::from_millis(poll_ms));
        worker.retention_days = retention.days();
        worker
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
        let (_keepalive, shutdown) = watch::channel(false);
        if let Err(error) = self.run_until_shutdown(shutdown).await {
            tracing::error!(
                worker_id = %self.worker_id,
                %error,
                "Pacgate durable run worker stopped with a fatal error"
            );
        }
    }

    pub async fn run_until_shutdown(
        &self,
        mut shutdown: watch::Receiver<bool>,
    ) -> anyhow::Result<()> {
        let retention_worker = self.clone();
        let retention_shutdown = shutdown.clone();
        let _retention_task = AbortOnDrop::spawn(async move {
            retention_worker
                .run_retention_until_shutdown(retention_shutdown)
                .await;
        });

        loop {
            if *shutdown.borrow() {
                return Ok(());
            }

            let claim = self.claim_next();
            tokio::pin!(claim);
            let claim_outcome = tokio::select! {
                biased;
                result = &mut claim => ClaimOutcome::Resolved(result),
                _ = wait_for_shutdown(&mut shutdown) => {
                    ClaimOutcome::Shutdown(claim.await)
                },
            };
            let claim = match claim_outcome {
                ClaimOutcome::Shutdown(result) => match result? {
                    Some(run) => {
                        return self.release_on_shutdown(&run).await;
                    }
                    None => return Ok(()),
                },
                ClaimOutcome::Resolved(result) => result,
            };
            let run = match claim {
                Ok(Some(run)) => run,
                Ok(None) => {
                    tokio::select! {
                        biased;
                        _ = wait_for_shutdown(&mut shutdown) => return Ok(()),
                        _ = tokio::time::sleep(self.poll_interval) => {}
                    }
                    continue;
                }
                Err(error) => {
                    tracing::error!(
                        worker_id = %self.worker_id,
                        %error,
                        "Pacgate durable run worker claim failed"
                    );
                    tokio::select! {
                        biased;
                        _ = wait_for_shutdown(&mut shutdown) => return Ok(()),
                        _ = tokio::time::sleep(self.poll_interval) => {}
                    }
                    continue;
                }
            };

            let outcome = {
                let execution = self.execute_claimed(run.clone());
                tokio::pin!(execution);
                tokio::select! {
                    biased;
                    _ = wait_for_shutdown(&mut shutdown) => {
                        WorkerStepOutcome::Shutdown(execution.await)
                    },
                    result = &mut execution => WorkerStepOutcome::Execution(result),
                }
            };
            match outcome {
                WorkerStepOutcome::Shutdown(result) => {
                    if let Err(error) = result {
                        tracing::error!(
                            worker_id = %self.worker_id,
                            run_id = %run.run_id,
                            %error,
                            "Pacgate durable run execution failed during controlled shutdown"
                        );
                    }
                    return self.release_on_shutdown(&run).await;
                }
                WorkerStepOutcome::Execution(Ok(())) => {}
                WorkerStepOutcome::Execution(Err(error)) => {
                    tracing::error!(
                        worker_id = %self.worker_id,
                        run_id = %run.run_id,
                        %error,
                        "Pacgate durable run execution failed"
                    );
                }
            }
        }
    }

    async fn run_retention_until_shutdown(&self, mut shutdown: watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                return;
            }
            self.run_retention_pass().await;
            tokio::select! {
                biased;
                _ = wait_for_shutdown(&mut shutdown) => return,
                _ = tokio::time::sleep(RUN_EVENT_RETENTION_INTERVAL) => {}
            }
        }
    }

    async fn run_retention_pass(&self) {
        let started = Instant::now();
        match self.run_retention_cycle().await {
            Ok(result) => {
                tracing::info!(
                    batches_run = result.batches_run,
                    runs_examined = result.runs_examined,
                    events_deleted = result.events_deleted,
                    budget_exhausted = result.budget_exhausted,
                    duration_ms = started.elapsed().as_millis() as u64,
                    "Pacgate run-event retention pass completed"
                );
            }
            Err(_) => {
                tracing::warn!(
                    duration_ms = started.elapsed().as_millis() as u64,
                    "Pacgate run-event retention pass failed"
                );
            }
        }
    }

    #[doc(hidden)]
    pub async fn run_retention_cycle(
        &self,
    ) -> Result<RunRetentionCycleResult, crate::RunStoreError> {
        let started = Instant::now();
        let days = i64::try_from(self.retention_days)
            .expect("validated retention days must fit chrono's signed range");
        let before = chrono::Utc::now() - chrono::Duration::days(days);
        let batch_limit =
            u64::try_from(crate::run_store::RUN_EVENT_RETENTION_BATCH_RUNS).map_err(|_| {
                crate::RunStoreError::InvalidData("retention batch limit is too large".into())
            })?;
        let max_batches = u64::try_from(RUN_EVENT_RETENTION_MAX_CATCHUP_BATCHES).map_err(|_| {
            crate::RunStoreError::InvalidData("retention catch-up batch limit is too large".into())
        })?;
        let mut result = RunRetentionCycleResult::default();

        while result.batches_run < max_batches
            && started.elapsed() < RUN_EVENT_RETENTION_CATCHUP_DEADLINE
        {
            let batch = self.state.run_store.prune_terminal_events(before).await?;
            result.batches_run += 1;
            result.runs_examined += batch.runs_examined;
            result.events_deleted += batch.events_deleted;

            if batch.runs_examined == 0
                || batch.events_deleted == 0
                || batch.runs_examined < batch_limit
            {
                return Ok(result);
            }
        }

        result.budget_exhausted = true;
        Ok(result)
    }

    async fn release_on_shutdown(&self, run: &RunRecord) -> anyhow::Result<()> {
        let released = self
            .state
            .run_store
            .release_lease(run.run_id, &run.scope(), &self.worker_id)
            .await?;
        if released {
            tracing::info!(
                worker_id = %self.worker_id,
                run_id = %run.run_id,
                "released Pacgate durable run lease during controlled shutdown"
            );
        }
        Ok(())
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

        if run.cancel_requested_at.is_some() || run.status.is_cancellation_requested() {
            self.finalize_cancellation(&run).await?;
            return Ok(());
        }

        let run_started = run_started_event(&run);
        let run_started_id = run_started
            .engine_event_id
            .as_deref()
            .expect("run-started event has a stable identity");
        let persisted_run_started = self
            .state
            .run_store
            .get_source_event(
                run.run_id,
                &run.scope(),
                RunEventSource::RunPlane,
                run_started_id,
            )
            .await?;
        if let Some(existing) = persisted_run_started {
            if existing.kind != "RUN_STARTED"
                || existing.payload.get("runId") != Some(&json!(run.run_id))
                || existing.payload.get("threadId") != Some(&json!(run.thread_id))
                || existing.operation_id.is_some()
                || existing.redaction_class != RunEventRedaction::Safe
            {
                return Err(crate::RunStoreError::InvalidData(
                    "persisted run-started event does not match the run identity".into(),
                )
                .into());
            }
        } else {
            match self
                .state
                .run_store
                .append_owned(run_started, &self.worker_id)
                .await
            {
                Ok(_) => {}
                Err(crate::RunStoreError::CancellationRequested) => {
                    self.finalize(&run, RunStatus::Cancelled, Some("cancelled"), None)
                        .await?;
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
            }
        }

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
        let sink: Arc<dyn AgentEventSink> = Arc::new(RunEventSink::owned(
            run.run_id,
            self.state.run_store.clone(),
            self.worker_id.clone(),
        ));
        let cancellation: Arc<dyn RunCancellation> = Arc::new(RunStoreCancellation::new(
            self.state.run_store.clone(),
            &run,
            self.worker_id.clone(),
        ));

        let outcome = self
            .execute_with_heartbeat(&run, router, input, context, sink, cancellation)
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
                if current.cancel_requested_at.is_some()
                    || current.status.is_cancellation_requested()
                {
                    self.finalize_cancellation(&run).await?;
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
                if current.cancel_requested_at.is_some()
                    || current.status.is_cancellation_requested()
                {
                    self.finalize_cancellation(&run).await?;
                } else if self.has_unresolved_mutating_start(&run).await? {
                    self.finalize(
                        &run,
                        RunStatus::InterruptedUnknown,
                        Some("interrupted_unknown"),
                        None,
                    )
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
        router: Arc<LlmRouter>,
        input: PacgateRunInput,
        context: AgentRunContext,
        sink: Arc<dyn AgentEventSink>,
        cancellation: Arc<dyn RunCancellation>,
    ) -> anyhow::Result<RunExecutionOutcome> {
        let interval = (self.lease_ttl / 3).max(Duration::from_millis(100));
        let mut heartbeat = {
            let store = self.state.run_store.clone();
            let run_id = run.run_id;
            let scope = run.scope();
            let worker_id = self.worker_id.clone();
            let lease_ttl = self.lease_ttl;
            AbortOnDrop::spawn(async move {
                loop {
                    tokio::time::sleep(interval).await;
                    if !store
                        .heartbeat(run_id, &scope, &worker_id, lease_ttl)
                        .await?
                    {
                        return Err(anyhow::anyhow!("run lease is no longer current"));
                    }
                }
            })
        };
        let executor = self.executor.clone();
        let mut execution = AbortOnDrop::spawn(async move {
            executor
                .execute(router, input, context, sink, cancellation)
                .await
        });

        let heartbeat_failure = tokio::select! {
            result = &mut execution => {
                return result.map_err(|error| {
                    anyhow::anyhow!("Pacgate run executor task failed: {error}")
                });
            }
            result = &mut heartbeat => match result {
                Ok(Ok(())) => anyhow::anyhow!(
                    "Pacgate run heartbeat stopped unexpectedly"
                ),
                Ok(Err(error)) => error,
                Err(error) => anyhow::anyhow!(
                    "Pacgate run heartbeat task failed: {error}"
                ),
            }
        };
        tracing::error!(
            run_id = %run.run_id,
            worker_id = %self.worker_id,
            %heartbeat_failure,
            "heartbeat failed while Pacgate execution remains in flight; awaiting external result"
        );
        execution
            .await
            .map_err(|error| anyhow::anyhow!("Pacgate run executor task failed: {error}"))
    }

    async fn finalize_cancellation(&self, run: &RunRecord) -> anyhow::Result<()> {
        let terminal_status = if self.has_unresolved_mutating_start(run).await? {
            RunStatus::InterruptedUnknown
        } else {
            RunStatus::Cancelled
        };
        self.finalize(run, terminal_status, Some(terminal_status.as_str()), None)
            .await?;
        Ok(())
    }

    async fn has_unresolved_mutating_start(&self, run: &RunRecord) -> anyhow::Result<bool> {
        let starts = self
            .state
            .run_store
            .list_recovery_tool_starts(run.run_id, &run.scope())
            .await?;
        for start in starts {
            let mutating = start
                .payload
                .get("toolCallName")
                .and_then(Value::as_str)
                .map(is_mutating_tool)
                .unwrap_or(true);
            if !mutating {
                continue;
            }
            let Some(operation_id) = start.operation_id.as_deref() else {
                return Ok(true);
            };
            let Some(tool_call_id) = start.payload.get("toolCallId").and_then(Value::as_str) else {
                return Ok(true);
            };
            if self
                .state
                .run_store
                .committed_operation_result(run.run_id, &run.scope(), operation_id, tool_call_id)
                .await?
                .is_none()
            {
                return Ok(true);
            }
        }
        Ok(false)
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
