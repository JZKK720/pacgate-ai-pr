use chrono::{DateTime, Utc};
use std::{
    collections::HashMap,
    future::Future,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};

use pacgate_core::{MatterId, TenantId, ToolResult, UserId};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{pool::PoolConnection, Connection, PgPool, Postgres, Row, Transaction};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::run_types::{
    transition_run_status, AgentEngine, CancelRun, ContinueRun, CreateRun, CreateRunArtifact,
    EngineRunRegistration, EngineStateInput, RunEventDraft,
    RunEventRedaction, RunEventSource, RunRecord, RunScope, RunStatus, RunTransitionError,
    StoredRunEvent, EngineStateProjection,
};

const DISPATCH_FENCE_RETRY_DELAY: Duration = Duration::from_millis(10);
pub(crate) const MAX_RUN_EVENT_PAGE_SIZE: usize = 64;
pub const RUN_EVENT_RETENTION_BATCH_RUNS: usize = 100;
const ENGINE_METADATA_ALLOWLIST: &[&str] = &[
    "adapterVersion",
    "engineVersion",
    "graphId",
    "journalGeneration",
    "streamMode",
];

const RUN_COLUMNS: &str = "
    id, tenant_id, matter_id, principal_kind, principal_id, actor_user_id,
    thread_id, parent_run_id, client_run_key, engine, engine_run_id,
    engine_checkpoint_id, engine_receipt_id, authority_source, status, engine_status, model_id,
    input_event_id, input_payload, dispatch_context, lease_owner,
    lease_expires_at, cancel_requested_at, last_event_sequence, error_code, error_message,
    created_at, started_at, finished_at, events_pruned_at,
    events_pruned_through_sequence, updated_at
";

const EVENT_COLUMNS: &str = "
    run_id, tenant_id, matter_id, sequence, type, payload, created_at,
    engine_event_id, operation_id, event_source, redaction_class
";

#[derive(Debug, thiserror::Error)]
pub enum RunStoreError {
    #[error("run not found")]
    NotFound,
    #[error("client run key conflicts with an existing run")]
    ClientRunKeyConflict,
    #[error("client action id conflicts with an existing action")]
    ClientActionIdConflict,
    #[error("engine event id conflicts with existing event data")]
    EventIdConflict,
    #[error("invalid run input: {0}")]
    InvalidInput(String),
    #[error("run state transition failed: {0}")]
    Transition(#[from] RunTransitionError),
    #[error("run lease is no longer owned by this worker")]
    LeaseLost,
    #[error("run cancellation was requested before durable event append")]
    CancellationRequested,
    #[error("run is not active for durable event append: {0}")]
    Inactive(String),
    #[error("invalid stored run data: {0}")]
    InvalidData(String),
    #[error("run store database error: {0}")]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetentionResult {
    pub runs_examined: u64,
    pub events_deleted: u64,
}

impl RunStoreError {
    pub const fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound)
    }

    pub const fn is_conflict(&self) -> bool {
        matches!(
            self,
            Self::ClientRunKeyConflict | Self::ClientActionIdConflict | Self::EventIdConflict
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RunClientActionReceipt {
    pub(crate) audit_ref: Uuid,
    pub(crate) created: bool,
}

pub(crate) struct OwnedDispatchCompletion {
    pub(crate) events: Vec<RunEventDraft>,
    pub(crate) artifacts: Vec<CreateRunArtifact>,
}

#[derive(Clone)]
pub struct RunStore {
    pool: PgPool,
    event_notifiers: Arc<Mutex<HashMap<Uuid, Weak<Notify>>>>,
    event_stream_db_reads: Arc<AtomicUsize>,
}

struct RunDispatchFence {
    connection: Option<PoolConnection<Postgres>>,
    run_id: Uuid,
}

struct RunDispatchFenceAcquisition {
    connection: Option<PoolConnection<Postgres>>,
}

impl RunDispatchFenceAcquisition {
    fn new(connection: PoolConnection<Postgres>) -> Self {
        Self {
            connection: Some(connection),
        }
    }

    fn connection_mut(&mut self) -> Result<&mut PoolConnection<Postgres>, RunStoreError> {
        self.connection.as_mut().ok_or_else(|| {
            RunStoreError::InvalidData("dispatch fence acquisition already resolved".into())
        })
    }

    fn confirmed_acquired(mut self, run_id: Uuid) -> RunDispatchFence {
        RunDispatchFence {
            connection: self.connection.take(),
            run_id,
        }
    }

    fn confirmed_unavailable(mut self) {
        drop(self.connection.take());
    }
}

impl Drop for RunDispatchFenceAcquisition {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            // An unconfirmed try can have acquired a session lock on PostgreSQL.
            // Detach instead of returning that physical session to the pool.
            drop(connection.detach());
        }
    }
}

impl RunDispatchFence {
    async fn release(mut self) -> Result<(), RunStoreError> {
        let released = {
            let connection = self.connection.as_mut().ok_or_else(|| {
                RunStoreError::InvalidData("dispatch fence already released".into())
            })?;
            sqlx::query_scalar::<_, bool>(
                "SELECT pg_advisory_unlock(hashtextextended($1::text, 0))",
            )
            .bind(self.run_id.to_string())
            .fetch_one(&mut **connection)
            .await
        };
        let connection = self
            .connection
            .take()
            .ok_or_else(|| RunStoreError::InvalidData("dispatch fence already released".into()))?;
        match released {
            Ok(true) => Ok(()),
            Ok(false) => {
                let _ = connection.close().await;
                Err(RunStoreError::InvalidData(
                    "dispatch fence was not owned during release".into(),
                ))
            }
            Err(error) => {
                let _ = connection.close().await;
                Err(error.into())
            }
        }
    }
}

impl Drop for RunDispatchFence {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            // Ordinary Drop cannot reliably await an unlock; close the session.
            drop(connection.detach());
        }
    }
}

impl RunStore {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            event_notifiers: Arc::new(Mutex::new(HashMap::new())),
            event_stream_db_reads: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn subscribe_run_events(&self, run_id: Uuid) -> Arc<Notify> {
        let mut notifiers = self
            .event_notifiers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Weak values never retain disconnected streams, and each new
        // subscription prunes stale run IDs from the registry.
        notifiers.retain(|_, notifier| notifier.strong_count() > 0);
        if let Some(notifier) = notifiers.get(&run_id).and_then(Weak::upgrade) {
            return notifier;
        }
        let notifier = Arc::new(Notify::new());
        notifiers.insert(run_id, Arc::downgrade(&notifier));
        notifier
    }

    #[doc(hidden)]
    pub fn event_stream_db_read_count(&self) -> usize {
        self.event_stream_db_reads.load(Ordering::Relaxed)
    }

    #[doc(hidden)]
    pub fn active_run_event_notifier_count(&self) -> usize {
        self.event_notifiers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|notifier| notifier.strong_count() > 0)
            .count()
    }

    pub(crate) fn record_event_stream_db_read(&self) {
        self.event_stream_db_reads.fetch_add(1, Ordering::Relaxed);
    }

    /// Delete replay-only event history for a bounded set of expired terminal runs.
    ///
    /// The run row remains the terminal authority. Its scope, input, dispatch
    /// context, last persisted event sequence, and artifact references are not
    /// modified by this operation.
    pub async fn prune_terminal_events(
        &self,
        before: DateTime<Utc>,
    ) -> Result<RetentionResult, RunStoreError> {
        let mut transaction = self.pool.begin().await?;
        let row = sqlx::query(
            "WITH eligible_runs AS MATERIALIZED (
                SELECT
                    r.id,
                    r.tenant_id,
                    r.matter_id,
                    r.last_event_sequence,
                    r.events_pruned_through_sequence
                FROM agent_runs r
                WHERE r.status IN (
                        'completed',
                        'failed',
                        'cancelled',
                        'interrupted_unknown'
                      )
                  AND r.finished_at < $1
                  AND r.events_pruned_through_sequence < r.last_event_sequence
                ORDER BY r.finished_at, r.id
                LIMIT $2
                FOR UPDATE SKIP LOCKED
             ),
             deleted_events AS (
                DELETE FROM agent_run_events e
                USING eligible_runs r
                WHERE e.run_id = r.id
                  AND e.tenant_id = r.tenant_id
                  AND e.matter_id = r.matter_id
                  AND e.sequence > r.events_pruned_through_sequence
                  AND e.sequence <= r.last_event_sequence
                RETURNING e.run_id
             ),
             deleted_count AS MATERIALIZED (
                SELECT COUNT(*)::BIGINT AS events_deleted
                FROM deleted_events
             ),
             marked_runs AS (
                UPDATE agent_runs r
                SET events_pruned_at = NOW(),
                    events_pruned_through_sequence = e.last_event_sequence
                FROM eligible_runs e
                CROSS JOIN deleted_count d
                WHERE r.id = e.id
                  AND r.tenant_id = e.tenant_id
                  AND r.matter_id = e.matter_id
                  AND r.events_pruned_through_sequence < r.last_event_sequence
                RETURNING r.id
             )
             SELECT
                (SELECT COUNT(*) FROM marked_runs)::BIGINT AS runs_examined,
                (SELECT events_deleted FROM deleted_count)::BIGINT AS events_deleted",
        )
        .bind(before)
        .bind(i64::try_from(RUN_EVENT_RETENTION_BATCH_RUNS).map_err(|_| {
            RunStoreError::InvalidData("retention batch run limit is too large".into())
        })?)
        .fetch_one(&mut *transaction)
        .await?;
        let runs_examined = u64::try_from(
            row.try_get::<i64, _>("runs_examined")
                .map_err(|error| RunStoreError::InvalidData(error.to_string()))?,
        )
        .map_err(|_| RunStoreError::InvalidData("retention run count is negative".into()))?;
        let events_deleted = u64::try_from(
            row.try_get::<i64, _>("events_deleted")
                .map_err(|error| RunStoreError::InvalidData(error.to_string()))?,
        )
        .map_err(|_| RunStoreError::InvalidData("retention event count is negative".into()))?;
        transaction.commit().await?;

        Ok(RetentionResult {
            runs_examined,
            events_deleted,
        })
    }

    fn notify_run_events(&self, run_id: Uuid) {
        let notifier = {
            let mut notifiers = self
                .event_notifiers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match notifiers.get(&run_id).and_then(Weak::upgrade) {
                Some(notifier) => Some(notifier),
                None => {
                    notifiers.remove(&run_id);
                    None
                }
            }
        };
        if let Some(notifier) = notifier {
            notifier.notify_waiters();
        }
    }

    pub(crate) async fn event_scope(&self, run_id: Uuid) -> Result<RunScope, RunStoreError> {
        let row = sqlx::query(
            "SELECT tenant_id, matter_id, principal_kind, principal_id, actor_user_id
             FROM agent_runs
             WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(RunStoreError::NotFound)?;

        Ok(RunScope {
            tenant_id: TenantId(
                row.try_get("tenant_id")
                    .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
            ),
            matter_id: MatterId(
                row.try_get("matter_id")
                    .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
            ),
            principal_kind: row
                .try_get("principal_kind")
                .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
            principal_id: row
                .try_get("principal_id")
                .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
            actor_user_id: row
                .try_get::<Option<Uuid>, _>("actor_user_id")
                .map_err(|e| RunStoreError::InvalidData(e.to_string()))?
                .map(UserId),
        })
    }

    pub async fn create_or_recover(&self, input: CreateRun) -> Result<RunRecord, RunStoreError> {
        self.create_or_recover_inner(input, |_| Vec::new()).await
    }

    pub async fn create_or_recover_with_initial_events<F>(
        &self,
        input: CreateRun,
        initial_events: F,
    ) -> Result<RunRecord, RunStoreError>
    where
        F: FnOnce(&RunRecord) -> Vec<RunEventDraft> + Send,
    {
        self.create_or_recover_inner(input, initial_events).await
    }

    async fn create_or_recover_inner<F>(
        &self,
        input: CreateRun,
        initial_events: F,
    ) -> Result<RunRecord, RunStoreError>
    where
        F: FnOnce(&RunRecord) -> Vec<RunEventDraft> + Send,
    {
        validate_safe_text("thread_id", &input.thread_id, 512)?;
        validate_safe_text("client_run_key", &input.client_run_key, 512)?;
        validate_safe_text("engine", &input.engine, 64)?;
        validate_scope_actor(&input.scope, &input.actor)?;

        let mut transaction = self.pool.begin().await?;
        lock_client_run_key(&mut transaction, &input.scope, &input.client_run_key).await?;

        let run_id = if let Some(existing) =
            find_scoped_run_by_client_key(&mut transaction, &input.scope, &input.client_run_key)
                .await?
        {
            let current =
                fetch_scoped_run_for_update(&mut transaction, existing.run_id, &input.scope)
                    .await?;
            current.run_id
        } else {
            if same_actor_used_key_elsewhere(&mut transaction, &input.scope, &input.client_run_key)
                .await?
            {
                return Err(RunStoreError::ClientRunKeyConflict);
            }

            let run_id = Uuid::new_v4();
            let authority_source = authority_for_engine(&input.engine);
            let dispatch_context = serde_json::json!({
                "tenantId": input.scope.tenant_id.as_str(),
                "matterId": input.scope.matter_id.as_str(),
                "principalKind": input.scope.principal_kind,
                "principalId": input.scope.principal_id,
                "forwardedProps": input.forwarded_props,
            });
            let actor_user_id = input.scope.actor_user_id.as_ref().map(|id| id.0);

            sqlx::query(
                "INSERT INTO agent_runs (
                    id, tenant_id, matter_id, principal_kind, principal_id,
                    actor_user_id, thread_id, client_run_key, engine,
                    authority_source, status, model_id, input_event_id,
                    input_payload, dispatch_context
                 ) VALUES (
                    $1, $2, $3, $4, $5,
                    $6, $7, $8, $9,
                    $10, 'queued', $11, $12,
                    $13, $14
                 )",
            )
            .bind(run_id)
            .bind(input.scope.tenant_id.0)
            .bind(input.scope.matter_id.0)
            .bind(&input.scope.principal_kind)
            .bind(&input.scope.principal_id)
            .bind(actor_user_id)
            .bind(&input.thread_id)
            .bind(&input.client_run_key)
            .bind(&input.engine)
            .bind(authority_source)
            .bind(&input.model_id)
            .bind(&input.client_run_key)
            .bind(&input.input)
            .bind(dispatch_context)
            .execute(&mut *transaction)
            .await?;

            append_in_transaction(
                &mut transaction,
                audit_event(
                    run_id,
                    &input.scope,
                    "create",
                    &input.actor.subject,
                    &input.actor.role,
                    None,
                    None,
                ),
            )
            .await?;
            run_id
        };

        let record = fetch_scoped_run(&mut transaction, run_id, &input.scope).await?;
        let events = initial_events(&record);
        if !events.is_empty() {
            validate_event_batch(&events)?;
            for event in &events {
                if event.run_id != record.run_id || event.scope != record.scope() {
                    return Err(RunStoreError::InvalidInput(
                        "initial event batch must remain within the recovered run scope".into(),
                    ));
                }
                if event
                    .engine_event_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .is_none()
                {
                    return Err(RunStoreError::InvalidInput(
                        "initial events require a deterministic engine_event_id".into(),
                    ));
                }
            }
            for event in events {
                append_in_transaction(&mut transaction, event).await?;
            }
        }
        let record = fetch_scoped_run(&mut transaction, run_id, &input.scope).await?;
        transaction.commit().await?;
        self.notify_run_events(run_id);
        Ok(record)
    }

    pub async fn register_engine_run(
        &self,
        input: EngineRunRegistration,
        scope: RunScope,
        actor: crate::run_types::RunActor,
    ) -> Result<(RunRecord, bool), RunStoreError> {
        validate_scope_actor(&scope, &actor)?;
        if input.matter_id != scope.matter_id {
            return Err(RunStoreError::InvalidInput(
                "registration matter does not match the acting scope".into(),
            ));
        }
        validate_safe_text("thread_id", &input.thread_id, 512)?;
        validate_safe_text("engine_run_id", &input.engine_run_id, 512)?;
        validate_optional_safe_text(
            "continuation_action_id",
            input.continuation_action_id.as_deref(),
            512,
        )?;
        validate_optional_safe_text("model_id", input.model_id.as_deref(), 256)?;
        validate_optional_safe_text("checkpoint_id", input.checkpoint_id.as_deref(), 512)?;
        if input.metadata.len() > ENGINE_METADATA_ALLOWLIST.len() {
            return Err(RunStoreError::InvalidInput(
                "engine metadata contains unsupported fields".into(),
            ));
        }
        for (key, value) in &input.metadata {
            if !ENGINE_METADATA_ALLOWLIST.contains(&key.as_str()) {
                return Err(RunStoreError::InvalidInput(format!(
                    "unsupported engine metadata key: {key}"
                )));
            }
            validate_safe_text("engine metadata key", key, 64)?;
            validate_safe_text("engine metadata value", value, 512)?;
        }

        let mut transaction = self.pool.begin().await?;
        lock_engine_run_binding(&mut transaction, input.engine, &input.engine_run_id).await?;

        if let Some(existing) =
            fetch_engine_run_for_update(&mut transaction, input.engine, &input.engine_run_id)
                .await?
        {
            if existing.scope() != scope {
                return Err(RunStoreError::NotFound);
            }
            transaction.commit().await?;
            return Ok((existing, false));
        }

        if let Some(parent_run_id) = input.parent_run_id {
            fetch_scoped_run_for_update(&mut transaction, parent_run_id, &scope).await?;
        }

        let run_id = Uuid::new_v4();
        let actor_user_id = scope.actor_user_id.as_ref().map(|id| id.0);
        let registration_event_id = format!("run-plane:engine-registration:{run_id}");
        let input_payload = serde_json::json!({
            "engineRunId": input.engine_run_id,
            "continuationActionId": input.continuation_action_id,
            "checkpointId": input.checkpoint_id,
            "metadata": input.metadata,
        });
        let dispatch_context = serde_json::json!({
            "tenantId": scope.tenant_id.as_str(),
            "matterId": scope.matter_id.as_str(),
            "principalKind": scope.principal_kind,
            "principalId": scope.principal_id,
            "engine": input.engine.as_str(),
            "engineRunId": input.engine_run_id,
            "parentRunId": input.parent_run_id,
            "metadata": input.metadata,
        });

        sqlx::query(
            "INSERT INTO agent_runs (
                id, tenant_id, matter_id, principal_kind, principal_id,
                actor_user_id, thread_id, parent_run_id, engine, engine_run_id,
                engine_checkpoint_id, authority_source, status, engine_status,
                model_id, input_event_id, input_payload, dispatch_context,
                started_at
             ) VALUES (
                $1, $2, $3, $4, $5,
                $6, $7, $8, $9, $10,
                $11, $12, 'running', 'running',
                $13, $14, $15, $16,
                NOW()
             )",
        )
        .bind(run_id)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(actor_user_id)
        .bind(&input.thread_id)
        .bind(input.parent_run_id)
        .bind(input.engine.as_str())
        .bind(&input.engine_run_id)
        .bind(&input.checkpoint_id)
        .bind(input.engine.as_str())
        .bind(&input.model_id)
        .bind(&registration_event_id)
        .bind(input_payload)
        .bind(dispatch_context)
        .execute(&mut *transaction)
        .await?;

        append_in_transaction(
            &mut transaction,
            RunEventDraft {
                run_id,
                scope: scope.clone(),
                kind: "RUN_STARTED".to_string(),
                payload: serde_json::json!({
                    "runId": run_id,
                    "threadId": input.thread_id,
                    "engine": input.engine.as_str(),
                    "engineRunId": input.engine_run_id,
                    "authoritySource": input.engine.as_str(),
                }),
                engine_event_id: Some(registration_event_id),
                operation_id: None,
                event_source: RunEventSource::Engine,
                redaction_class: RunEventRedaction::Safe,
            },
        )
        .await?;

        let record = fetch_scoped_run(&mut transaction, run_id, &scope).await?;
        transaction.commit().await?;
        self.notify_run_events(run_id);
        Ok((record, true))
    }

    pub async fn continue_run(&self, input: ContinueRun) -> Result<RunRecord, RunStoreError> {
        validate_safe_text("thread_id", &input.thread_id, 512)?;
        validate_safe_text("action_id", &input.action_id, 512)?;
        validate_safe_text("client_run_key", &input.client_run_key, 512)?;
        validate_scope_actor(&input.scope, &input.actor)?;

        let mut transaction = self.pool.begin().await?;
        let parent =
            fetch_scoped_run_for_update(&mut transaction, input.parent_run_id, &input.scope)
                .await?;

        lock_client_run_key(&mut transaction, &input.scope, &input.client_run_key).await?;
        if let Some(existing) =
            find_scoped_run_by_client_key(&mut transaction, &input.scope, &input.client_run_key)
                .await?
        {
            transaction.commit().await?;
            return Ok(existing);
        }
        if same_actor_used_key_elsewhere(&mut transaction, &input.scope, &input.client_run_key)
            .await?
        {
            return Err(RunStoreError::ClientRunKeyConflict);
        }

        let run_id = Uuid::new_v4();
        let actor_user_id = input.scope.actor_user_id.as_ref().map(|id| id.0);
        let input_payload = serde_json::json!({
            "actionId": input.action_id,
            "actionPayload": input.action_payload,
        });
        let dispatch_context = serde_json::json!({
            "tenantId": input.scope.tenant_id.as_str(),
            "matterId": input.scope.matter_id.as_str(),
            "principalKind": input.scope.principal_kind,
            "principalId": input.scope.principal_id,
            "parentRunId": parent.run_id,
        });

        sqlx::query(
            "INSERT INTO agent_runs (
                id, tenant_id, matter_id, principal_kind, principal_id,
                actor_user_id, thread_id, parent_run_id, client_run_key,
                engine, authority_source, status, model_id, input_event_id,
                input_payload, dispatch_context
             ) VALUES (
                $1, $2, $3, $4, $5,
                $6, $7, $8, $9,
                $10, $11, 'queued', $12, $13,
                $14, $15
             )",
        )
        .bind(run_id)
        .bind(input.scope.tenant_id.0)
        .bind(input.scope.matter_id.0)
        .bind(&input.scope.principal_kind)
        .bind(&input.scope.principal_id)
        .bind(actor_user_id)
        .bind(&input.thread_id)
        .bind(parent.run_id)
        .bind(&input.client_run_key)
        .bind(&parent.engine)
        .bind(&parent.authority_source)
        .bind(&parent.model_id)
        .bind(&input.client_run_key)
        .bind(input_payload)
        .bind(dispatch_context)
        .execute(&mut *transaction)
        .await?;

        append_in_transaction(
            &mut transaction,
            audit_event(
                run_id,
                &input.scope,
                "continue",
                &input.actor.subject,
                &input.actor.role,
                Some(parent.run_id),
                Some(&input.action_id),
            ),
        )
        .await?;

        let record = fetch_scoped_run(&mut transaction, run_id, &input.scope).await?;
        transaction.commit().await?;
        self.notify_run_events(run_id);
        Ok(record)
    }

    pub async fn get_scoped(
        &self,
        run_id: Uuid,
        scope: &RunScope,
    ) -> Result<RunRecord, RunStoreError> {
        let query = format!(
            "SELECT {RUN_COLUMNS}
             FROM agent_runs
             WHERE id = $1
               AND tenant_id = $2
               AND matter_id = $3
               AND principal_kind = $4
               AND principal_id = $5
               AND actor_user_id IS NOT DISTINCT FROM $6"
        );
        sqlx::query(&query)
            .bind(run_id)
            .bind(scope.tenant_id.0)
            .bind(scope.matter_id.0)
            .bind(&scope.principal_kind)
            .bind(&scope.principal_id)
            .bind(scope.actor_user_id.as_ref().map(|id| id.0))
            .fetch_optional(&self.pool)
            .await?
            .map(row_to_run)
            .transpose()?
            .ok_or(RunStoreError::NotFound)
    }

    pub async fn get_engine_scoped(
        &self,
        engine: AgentEngine,
        engine_run_id: &str,
        scope: &RunScope,
    ) -> Result<RunRecord, RunStoreError> {
        validate_safe_text("engine_run_id", engine_run_id, 512)?;
        let query = format!(
            "SELECT {RUN_COLUMNS}
             FROM agent_runs
             WHERE engine = $1
               AND engine_run_id = $2
               AND tenant_id = $3
               AND matter_id = $4
               AND principal_kind = $5
               AND principal_id = $6
               AND actor_user_id IS NOT DISTINCT FROM $7"
        );
        sqlx::query(&query)
            .bind(engine.as_str())
            .bind(engine_run_id)
            .bind(scope.tenant_id.0)
            .bind(scope.matter_id.0)
            .bind(&scope.principal_kind)
            .bind(&scope.principal_id)
            .bind(scope.actor_user_id.as_ref().map(|id| id.0))
            .fetch_optional(&self.pool)
            .await?
            .map(row_to_run)
            .transpose()?
            .ok_or(RunStoreError::NotFound)
    }

    pub async fn get_engine_tenant_scoped(
        &self,
        engine: AgentEngine,
        engine_run_id: &str,
        tenant_id: &TenantId,
        principal_kind: &str,
        principal_id: &str,
        actor_user_id: &Option<UserId>,
    ) -> Result<RunRecord, RunStoreError> {
        validate_safe_text("engine_run_id", engine_run_id, 512)?;
        let query = format!(
            "SELECT {RUN_COLUMNS}
             FROM agent_runs
             WHERE engine = $1
               AND engine_run_id = $2
               AND tenant_id = $3
               AND principal_kind = $4
               AND principal_id = $5
               AND actor_user_id IS NOT DISTINCT FROM $6"
        );
        sqlx::query(&query)
            .bind(engine.as_str())
            .bind(engine_run_id)
            .bind(tenant_id.0)
            .bind(principal_kind)
            .bind(principal_id)
            .bind(actor_user_id.as_ref().map(|id| id.0))
            .fetch_optional(&self.pool)
            .await?
            .map(row_to_run)
            .transpose()?
            .ok_or(RunStoreError::NotFound)
    }

    pub(crate) async fn get_source_event(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        event_source: RunEventSource,
        engine_event_id: &str,
    ) -> Result<Option<StoredRunEvent>, RunStoreError> {
        let query = "SELECT e.run_id, e.tenant_id, e.matter_id, e.sequence, e.type, e.payload,
                    e.created_at, e.engine_event_id, e.operation_id, e.event_source,
                    e.redaction_class
             FROM agent_run_events e
             JOIN agent_runs r
               ON r.id = e.run_id
              AND r.tenant_id = e.tenant_id
              AND r.matter_id = e.matter_id
             WHERE e.run_id = $1
               AND r.tenant_id = $2
               AND r.matter_id = $3
               AND r.principal_kind = $4
               AND r.principal_id = $5
               AND r.actor_user_id IS NOT DISTINCT FROM $6
               AND e.event_source = $7
               AND e.engine_event_id = $8";
        sqlx::query(query)
            .bind(run_id)
            .bind(scope.tenant_id.0)
            .bind(scope.matter_id.0)
            .bind(&scope.principal_kind)
            .bind(&scope.principal_id)
            .bind(scope.actor_user_id.as_ref().map(|id| id.0))
            .bind(event_source.as_str())
            .bind(engine_event_id)
            .fetch_optional(&self.pool)
            .await?
            .map(row_to_event)
            .transpose()
    }

    pub async fn record_engine_state(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        input: &EngineStateInput,
        cancel_acknowledgement: bool,
    ) -> Result<EngineStateProjection, RunStoreError> {
        if !cancel_acknowledgement {
            map_engine_status(&input.status).ok_or_else(|| {
                RunStoreError::InvalidInput(format!(
                    "unsupported engine status: {}",
                    input.status
                ))
            })?;
        }
        validate_safe_text("engine status", &input.status, 128)?;
        validate_optional_safe_text("checkpoint_id", input.checkpoint_id.as_deref(), 512)?;
        validate_optional_safe_text("lease_owner", input.lease_owner.as_deref(), 256)?;
        validate_optional_safe_text("receipt_id", input.receipt_id.as_deref(), 512)?;
        validate_optional_safe_text("error_code", input.error_code.as_deref(), 128)?;
        if let Some(error_message) = input.error_message.as_deref() {
            validate_safe_text("error_message", error_message, 4096)?;
        }
        if cancel_acknowledgement
            && !matches!(input.status.as_str(), "cancelled" | "interrupted_unknown")
        {
            return Err(RunStoreError::InvalidInput(
                "cancel acknowledgement status must be cancelled or interrupted_unknown".into(),
            ));
        }

        let mut transaction = self.pool.begin().await?;
        let current = fetch_scoped_run_for_update(&mut transaction, run_id, scope).await?;
        if current.engine_run_id.is_none() {
            return Err(RunStoreError::NotFound);
        }
        let new_lease_owner = input
            .lease_owner
            .clone()
            .or_else(|| current.lease_owner.clone());
        let observed_status = map_engine_status(&input.status);
        let source_error_status = match observed_status {
            Some(RunStatus::Cancelled)
            | Some(RunStatus::InterruptedUnknown)
            | Some(RunStatus::Failed) => observed_status,
            _ => None,
        };
        let safe_error_code = source_error_status
            .and_then(|status| normalize_public_error_code(input.error_code.as_deref(), status));
        let safe_error_message = source_error_status
            .and_then(|status| public_error_message(safe_error_code, status));
        let new_receipt_id = input
            .receipt_id
            .clone()
            .or_else(|| current.engine_receipt_id.clone());
        // The engine owns checkpoint identity. First value binds; afterwards a
        // different checkpoint is only accepted from a terminal certification
        // carrying a new receipt, or from non-terminal progress while the run is
        // not yet terminal. A replayed terminal snapshot keeps the stored value.
        let new_checkpoint_id = match (&input.checkpoint_id, &current.engine_checkpoint_id) {
            (None, _) => current.engine_checkpoint_id.clone(),
            (Some(_), None) => input.checkpoint_id.clone(),
            (Some(next), Some(existing)) => {
                let receipt_changes = input.receipt_id.is_some()
                    && input.receipt_id.as_deref() != current.engine_receipt_id.as_deref();
                let non_terminal_progress =
                    input.receipt_id.is_none() && !current.status.is_terminal();
                if receipt_changes || non_terminal_progress {
                    Some(next.clone())
                } else {
                    Some(existing.clone())
                }
            }
        };
        let target_status = if cancel_acknowledgement {
            current.status
        } else {
            observed_status.unwrap_or(current.status)
        };
        let mismatch =
            !cancel_acknowledgement && observed_status.is_some() && target_status != current.status;
        let final_error_code = if cancel_acknowledgement {
            current.error_code.clone()
        } else if target_status.is_terminal() {
            safe_error_code.map(str::to_string)
        } else {
            None
        };
        let final_error_message = if cancel_acknowledgement {
            current.error_message.clone()
        } else if target_status.is_terminal() {
            safe_error_message.map(str::to_string)
        } else {
            None
        };
        let event_id = engine_state_event_id(
            run_id,
            input,
            cancel_acknowledgement,
            safe_error_code,
            safe_error_message,
        )?;

        sqlx::query(
            "UPDATE agent_runs
             SET engine_status = $2,
                 engine_checkpoint_id = $3,
                 engine_receipt_id = $4,
                 lease_owner = $5,
                 status = $6,
                 error_code = $7,
                 error_message = $8,
                 started_at = CASE
                     WHEN $6 = 'running' THEN COALESCE(started_at, NOW())
                     ELSE started_at
                 END,
                 finished_at = CASE
                     WHEN $6 IN ('completed', 'failed', 'cancelled', 'interrupted_unknown')
                     THEN COALESCE(finished_at, NOW())
                     ELSE finished_at
                 END,
                 updated_at = NOW()
             WHERE id = $1
               AND tenant_id = $9
               AND matter_id = $10
               AND principal_kind = $11
               AND principal_id = $12
               AND actor_user_id IS NOT DISTINCT FROM $13",
        )
        .bind(run_id)
        .bind(&input.status)
        .bind(&new_checkpoint_id)
        .bind(&new_receipt_id)
        .bind(&new_lease_owner)
        .bind(target_status.as_str())
        .bind(&final_error_code)
        .bind(&final_error_message)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .execute(&mut *transaction)
        .await?;

        let projection = serde_json::json!({
            "engine": current.engine,
            "engineRunId": current.engine_run_id,
            "status": input.status,
            "checkpointId": new_checkpoint_id,
            "leaseOwner": new_lease_owner,
            "receiptId": input.receipt_id,
            "errorCode": safe_error_code,
            "errorMessage": safe_error_message,
        });
        let (kind, payload) = if cancel_acknowledgement {
            (
                "CUSTOM",
                serde_json::json!({
                    "name": "engine_cancel_ack",
                    "runId": run_id,
                    "value": projection,
                }),
            )
        } else {
            (
                "STATE_SNAPSHOT",
                serde_json::json!({
                    "runId": run_id,
                    "snapshot": projection,
                }),
            )
        };
        let before_sequence = current.last_event_sequence;
        let stored = append_in_transaction(
            &mut transaction,
            RunEventDraft {
                run_id,
                scope: scope.clone(),
                kind: kind.to_string(),
                payload,
                engine_event_id: Some(event_id.clone()),
                operation_id: input.receipt_id.clone(),
                event_source: RunEventSource::Engine,
                redaction_class: RunEventRedaction::Safe,
            },
        )
        .await?;
        if mismatch {
            let mismatch_id = mismatch_event_id(event_id.as_str());
            append_in_transaction(
                &mut transaction,
                RunEventDraft {
                    run_id,
                    scope: scope.clone(),
                    kind: "CUSTOM".to_string(),
                    payload: serde_json::json!({
                        "name": "source_mismatch",
                        "runId": run_id,
                        "value": {
                            "engineStatus": input.status,
                            "publicStatus": current.status.as_str(),
                            "checkpointId": new_checkpoint_id,
                        },
                    }),
                    engine_event_id: Some(mismatch_id),
                    operation_id: input.receipt_id.clone(),
                    event_source: RunEventSource::Engine,
                    redaction_class: RunEventRedaction::Safe,
                },
            )
            .await?;
        }
        let record = fetch_scoped_run(&mut transaction, run_id, scope).await?;
        transaction.commit().await?;
        if stored.sequence > before_sequence {
            self.notify_run_events(run_id);
        }
        Ok(EngineStateProjection {
            record,
            mismatch_recorded: mismatch,
        })
    }

    /// Resolve the immutable matter only within the caller's principal identity.
    ///
    /// Handlers immediately verify matter authorization and repeat the payload
    /// read through [`get_scoped`]. No row data is returned to another principal.
    pub async fn get_tenant_scoped(
        &self,
        run_id: Uuid,
        tenant_id: &TenantId,
        principal_kind: &str,
        principal_id: &str,
        actor_user_id: &Option<UserId>,
    ) -> Result<RunRecord, RunStoreError> {
        let query = format!(
            "SELECT {RUN_COLUMNS}
             FROM agent_runs
             WHERE id = $1
               AND tenant_id = $2
               AND principal_kind = $3
               AND principal_id = $4
               AND actor_user_id IS NOT DISTINCT FROM $5"
        );
        sqlx::query(&query)
            .bind(run_id)
            .bind(tenant_id.0)
            .bind(principal_kind)
            .bind(principal_id)
            .bind(actor_user_id.as_ref().map(|id| id.0))
            .fetch_optional(&self.pool)
            .await?
            .map(row_to_run)
            .transpose()?
            .ok_or(RunStoreError::NotFound)
    }

    pub async fn list_events(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        after_sequence: i64,
    ) -> Result<Vec<StoredRunEvent>, RunStoreError> {
        self.list_events_inner(run_id, scope, after_sequence, None)
            .await
    }

    pub async fn list_events_page(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        after_sequence: i64,
        limit: usize,
    ) -> Result<Vec<StoredRunEvent>, RunStoreError> {
        if limit == 0 || limit > MAX_RUN_EVENT_PAGE_SIZE {
            return Err(RunStoreError::InvalidInput(format!(
                "event page limit must be between 1 and {MAX_RUN_EVENT_PAGE_SIZE}"
            )));
        }
        self.list_events_inner(run_id, scope, after_sequence, Some(limit))
            .await
    }

    async fn list_events_inner(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        after_sequence: i64,
        limit: Option<usize>,
    ) -> Result<Vec<StoredRunEvent>, RunStoreError> {
        if after_sequence < 0 {
            return Err(RunStoreError::InvalidInput(
                "after_sequence must not be negative".into(),
            ));
        }
        let mut query_sql = format!(
            "SELECT e.run_id, e.tenant_id, e.matter_id, e.sequence, e.type, e.payload,
                    e.created_at, e.engine_event_id, e.operation_id, e.event_source,
                    e.redaction_class
             FROM agent_run_events e
             JOIN agent_runs r
               ON r.id = e.run_id
              AND r.tenant_id = e.tenant_id
              AND r.matter_id = e.matter_id
             WHERE e.run_id = $1
               AND r.tenant_id = $2
               AND r.matter_id = $3
               AND r.principal_kind = $4
               AND r.principal_id = $5
               AND r.actor_user_id IS NOT DISTINCT FROM $6
               AND e.sequence > $7
               AND e.redaction_class <> 'internal'
             ORDER BY e.sequence"
        );
        if limit.is_some() {
            query_sql.push_str("\n             LIMIT $8");
        }
        let query = sqlx::query(&query_sql)
            .bind(run_id)
            .bind(scope.tenant_id.0)
            .bind(scope.matter_id.0)
            .bind(&scope.principal_kind)
            .bind(&scope.principal_id)
            .bind(scope.actor_user_id.as_ref().map(|id| id.0))
            .bind(after_sequence);
        let rows = if let Some(limit) = limit {
            query
                .bind(i64::try_from(limit).map_err(|_| {
                    RunStoreError::InvalidInput("event page limit is too large".into())
                })?)
                .fetch_all(&self.pool)
                .await?
        } else {
            query.fetch_all(&self.pool).await?
        };
        rows.into_iter().map(row_to_event).collect()
    }

    pub async fn append_replay_audit(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        replay_id: &str,
    ) -> Result<StoredRunEvent, RunStoreError> {
        validate_replay_id(replay_id)?;
        self.append(RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "CUSTOM".to_string(),
            payload: serde_json::json!({
                "name": "audit_ref",
                "value": {
                    "action": "replay",
                    "replayId": replay_id,
                    "runId": run_id,
                },
            }),
            engine_event_id: Some(format!("run:{run_id}:audit:replay:{replay_id}")),
            operation_id: None,
            event_source: RunEventSource::RunPlane,
            redaction_class: RunEventRedaction::Safe,
        })
        .await
    }

    pub async fn terminal_event_sequence(
        &self,
        run_id: Uuid,
        scope: &RunScope,
    ) -> Result<Option<i64>, RunStoreError> {
        let sequence = sqlx::query_scalar::<_, i64>(
            "SELECT e.sequence
             FROM agent_run_events e
             JOIN agent_runs r
               ON r.id = e.run_id
              AND r.tenant_id = e.tenant_id
              AND r.matter_id = e.matter_id
             WHERE e.run_id = $1
               AND r.tenant_id = $2
               AND r.matter_id = $3
               AND r.principal_kind = $4
               AND r.principal_id = $5
               AND r.actor_user_id IS NOT DISTINCT FROM $6
               AND e.type IN ('RUN_FINISHED', 'RUN_ERROR')
               AND e.redaction_class <> 'internal'
             ORDER BY e.sequence DESC
             LIMIT 1",
        )
        .bind(run_id)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .fetch_optional(&self.pool)
        .await?;
        Ok(sequence)
    }

    /// List persisted tool starts needed for worker recovery, including rows
    /// withheld from HTTP replay because they carry internal redaction.
    ///
    /// This method is server-internal in purpose: callers must still supply the
    /// complete persisted run scope and must never expose these rows over the
    /// public event endpoint.
    pub async fn list_recovery_tool_starts(
        &self,
        run_id: Uuid,
        scope: &RunScope,
    ) -> Result<Vec<StoredRunEvent>, RunStoreError> {
        let rows = sqlx::query(
            "SELECT e.run_id, e.tenant_id, e.matter_id, e.sequence, e.type, e.payload,
                    e.created_at, e.engine_event_id, e.operation_id, e.event_source,
                    e.redaction_class
             FROM agent_run_events e
             JOIN agent_runs r
               ON r.id = e.run_id
              AND r.tenant_id = e.tenant_id
              AND r.matter_id = e.matter_id
             WHERE e.run_id = $1
               AND r.tenant_id = $2
               AND r.matter_id = $3
               AND r.principal_kind = $4
               AND r.principal_id = $5
               AND r.actor_user_id IS NOT DISTINCT FROM $6
               AND e.type = 'TOOL_CALL_START'
             ORDER BY e.sequence",
        )
        .bind(run_id)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(row_to_event).collect()
    }

    pub async fn append(&self, event: RunEventDraft) -> Result<StoredRunEvent, RunStoreError> {
        let mut stored = self.append_batch(vec![event]).await?;
        stored
            .pop()
            .ok_or_else(|| RunStoreError::InvalidData("single event batch returned no row".into()))
    }

    pub(crate) async fn append_client_action_idempotent(
        &self,
        draft: RunEventDraft,
    ) -> Result<RunClientActionReceipt, RunStoreError> {
        validate_client_action_draft_base(&draft)?;
        let engine_event_id = draft
            .engine_event_id
            .as_deref()
            .expect("client action draft was validated");
        let mut transaction = self.pool.begin().await?;
        fetch_scoped_run_for_update(&mut transaction, draft.run_id, &draft.scope).await?;

        let existing = sqlx::query(
            "SELECT e.run_id, e.tenant_id, e.matter_id, e.sequence, e.type, e.payload,
                    e.created_at, e.engine_event_id, e.operation_id, e.event_source,
                    e.redaction_class
             FROM agent_run_events e
             JOIN agent_runs r
               ON r.id = e.run_id
              AND r.tenant_id = e.tenant_id
              AND r.matter_id = e.matter_id
             WHERE e.run_id = $1
               AND r.tenant_id = $2
               AND r.matter_id = $3
               AND r.principal_kind = $4
               AND r.principal_id = $5
               AND r.actor_user_id IS NOT DISTINCT FROM $6
               AND e.event_source = $7
               AND e.engine_event_id = $8",
        )
        .bind(draft.run_id)
        .bind(draft.scope.tenant_id.0)
        .bind(draft.scope.matter_id.0)
        .bind(&draft.scope.principal_kind)
        .bind(&draft.scope.principal_id)
        .bind(draft.scope.actor_user_id.as_ref().map(|id| id.0))
        .bind(draft.event_source.as_str())
        .bind(engine_event_id)
        .fetch_optional(&mut *transaction)
        .await?
        .map(row_to_event)
        .transpose()?;

        if let Some(existing) = existing {
            if !client_action_events_match(&existing, &draft) {
                return Err(RunStoreError::ClientActionIdConflict);
            }
            let audit_ref = existing
                .operation_id
                .as_deref()
                .ok_or_else(|| {
                    RunStoreError::InvalidData(
                        "stored client action is missing its audit reference".into(),
                    )
                })
                .and_then(|value| {
                    Uuid::parse_str(value).map_err(|error| {
                        RunStoreError::InvalidData(format!(
                            "stored client action audit reference is invalid: {error}"
                        ))
                    })
                })?;
            transaction.commit().await?;
            return Ok(RunClientActionReceipt {
                audit_ref,
                created: false,
            });
        }

        match draft
            .payload
            .get("actionType")
            .and_then(Value::as_str)
        {
            Some("continue_conversation") | Some("continue_with_context") => {
                validate_openui_conversational_action_draft(&draft)?
            }
            _ => validate_open_url_action_draft(&draft)?,
        }
        let audit_ref = Uuid::new_v4();
        let mut insert = draft;
        insert.operation_id = Some(audit_ref.to_string());
        let run_id = insert.run_id;
        append_in_transaction(&mut transaction, insert).await?;
        transaction.commit().await?;
        self.notify_run_events(run_id);
        Ok(RunClientActionReceipt {
            audit_ref,
            created: true,
        })
    }

    pub async fn append_owned(
        &self,
        event: RunEventDraft,
        worker_id: &str,
    ) -> Result<StoredRunEvent, RunStoreError> {
        let mut stored = self.append_batch_owned(vec![event], worker_id).await?;
        stored
            .pop()
            .ok_or_else(|| RunStoreError::InvalidData("single event batch returned no row".into()))
    }

    pub async fn append_batch(
        &self,
        events: Vec<RunEventDraft>,
    ) -> Result<Vec<StoredRunEvent>, RunStoreError> {
        self.append_batch_inner(events, None).await
    }

    pub async fn append_batch_owned(
        &self,
        events: Vec<RunEventDraft>,
        worker_id: &str,
    ) -> Result<Vec<StoredRunEvent>, RunStoreError> {
        validate_safe_text("worker_id", worker_id, 256)?;
        self.append_batch_inner(events, Some(worker_id)).await
    }

    pub async fn append_batch_and_dispatch_owned<T, F, Fut>(
        &self,
        events: Vec<RunEventDraft>,
        worker_id: &str,
        dispatch: F,
    ) -> Result<T, RunStoreError>
    where
        T: Send,
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        validate_safe_text("worker_id", worker_id, 256)?;
        let first = events
            .first()
            .ok_or_else(|| RunStoreError::InvalidInput("event batch must not be empty".into()))?;
        let run_id = first.run_id;
        validate_event_batch(&events)?;
        let mut fence = self.acquire_dispatch_fence(run_id).await?;
        self.append_batch_owned_on_connection(&mut fence, events, worker_id)
            .await?;
        let result = dispatch().await;
        fence.release().await?;
        Ok(result)
    }

    pub(crate) async fn append_batch_dispatch_and_complete_owned<F, Fut, C>(
        &self,
        events: Vec<RunEventDraft>,
        worker_id: &str,
        dispatch: F,
        complete: C,
    ) -> Result<ToolResult, RunStoreError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ToolResult>,
        C: FnOnce(&ToolResult) -> Result<OwnedDispatchCompletion, RunStoreError>,
    {
        validate_safe_text("worker_id", worker_id, 256)?;
        validate_event_batch(&events)?;
        let first = events
            .first()
            .ok_or_else(|| RunStoreError::InvalidInput("event batch must not be empty".into()))?;
        let run_id = first.run_id;
        let scope = first.scope.clone();
        let start = events
            .iter()
            .find(|event| event.kind == "TOOL_CALL_START")
            .ok_or_else(|| {
                RunStoreError::InvalidInput(
                    "mutating dispatch requires one TOOL_CALL_START event".into(),
                )
            })?;
        if events
            .iter()
            .filter(|event| event.kind == "TOOL_CALL_START")
            .count()
            != 1
        {
            return Err(RunStoreError::InvalidInput(
                "mutating dispatch requires exactly one TOOL_CALL_START event".into(),
            ));
        }
        let operation_id = start
            .operation_id
            .as_deref()
            .ok_or_else(|| {
                RunStoreError::InvalidInput(
                    "mutating TOOL_CALL_START is missing operation_id".into(),
                )
            })?
            .to_string();
        let tool_call_id = start
            .payload
            .get("toolCallId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RunStoreError::InvalidInput("mutating TOOL_CALL_START is missing toolCallId".into())
            })?
            .to_string();

        let mut fence = self.acquire_dispatch_fence(run_id).await?;
        let duplicate = {
            let connection = fence.connection.as_mut().ok_or_else(|| {
                RunStoreError::InvalidData("dispatch fence connection is unavailable".into())
            })?;
            let mut transaction = connection.begin().await?;
            let current = fetch_scoped_run_for_update(&mut transaction, run_id, &scope).await?;
            ensure_owned_dispatch_start(&current, worker_id)?;
            let already_claimed: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT 1
                      FROM agent_run_events
                     WHERE run_id = $1
                       AND tenant_id = $2
                       AND matter_id = $3
                       AND type = 'TOOL_CALL_START'
                       AND operation_id = $4
                )",
            )
            .bind(run_id)
            .bind(scope.tenant_id.0)
            .bind(scope.matter_id.0)
            .bind(&operation_id)
            .fetch_one(&mut *transaction)
            .await?;
            for event in events {
                append_in_transaction(&mut transaction, event).await?;
            }
            transaction.commit().await?;
            self.notify_run_events(run_id);
            already_claimed
        };

        let result = if duplicate {
            ToolResult {
                tool_call_id,
                content: serde_json::json!({
                    "error": "duplicate mutating operation was not dispatched"
                }),
                is_error: true,
            }
        } else {
            dispatch().await
        };
        let completion = complete(&result)?;
        if completion
            .events
            .iter()
            .any(|event| event.run_id != run_id || event.scope != scope)
            || completion
                .artifacts
                .iter()
                .any(|artifact| artifact.run_id != run_id || artifact.scope != scope)
        {
            return Err(RunStoreError::InvalidInput(
                "mutating dispatch completion must remain within one run scope".into(),
            ));
        }

        {
            let connection = fence.connection.as_mut().ok_or_else(|| {
                RunStoreError::InvalidData("dispatch fence connection is unavailable".into())
            })?;
            let mut transaction = connection.begin().await?;
            let current = fetch_scoped_run_for_update(&mut transaction, run_id, &scope).await?;
            ensure_owned_dispatch_completion(&current, worker_id)?;
            for event in completion.events {
                append_in_transaction(&mut transaction, event).await?;
            }
            for artifact in completion.artifacts {
                record_artifact_in_transaction(&mut transaction, artifact).await?;
            }
            transaction.commit().await?;
            self.notify_run_events(run_id);
        }

        fence.release().await?;
        Ok(result)
    }

    async fn append_batch_inner(
        &self,
        events: Vec<RunEventDraft>,
        worker_id: Option<&str>,
    ) -> Result<Vec<StoredRunEvent>, RunStoreError> {
        if events.is_empty() {
            return Ok(Vec::new());
        }

        let first = &events[0];
        if events
            .iter()
            .skip(1)
            .any(|event| event.run_id != first.run_id || event.scope != first.scope)
        {
            return Err(RunStoreError::InvalidInput(
                "event batches must remain within one run scope".into(),
            ));
        }

        loop {
            let mut transaction = self.pool.begin().await?;
            if let Some(worker_id) = worker_id {
                if !try_lock_dispatch_fence(&mut transaction, first.run_id).await? {
                    transaction.rollback().await?;
                    tokio::time::sleep(DISPATCH_FENCE_RETRY_DELAY).await;
                    continue;
                }
                let current =
                    fetch_scoped_run_for_update(&mut transaction, first.run_id, &first.scope)
                        .await?;
                ensure_owned_event_append(&current, worker_id)?;
            }
            let mut stored = Vec::with_capacity(events.len());
            for event in events.clone() {
                match append_in_transaction(&mut transaction, event).await {
                    Ok(event) => stored.push(event),
                    Err(error) => {
                        transaction.rollback().await?;
                        return Err(error);
                    }
                }
            }
            transaction.commit().await?;
            self.notify_run_events(first.run_id);
            return Ok(stored);
        }
    }

    async fn append_batch_owned_on_connection(
        &self,
        fence: &mut RunDispatchFence,
        events: Vec<RunEventDraft>,
        worker_id: &str,
    ) -> Result<Vec<StoredRunEvent>, RunStoreError> {
        let first = events
            .first()
            .ok_or_else(|| RunStoreError::InvalidInput("event batch must not be empty".into()))?;
        validate_event_batch(&events)?;
        let run_id = first.run_id;
        let connection = fence.connection.as_mut().ok_or_else(|| {
            RunStoreError::InvalidData("dispatch fence connection is unavailable".into())
        })?;
        let mut transaction = connection.begin().await?;
        let current =
            fetch_scoped_run_for_update(&mut transaction, first.run_id, &first.scope).await?;
        ensure_owned_event_append(&current, worker_id)?;

        let mut stored = Vec::with_capacity(events.len());
        for event in events {
            match append_in_transaction(&mut transaction, event).await {
                Ok(event) => stored.push(event),
                Err(error) => {
                    transaction.rollback().await?;
                    return Err(error);
                }
            }
        }
        transaction.commit().await?;
        self.notify_run_events(run_id);
        Ok(stored)
    }

    async fn acquire_dispatch_fence(
        &self,
        run_id: Uuid,
    ) -> Result<RunDispatchFence, RunStoreError> {
        loop {
            let mut acquisition = RunDispatchFenceAcquisition::new(self.pool.acquire().await?);
            let acquired: bool =
                sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1::text, 0))")
                    .bind(run_id.to_string())
                    .fetch_one(&mut **acquisition.connection_mut()?)
                    .await?;
            if acquired {
                return Ok(acquisition.confirmed_acquired(run_id));
            }
            acquisition.confirmed_unavailable();
            tokio::time::sleep(DISPATCH_FENCE_RETRY_DELAY).await;
        }
    }

    pub async fn request_cancel(&self, input: CancelRun) -> Result<RunRecord, RunStoreError> {
        validate_scope_actor(&input.scope, &input.actor)?;
        let mut transaction = self.pool.begin().await?;
        let current =
            fetch_scoped_run_for_update(&mut transaction, input.run_id, &input.scope).await?;
        let queued_cancelled = current.status == RunStatus::Queued;
        if !current.status.is_terminal() && current.status != RunStatus::Cancelling {
            let target = if current.status == RunStatus::Running {
                RunStatus::Cancelling
            } else {
                RunStatus::Cancelled
            };
            transition_status_in_transaction(&mut transaction, &current, target, None, None)
                .await?;
        }
        if !current.status.is_terminal() {
            sqlx::query(
                "UPDATE agent_runs
                 SET cancel_requested_at = COALESCE(cancel_requested_at, NOW()),
                     updated_at = NOW()
                 WHERE id = $1
                   AND tenant_id = $2
                   AND matter_id = $3
                   AND principal_kind = $4
                   AND principal_id = $5
                   AND actor_user_id IS NOT DISTINCT FROM $6",
            )
            .bind(input.run_id)
            .bind(input.scope.tenant_id.0)
            .bind(input.scope.matter_id.0)
            .bind(&input.scope.principal_kind)
            .bind(&input.scope.principal_id)
            .bind(input.scope.actor_user_id.as_ref().map(|id| id.0))
            .execute(&mut *transaction)
            .await?;
        }

        append_in_transaction(
            &mut transaction,
            audit_event(
                input.run_id,
                &input.scope,
                "cancel",
                &input.actor.subject,
                &input.actor.role,
                None,
                None,
            ),
        )
        .await?;

        let record = fetch_scoped_run(&mut transaction, input.run_id, &input.scope).await?;
        if queued_cancelled && record.status == RunStatus::Cancelled {
            append_in_transaction(&mut transaction, terminal_event(&record)).await?;
        }
        transaction.commit().await?;
        self.notify_run_events(input.run_id);
        Ok(record)
    }

    pub async fn transition_status(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        to: RunStatus,
        error_code: Option<&str>,
        raw_error_message: Option<&str>,
    ) -> Result<RunRecord, RunStoreError> {
        let mut transaction = loop {
            let mut transaction = self.pool.begin().await?;
            if try_lock_dispatch_fence(&mut transaction, run_id).await? {
                break transaction;
            }
            transaction.rollback().await?;
            tokio::time::sleep(DISPATCH_FENCE_RETRY_DELAY).await;
        };
        let current = fetch_scoped_run_for_update(&mut transaction, run_id, scope).await?;
        if current.status == to {
            transaction.commit().await?;
            return Ok(current);
        }
        transition_status_in_transaction(
            &mut transaction,
            &current,
            to,
            error_code,
            raw_error_message,
        )
        .await?;
        let record = fetch_scoped_run(&mut transaction, run_id, scope).await?;
        transaction.commit().await?;
        self.notify_run_events(run_id);
        Ok(record)
    }

    pub async fn transition_status_owned(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        lease_owner: &str,
        to: RunStatus,
        error_code: Option<&str>,
        raw_error_message: Option<&str>,
    ) -> Result<RunRecord, RunStoreError> {
        let mut transaction = loop {
            let mut transaction = self.pool.begin().await?;
            if try_lock_dispatch_fence(&mut transaction, run_id).await? {
                break transaction;
            }
            transaction.rollback().await?;
            tokio::time::sleep(DISPATCH_FENCE_RETRY_DELAY).await;
        };
        let current = fetch_scoped_run_for_update(&mut transaction, run_id, scope).await?;
        if current.lease_owner.as_deref() != Some(lease_owner) {
            return Err(RunStoreError::LeaseLost);
        }
        if current.status == to {
            transaction.commit().await?;
            return Ok(current);
        }
        transition_status_in_transaction(
            &mut transaction,
            &current,
            to,
            error_code,
            raw_error_message,
        )
        .await?;
        let record = fetch_scoped_run(&mut transaction, run_id, scope).await?;
        transaction.commit().await?;
        self.notify_run_events(run_id);
        Ok(record)
    }

    /// Atomically persist a worker-owned terminal status and terminal event.
    ///
    /// Completed runs require a committed final message boundary. The status,
    /// normalized public error fields, terminal event, and lease release share
    /// one transaction so a fenced-off worker cannot publish success or failure
    /// after another owner has taken the run.
    pub async fn finalize_owned(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        lease_owner: &str,
        to: RunStatus,
        error_code: Option<&str>,
        raw_error_message: Option<&str>,
    ) -> Result<RunRecord, RunStoreError> {
        if !to.is_terminal() {
            return Err(RunStoreError::InvalidInput(
                "finalize_owned requires a terminal status".into(),
            ));
        }

        let mut transaction = loop {
            let mut transaction = self.pool.begin().await?;
            if try_lock_dispatch_fence(&mut transaction, run_id).await? {
                break transaction;
            }
            transaction.rollback().await?;
            tokio::time::sleep(DISPATCH_FENCE_RETRY_DELAY).await;
        };
        let current = fetch_scoped_run_for_update(&mut transaction, run_id, scope).await?;
        ensure_owned_lease(&current, lease_owner)?;

        // A cancellation arriving after the worker's last poll but before the
        // terminal row lock is still a safe-boundary cancellation. Do not let
        // a completed/failed attempt overwrite that durable request.
        let terminal_status = if current.status == RunStatus::Cancelling
            && matches!(to, RunStatus::Completed | RunStatus::Failed)
        {
            RunStatus::Cancelled
        } else {
            to
        };

        if terminal_status == RunStatus::Completed {
            let has_final_text: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT 1
                      FROM agent_run_events
                     WHERE run_id = $1
                       AND tenant_id = $2
                       AND matter_id = $3
                       AND type = 'TEXT_MESSAGE_END'
                       AND redaction_class <> 'internal'
                )",
            )
            .bind(run_id)
            .bind(scope.tenant_id.0)
            .bind(scope.matter_id.0)
            .fetch_one(&mut *transaction)
            .await?;
            if !has_final_text {
                return Err(RunStoreError::InvalidData(
                    "a completed run has no committed final text event".into(),
                ));
            }
        }

        transition_status_in_transaction(
            &mut transaction,
            &current,
            terminal_status,
            error_code,
            raw_error_message,
        )
        .await?;
        let terminal = fetch_scoped_run(&mut transaction, run_id, scope).await?;
        append_in_transaction(&mut transaction, terminal_event(&terminal)).await?;

        let released = sqlx::query(
            "UPDATE agent_runs
             SET lease_owner = NULL,
                 lease_expires_at = NULL,
                 updated_at = NOW()
             WHERE id = $1
               AND tenant_id = $2
               AND matter_id = $3
               AND principal_kind = $4
               AND principal_id = $5
               AND actor_user_id IS NOT DISTINCT FROM $6
               AND lease_owner = $7",
        )
        .bind(run_id)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .bind(lease_owner)
        .execute(&mut *transaction)
        .await?;
        if released.rows_affected() != 1 {
            return Err(RunStoreError::LeaseLost);
        }

        let record = fetch_scoped_run(&mut transaction, run_id, scope).await?;
        transaction.commit().await?;
        self.notify_run_events(run_id);
        Ok(record)
    }

    /// Claim one run owned by the Pacgate execution adapter.
    ///
    /// Other engines remain queued so their adapters can apply native leases
    /// and recovery rules without this worker transiently taking their rows.
    pub async fn claim_next(
        &self,
        worker_id: &str,
        lease_ttl: Duration,
    ) -> Result<Option<RunRecord>, RunStoreError> {
        validate_safe_text("worker_id", worker_id, 256)?;
        let lease_seconds = duration_seconds(lease_ttl)?;
        let mut excluded_run_ids = Vec::<Uuid>::new();
        loop {
            let mut transaction = self.pool.begin().await?;
            let candidate: Option<Uuid> = sqlx::query_scalar(
                "SELECT id
             FROM agent_runs
             WHERE LOWER(BTRIM(engine)) = 'pacgate'
               AND (
                    status = 'queued'
                    OR (
                        status IN ('running', 'cancelling')
                        AND (lease_expires_at IS NULL OR lease_expires_at <= NOW())
                    )
                )
               AND NOT (id = ANY($1::uuid[]))
             ORDER BY created_at, id
             LIMIT 1",
            )
            .bind(&excluded_run_ids)
            .fetch_optional(&mut *transaction)
            .await?;
            let Some(run_id) = candidate else {
                transaction.commit().await?;
                return Ok(None);
            };
            if !try_lock_dispatch_fence(&mut transaction, run_id).await? {
                transaction.rollback().await?;
                excluded_run_ids.push(run_id);
                continue;
            }

            let query = format!(
                "SELECT {RUN_COLUMNS}
             FROM agent_runs
             WHERE id = $1
               AND LOWER(BTRIM(engine)) = 'pacgate'
               AND (
                    status = 'queued'
                    OR (
                        status IN ('running', 'cancelling')
                        AND (lease_expires_at IS NULL OR lease_expires_at <= NOW())
                    )
                )
             FOR UPDATE SKIP LOCKED
             LIMIT 1"
            );
            let Some(row) = sqlx::query(&query)
                .bind(run_id)
                .fetch_optional(&mut *transaction)
                .await?
            else {
                transaction.rollback().await?;
                excluded_run_ids.push(run_id);
                continue;
            };
            let current = row_to_run(row)?;
            let next_status = if current.status == RunStatus::Queued {
                RunStatus::Running
            } else {
                current.status
            };
            if current.status != next_status {
                transition_run_status(current.status, next_status)?;
            }

            sqlx::query(
                "UPDATE agent_runs
             SET status = $2,
                 lease_owner = $3,
                 lease_expires_at = NOW() + ($4 * INTERVAL '1 second'),
                 started_at = COALESCE(started_at, NOW()),
                 updated_at = NOW()
             WHERE id = $1
               AND tenant_id = $5
               AND matter_id = $6
               AND principal_kind = $7
               AND principal_id = $8
               AND actor_user_id IS NOT DISTINCT FROM $9",
            )
            .bind(current.run_id)
            .bind(next_status.as_str())
            .bind(worker_id)
            .bind(lease_seconds)
            .bind(current.tenant_id.0)
            .bind(current.matter_id.0)
            .bind(&current.principal_kind)
            .bind(&current.principal_id)
            .bind(current.actor_user_id.as_ref().map(|id| id.0))
            .execute(&mut *transaction)
            .await?;

            let record =
                fetch_scoped_run(&mut transaction, current.run_id, &current.scope()).await?;
            transaction.commit().await?;
            return Ok(Some(record));
        }
    }

    pub async fn heartbeat(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        worker_id: &str,
        lease_ttl: Duration,
    ) -> Result<bool, RunStoreError> {
        let lease_seconds = duration_seconds(lease_ttl)?;
        let mut transaction = self.pool.begin().await?;
        let result = sqlx::query(
            "UPDATE agent_runs
             SET lease_expires_at = NOW() + ($3 * INTERVAL '1 second'),
                 updated_at = NOW()
             WHERE id = $1
               AND tenant_id = $4
               AND matter_id = $5
               AND principal_kind = $6
               AND principal_id = $7
               AND actor_user_id IS NOT DISTINCT FROM $8
               AND lease_owner = $2
               AND status IN ('running', 'cancelling')",
        )
        .bind(run_id)
        .bind(worker_id)
        .bind(lease_seconds)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn release_lease(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        worker_id: &str,
    ) -> Result<bool, RunStoreError> {
        let mut transaction = loop {
            let mut transaction = self.pool.begin().await?;
            if try_lock_dispatch_fence(&mut transaction, run_id).await? {
                break transaction;
            }
            transaction.rollback().await?;
            tokio::time::sleep(DISPATCH_FENCE_RETRY_DELAY).await;
        };
        let result = sqlx::query(
            "UPDATE agent_runs
             SET lease_owner = NULL,
                 lease_expires_at = NULL,
                 updated_at = NOW()
             WHERE id = $1
               AND lease_owner = $2
               AND tenant_id = $3
               AND matter_id = $4
               AND principal_kind = $5
               AND principal_id = $6
               AND actor_user_id IS NOT DISTINCT FROM $7",
        )
        .bind(run_id)
        .bind(worker_id)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn stop_requested(
        &self,
        run_id: Uuid,
        scope: &RunScope,
    ) -> Result<bool, RunStoreError> {
        let current: Option<(String, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT status, cancel_requested_at
             FROM agent_runs
             WHERE id = $1
               AND tenant_id = $2
               AND matter_id = $3
               AND principal_kind = $4
               AND principal_id = $5
               AND actor_user_id IS NOT DISTINCT FROM $6",
        )
        .bind(run_id)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .fetch_optional(&self.pool)
        .await?;
        let Some((status, cancel_requested_at)) = current else {
            return Err(RunStoreError::NotFound);
        };
        Ok(cancel_requested_at.is_some() || RunStatus::parse(&status)?.is_cancellation_requested())
    }

    pub async fn committed_operation_result(
        &self,
        run_id: Uuid,
        scope: &RunScope,
        operation_id: &str,
        tool_call_id: &str,
    ) -> Result<Option<Value>, RunStoreError> {
        Ok(sqlx::query_scalar(
            "SELECT e.payload
             FROM agent_run_events e
             JOIN agent_runs r
               ON r.id = e.run_id
              AND r.tenant_id = e.tenant_id
              AND r.matter_id = e.matter_id
             WHERE e.run_id = $1
               AND r.tenant_id = $2
               AND r.matter_id = $3
               AND r.principal_kind = $4
               AND r.principal_id = $5
               AND r.actor_user_id IS NOT DISTINCT FROM $6
               AND e.operation_id = $7
               AND e.type = 'TOOL_CALL_END'
               AND e.payload ->> 'toolCallId' = $8
               AND e.redaction_class <> 'internal'
             ORDER BY e.sequence DESC
             LIMIT 1",
        )
        .bind(run_id)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .bind(operation_id)
        .bind(tool_call_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn record_artifact(&self, input: CreateRunArtifact) -> Result<(), RunStoreError> {
        let mut transaction = self.pool.begin().await?;
        record_artifact_in_transaction(&mut transaction, input).await?;
        transaction.commit().await?;
        Ok(())
    }
}

async fn record_artifact_in_transaction(
    transaction: &mut Transaction<'_, Postgres>,
    input: CreateRunArtifact,
) -> Result<(), RunStoreError> {
    validate_scope(&input.scope)?;
    if input.document_id.is_none() && input.artifact_uri.is_none() && input.source_ref_id.is_none() {
        return Err(RunStoreError::InvalidInput(
            "an artifact reference requires document_id, artifact_uri, or source_ref_id".into(),
        ));
    }
    validate_safe_text("purpose", &input.purpose, 128)?;
    validate_safe_text("state", &input.state, 128)?;
    if let Some(source_ref_id) = &input.source_ref_id {
        validate_safe_text("source_ref_id", source_ref_id, 512)?;
    }
    fetch_scoped_run_for_update(transaction, input.run_id, &input.scope).await?;

    if input.source_ref_id.is_some() {
        sqlx::query(
            "INSERT INTO agent_run_artifacts (
                run_id, tenant_id, matter_id, source_ref_id, document_id,
                artifact_uri, purpose, state, lineage
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (run_id, source_ref_id)
             WHERE source_ref_id IS NOT NULL
             DO NOTHING",
        )
        .bind(input.run_id)
        .bind(input.scope.tenant_id.0)
        .bind(input.scope.matter_id.0)
        .bind(&input.source_ref_id)
        .bind(input.document_id)
        .bind(&input.artifact_uri)
        .bind(&input.purpose)
        .bind(&input.state)
        .bind(&input.lineage)
        .execute(&mut **transaction)
        .await?;
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO agent_run_artifacts (
            run_id, tenant_id, matter_id, source_ref_id, document_id,
            artifact_uri, purpose, state, lineage
         ) VALUES ($1, $2, $3, NULL, $4, $5, $6, $7, $8)",
    )
    .bind(input.run_id)
    .bind(input.scope.tenant_id.0)
    .bind(input.scope.matter_id.0)
    .bind(input.document_id)
    .bind(&input.artifact_uri)
    .bind(&input.purpose)
    .bind(&input.state)
    .bind(&input.lineage)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

async fn lock_client_run_key(
    transaction: &mut Transaction<'_, Postgres>,
    scope: &RunScope,
    client_run_key: &str,
) -> Result<(), sqlx::Error> {
    let actor_user_id = scope
        .actor_user_id
        .as_ref()
        .map(|id| id.as_str())
        .unwrap_or_default();
    let lock_identity = format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
        scope.tenant_id.as_str(),
        scope.principal_kind,
        scope.principal_id,
        actor_user_id,
        client_run_key
    );
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(lock_identity)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn find_scoped_run_by_client_key(
    transaction: &mut Transaction<'_, Postgres>,
    scope: &RunScope,
    client_run_key: &str,
) -> Result<Option<RunRecord>, RunStoreError> {
    let query = format!(
        "SELECT {RUN_COLUMNS}
         FROM agent_runs
         WHERE tenant_id = $1
           AND matter_id = $2
           AND principal_kind = $3
           AND principal_id = $4
           AND actor_user_id IS NOT DISTINCT FROM $5
           AND client_run_key = $6"
    );
    let rows = sqlx::query(&query)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .bind(client_run_key)
        .fetch_all(&mut **transaction)
        .await?;
    if rows.len() > 1 {
        return Err(RunStoreError::InvalidData(
            "client_run_key was assigned to multiple run scopes".into(),
        ));
    }
    rows.into_iter().next().map(row_to_run).transpose()
}

async fn same_actor_used_key_elsewhere(
    transaction: &mut Transaction<'_, Postgres>,
    scope: &RunScope,
    client_run_key: &str,
) -> Result<bool, RunStoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1
              FROM agent_runs
             WHERE tenant_id = $1
               AND matter_id <> $2
               AND principal_kind = $3
               AND principal_id = $4
               AND actor_user_id IS NOT DISTINCT FROM $5
               AND client_run_key = $6
        )",
    )
    .bind(scope.tenant_id.0)
    .bind(scope.matter_id.0)
    .bind(&scope.principal_kind)
    .bind(&scope.principal_id)
    .bind(scope.actor_user_id.as_ref().map(|id| id.0))
    .bind(client_run_key)
    .fetch_one(&mut **transaction)
    .await?)
}

async fn fetch_scoped_run_for_update(
    transaction: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    scope: &RunScope,
) -> Result<RunRecord, RunStoreError> {
    let query = format!(
        "SELECT {RUN_COLUMNS}
         FROM agent_runs
         WHERE id = $1
           AND tenant_id = $2
           AND matter_id = $3
           AND principal_kind = $4
           AND principal_id = $5
           AND actor_user_id IS NOT DISTINCT FROM $6
         FOR UPDATE"
    );
    sqlx::query(&query)
        .bind(run_id)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .fetch_optional(&mut **transaction)
        .await?
        .map(row_to_run)
        .transpose()?
        .ok_or(RunStoreError::NotFound)
}

async fn lock_engine_run_binding(
    transaction: &mut Transaction<'_, Postgres>,
    engine: AgentEngine,
    engine_run_id: &str,
) -> Result<(), RunStoreError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(format!(
            "engine-binding:{}:{engine_run_id}",
            engine.as_str()
        ))
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn fetch_engine_run_for_update(
    transaction: &mut Transaction<'_, Postgres>,
    engine: AgentEngine,
    engine_run_id: &str,
) -> Result<Option<RunRecord>, RunStoreError> {
    let query = format!(
        "SELECT {RUN_COLUMNS}
         FROM agent_runs
         WHERE engine = $1
           AND engine_run_id = $2
         FOR UPDATE"
    );
    sqlx::query(&query)
        .bind(engine.as_str())
        .bind(engine_run_id)
        .fetch_optional(&mut **transaction)
        .await?
        .map(row_to_run)
        .transpose()
}

async fn fetch_scoped_run(
    transaction: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    scope: &RunScope,
) -> Result<RunRecord, RunStoreError> {
    let query = format!(
        "SELECT {RUN_COLUMNS}
         FROM agent_runs
         WHERE id = $1
           AND tenant_id = $2
           AND matter_id = $3
           AND principal_kind = $4
           AND principal_id = $5
           AND actor_user_id IS NOT DISTINCT FROM $6"
    );
    sqlx::query(&query)
        .bind(run_id)
        .bind(scope.tenant_id.0)
        .bind(scope.matter_id.0)
        .bind(&scope.principal_kind)
        .bind(&scope.principal_id)
        .bind(scope.actor_user_id.as_ref().map(|id| id.0))
        .fetch_optional(&mut **transaction)
        .await?
        .map(row_to_run)
        .transpose()?
        .ok_or(RunStoreError::NotFound)
}

async fn transition_status_in_transaction(
    transaction: &mut Transaction<'_, Postgres>,
    current: &RunRecord,
    to: RunStatus,
    error_code: Option<&str>,
    raw_error_message: Option<&str>,
) -> Result<(), RunStoreError> {
    transition_run_status(current.status, to)?;
    let safe_error_code = normalize_public_error_code(error_code, to);
    // Raw provider/stack/request/prompt text is intentionally never inspected
    // or persisted. The public record is selected from an allowlist only.
    let _ = raw_error_message;
    let safe_error_message = public_error_message(safe_error_code, to);

    let updated = sqlx::query(
        "UPDATE agent_runs
         SET status = $2,
             error_code = $3,
             error_message = $4,
             started_at = CASE
                 WHEN $2 = 'running' THEN COALESCE(started_at, NOW())
                 ELSE started_at
             END,
             finished_at = CASE
                 WHEN $2 IN ('completed', 'failed', 'cancelled', 'interrupted_unknown')
                 THEN NOW()
                 ELSE finished_at
             END,
             updated_at = NOW()
         WHERE id = $1
           AND status = $5
           AND tenant_id = $6
           AND matter_id = $7
           AND principal_kind = $8
           AND principal_id = $9
           AND actor_user_id IS NOT DISTINCT FROM $10",
    )
    .bind(current.run_id)
    .bind(to.as_str())
    .bind(safe_error_code)
    .bind(safe_error_message)
    .bind(current.status.as_str())
    .bind(current.tenant_id.0)
    .bind(current.matter_id.0)
    .bind(&current.principal_kind)
    .bind(&current.principal_id)
    .bind(current.actor_user_id.as_ref().map(|id| id.0))
    .execute(&mut **transaction)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(RunStoreError::NotFound);
    }
    Ok(())
}

async fn append_in_transaction(
    transaction: &mut Transaction<'_, Postgres>,
    draft: RunEventDraft,
) -> Result<StoredRunEvent, RunStoreError> {
    validate_scope(&draft.scope)?;
    validate_safe_text("event kind", &draft.kind, 128)?;
    if let Some(engine_event_id) = &draft.engine_event_id {
        validate_safe_text("engine_event_id", engine_event_id, 512)?;
    }
    if let Some(operation_id) = &draft.operation_id {
        validate_safe_text("operation_id", operation_id, 512)?;
    }

    let run = fetch_scoped_run_for_update(transaction, draft.run_id, &draft.scope).await?;

    if let Some(engine_event_id) = draft.engine_event_id.as_deref() {
        let query = format!(
            "SELECT e.run_id, e.tenant_id, e.matter_id, e.sequence, e.type, e.payload,
                    e.created_at, e.engine_event_id, e.operation_id, e.event_source,
                    e.redaction_class
             FROM agent_run_events e
             JOIN agent_runs r
               ON r.id = e.run_id
              AND r.tenant_id = e.tenant_id
              AND r.matter_id = e.matter_id
             WHERE e.run_id = $1
               AND r.tenant_id = $2
               AND r.matter_id = $3
               AND r.principal_kind = $4
               AND r.principal_id = $5
               AND r.actor_user_id IS NOT DISTINCT FROM $6
               AND e.event_source = $7
               AND e.engine_event_id = $8"
        );
        if let Some(existing) = sqlx::query(&query)
            .bind(draft.run_id)
            .bind(draft.scope.tenant_id.0)
            .bind(draft.scope.matter_id.0)
            .bind(&draft.scope.principal_kind)
            .bind(&draft.scope.principal_id)
            .bind(draft.scope.actor_user_id.as_ref().map(|id| id.0))
            .bind(draft.event_source.as_str())
            .bind(engine_event_id)
            .fetch_optional(&mut **transaction)
            .await?
        {
            let existing = row_to_event(existing)?;
            if !stored_events_match_draft(&existing, &draft) {
                return Err(RunStoreError::EventIdConflict);
            }
            project_engine_artifact_from_event(transaction, &draft, &run).await?;
            return Ok(existing);
        }
    }

    let next_sequence = run
        .last_event_sequence
        .checked_add(1)
        .ok_or_else(|| RunStoreError::InvalidData("event sequence overflow".into()))?;
    let advanced = sqlx::query(
        "UPDATE agent_runs
         SET last_event_sequence = last_event_sequence + 1,
             updated_at = NOW()
         WHERE id = $1
           AND last_event_sequence = $2
           AND tenant_id = $3
           AND matter_id = $4
           AND principal_kind = $5
           AND principal_id = $6
           AND actor_user_id IS NOT DISTINCT FROM $7",
    )
    .bind(draft.run_id)
    .bind(run.last_event_sequence)
    .bind(draft.scope.tenant_id.0)
    .bind(draft.scope.matter_id.0)
    .bind(&draft.scope.principal_kind)
    .bind(&draft.scope.principal_id)
    .bind(draft.scope.actor_user_id.as_ref().map(|id| id.0))
    .execute(&mut **transaction)
    .await?;
    if advanced.rows_affected() != 1 {
        return Err(RunStoreError::InvalidData(
            "run event sequence changed while locked".into(),
        ));
    }

    let insert_sql = format!(
        "INSERT INTO agent_run_events (
            run_id, tenant_id, matter_id, sequence, type, payload,
            engine_event_id, operation_id, event_source, redaction_class
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         RETURNING {EVENT_COLUMNS}"
    );
    let inserted = sqlx::query(&insert_sql)
        .bind(draft.run_id)
        .bind(run.tenant_id.0)
        .bind(run.matter_id.0)
        .bind(next_sequence)
        .bind(&draft.kind)
        .bind(&draft.payload)
        .bind(&draft.engine_event_id)
        .bind(&draft.operation_id)
        .bind(draft.event_source.as_str())
        .bind(draft.redaction_class.as_str())
        .fetch_one(&mut **transaction)
        .await?;
    let stored = row_to_event(inserted)?;
    project_engine_artifact_from_event(transaction, &draft, &run).await?;
    Ok(stored)
}

/// Project an engine-published `CUSTOM`/`artifact` event into
/// `agent_run_artifacts` inside the same transaction as the event insert.
///
/// Both call sites (fresh insert and replay of an existing engine event id) must
/// land here so a retry after a crash still reconciles the reference: the event
/// insert is idempotent under `engine_event_id`, and the artifact write is
/// idempotent under `(run_id, source_ref_id)`, so redelivery is a no-op.
///
/// The event payload has already passed `validate_custom_artifact`, so the
/// reference fields are format-checked; this re-checks them because the store
/// must not trust a draft that bypassed the validator.
async fn project_engine_artifact_from_event(
    transaction: &mut Transaction<'_, Postgres>,
    draft: &RunEventDraft,
    _run: &RunRecord,
) -> Result<(), RunStoreError> {
    if draft.kind != "CUSTOM" || draft.event_source != RunEventSource::Engine {
        return Ok(());
    }
    if draft.payload.get("name").and_then(serde_json::Value::as_str) != Some("artifact") {
        return Ok(());
    }
    let value: &serde_json::Map<String, serde_json::Value> = match draft.payload.get("value") {
        // External engine boundary: strict object contract.
        Some(serde_json::Value::Object(map)) => map,
        Some(_) => {
            return Err(RunStoreError::InvalidData(
                "engine artifact event value must be an object".to_string(),
            ))
        }
        // Internal direct emission: the artifact payload is the payload itself.
        None => draft.payload.as_object().ok_or_else(|| {
            RunStoreError::InvalidData(
                "engine artifact event carries no object payload".to_string(),
            )
        })?,
    };
    project_engine_artifact(transaction, &draft.scope, draft.run_id, value).await?;
    Ok(())
}

async fn project_engine_artifact(
    transaction: &mut Transaction<'_, Postgres>,
    scope: &RunScope,
    run_id: Uuid,
    value: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), RunStoreError> {
    let artifact_uri = match value.get("artifactUri") {
        Some(serde_json::Value::String(uri)) => Some(uri.clone()),
        _ => None,
    };
    let document_id = match value.get("documentId") {
        Some(serde_json::Value::String(raw)) => Some(
            Uuid::parse_str(raw).map_err(|_| {
                RunStoreError::InvalidData(
                    "engine artifact documentId is not a UUID".to_string(),
                )
            })?,
        ),
        _ => None,
    };
    let source_ref_id = match value.get("sourceRefId") {
        Some(serde_json::Value::String(raw)) => Some(raw.clone()),
        _ => None,
    };
    if document_id.is_none() && artifact_uri.is_none() && source_ref_id.is_none() {
        return Err(RunStoreError::InvalidData(
            "engine artifact event carries no reference".to_string(),
        ));
    }
    let purpose = value
        .get("purpose")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RunStoreError::InvalidData("engine artifact is missing purpose".to_string()))?
        .to_string();
    let state = value
        .get("state")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| RunStoreError::InvalidData("engine artifact is missing state".to_string()))?
        .to_string();

    // Engine artifacts are identified by source_ref_id; the unique index on
    // (run_id, source_ref_id) makes this idempotent under redelivery. Engine
    // references never invent a URI, so a missing URI stays NULL rather than a
    // fabricated virtual:// path.
    // The engine owns the payload shape; the projection preserves the reference
    // it used to bind rather than re-deriving one. The run's immutable scope is
    // the matter binding, not a matter id inside the payload.
    let lineage = serde_json::json!({
        "engine": "engine",
        "source": "engine_event",
        "sourceRefId": value.get("sourceRefId").cloned().unwrap_or(serde_json::Value::Null),
        "documentId": value.get("documentId").cloned().unwrap_or(serde_json::Value::Null),
        "artifactUri": value.get("artifactUri").cloned().unwrap_or(serde_json::Value::Null),
        "purpose": value.get("purpose").cloned().unwrap_or(serde_json::Value::Null),
        "state": value.get("state").cloned().unwrap_or(serde_json::Value::Null),
    });
    record_artifact_in_transaction(
        transaction,
        CreateRunArtifact {
            run_id,
            scope: scope.clone(),
            source_ref_id,
            document_id,
            artifact_uri,
            purpose,
            state,
            lineage,
        },
    )
    .await?;
    Ok(())
}

fn validate_event_batch(events: &[RunEventDraft]) -> Result<(), RunStoreError> {
    let first = events
        .first()
        .ok_or_else(|| RunStoreError::InvalidInput("event batch must not be empty".into()))?;
    if events
        .iter()
        .skip(1)
        .any(|event| event.run_id != first.run_id || event.scope != first.scope)
    {
        return Err(RunStoreError::InvalidInput(
            "event batches must remain within one run scope".into(),
        ));
    }
    Ok(())
}

fn validate_client_action_draft_base(event: &RunEventDraft) -> Result<(), RunStoreError> {
    validate_scope(&event.scope)?;
    validate_safe_text("event kind", &event.kind, 128)?;
    if event.kind != "CUSTOM"
        || event.event_source != RunEventSource::Client
        || event.redaction_class != RunEventRedaction::Safe
    {
        return Err(RunStoreError::InvalidInput(
            "client action metadata is invalid".into(),
        ));
    }
    let payload = event.payload.as_object().ok_or_else(|| {
        RunStoreError::InvalidInput("client action payload must be an object".into())
    })?;
    let action_id = payload
        .get("actionId")
        .and_then(Value::as_str)
        .ok_or_else(|| RunStoreError::InvalidInput("actionId must be a string".into()))?;
    validate_safe_text(
        "actionId",
        action_id,
        512usize.saturating_sub(crate::run_events::CLIENT_ACTION_ENGINE_EVENT_PREFIX.len()),
    )?;
    let engine_event_id = event
        .engine_event_id
        .as_deref()
        .ok_or_else(|| RunStoreError::InvalidInput("actionId is required".into()))?;
    if engine_event_id != crate::run_events::client_action_engine_event_id(action_id) {
        return Err(RunStoreError::InvalidInput(
            "client action event identity is outside its reserved namespace".into(),
        ));
    }
    validate_safe_text("engine_event_id", engine_event_id, 512)?;
    if event.operation_id.is_some() {
        return Err(RunStoreError::InvalidInput(
            "client actions cannot provide an audit reference".into(),
        ));
    }
    Ok(())
}

fn validate_openui_conversational_action_draft(event: &RunEventDraft) -> Result<(), RunStoreError> {
    if event.kind != "CUSTOM"
        || event.event_source != RunEventSource::Client
        || event.redaction_class != RunEventRedaction::Safe
    {
        return Err(RunStoreError::InvalidInput(
            "client action metadata is invalid".into(),
        ));
    }
    let payload = event.payload.as_object().ok_or_else(|| {
        RunStoreError::InvalidInput("client action payload must be an object".into())
    })?;
    let expected_keys = [
        "name",
        "actionId",
        "actor",
        "actionType",
        "label",
        "threadId",
        "bodySha256",
        "continuationActionId",
    ];
    if payload.len() != expected_keys.len()
        || expected_keys.iter().any(|key| !payload.contains_key(*key))
    {
        return Err(RunStoreError::InvalidInput(
            "client action payload contains unsupported fields".into(),
        ));
    }
    let required_string = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| RunStoreError::InvalidInput(format!("{key} must be a string")))
    };
    if required_string("name")? != "openui_action" {
        return Err(RunStoreError::InvalidInput(
            "conversational client action must be an openui_action".into(),
        ));
    }
    // The audit row records what the card said, not the prompt body; the
    // digest must pin the prompt that was actually continued with.
    let action_type = required_string("actionType")?;
    if !matches!(action_type, "continue_conversation" | "continue_with_context") {
        return Err(RunStoreError::InvalidInput(
            "unsupported conversational action type".into(),
        ));
    }
    let action_id = required_string("actionId")?;
    let namespaced_action_id = crate::run_events::client_action_engine_event_id(action_id);
    if event.engine_event_id.as_deref() != Some(namespaced_action_id.as_str()) {
        return Err(RunStoreError::InvalidInput(
            "actionId must match the client event identity".into(),
        ));
    }
    let continuation_action_id = required_string("continuationActionId")?;
    validate_safe_text("continuationActionId", continuation_action_id, 256)?;
    let actor = required_string("actor")?;
    validate_safe_text("actor", actor, 512)?;
    let label = required_string("label")?;
    validate_safe_text("label", label, 1024)?;
    let thread_id = required_string("threadId")?;
    validate_safe_text("threadId", thread_id, 512)?;
    let Some(digest_hex) = required_string("bodySha256")?.strip_prefix("sha256:") else {
        return Err(RunStoreError::InvalidInput(
            "client action body digest is invalid".into(),
        ));
    };
    if digest_hex.len() != 64
        || !digest_hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(RunStoreError::InvalidInput(
            "client action body digest is invalid".into(),
        ));
    }
    Ok(())
}

fn validate_open_url_action_draft(event: &RunEventDraft) -> Result<(), RunStoreError> {
    if event.kind != "CUSTOM"
        || event.event_source != RunEventSource::Client
        || event.redaction_class != RunEventRedaction::Safe
    {
        return Err(RunStoreError::InvalidInput(
            "client action metadata is invalid".into(),
        ));
    }
    let payload = event.payload.as_object().ok_or_else(|| {
        RunStoreError::InvalidInput("client action payload must be an object".into())
    })?;
    let expected_keys = [
        "name",
        "actionId",
        "actor",
        "actionType",
        "origin",
        "path",
        "urlDigest",
    ];
    if payload.len() != expected_keys.len()
        || expected_keys.iter().any(|key| !payload.contains_key(*key))
    {
        return Err(RunStoreError::InvalidInput(
            "client action payload contains unsupported fields".into(),
        ));
    }
    let required_string = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| RunStoreError::InvalidInput(format!("{key} must be a string")))
    };
    if required_string("name")? != "openui_action" || required_string("actionType")? != "open_url" {
        return Err(RunStoreError::InvalidInput(
            "only open_url actions are supported".into(),
        ));
    }
    let action_id = required_string("actionId")?;
    let namespaced_action_id = crate::run_events::client_action_engine_event_id(action_id);
    if event.engine_event_id.as_deref() != Some(namespaced_action_id.as_str()) {
        return Err(RunStoreError::InvalidInput(
            "actionId must match the client event identity".into(),
        ));
    }
    let actor = required_string("actor")?;
    let origin = required_string("origin")?;
    let path = required_string("path")?;
    let url_digest = required_string("urlDigest")?;
    validate_safe_text("actor", actor, 512)?;
    validate_safe_text("origin", origin, 2048)?;
    validate_safe_text("path", path, 8192)?;
    if !(origin.starts_with("http://") || origin.starts_with("https://"))
        || origin.contains(['?', '#'])
        || !path.starts_with('/')
        || path.contains(['?', '#'])
    {
        return Err(RunStoreError::InvalidInput(
            "client action origin or path is unsafe".into(),
        ));
    }
    let Some(digest_hex) = url_digest.strip_prefix("sha256:") else {
        return Err(RunStoreError::InvalidInput(
            "client action URL digest is invalid".into(),
        ));
    };
    if digest_hex.len() != 64
        || !digest_hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(RunStoreError::InvalidInput(
            "client action URL digest is invalid".into(),
        ));
    }
    Ok(())
}

fn stored_events_match_draft(existing: &StoredRunEvent, draft: &RunEventDraft) -> bool {
    existing.kind == draft.kind
        && existing.payload == draft.payload
        && existing.engine_event_id == draft.engine_event_id
        && existing.operation_id == draft.operation_id
        && existing.event_source == draft.event_source
        && existing.redaction_class == draft.redaction_class
}

fn client_action_events_match(existing: &StoredRunEvent, draft: &RunEventDraft) -> bool {
    existing.kind == draft.kind
        && existing.payload == draft.payload
        && existing.engine_event_id == draft.engine_event_id
        && existing.event_source == draft.event_source
        && existing.redaction_class == draft.redaction_class
}

async fn try_lock_dispatch_fence(
    transaction: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(run_id.to_string())
        .fetch_one(&mut **transaction)
        .await
}

fn ensure_owned_lease(current: &RunRecord, worker_id: &str) -> Result<(), RunStoreError> {
    if current.lease_owner.as_deref() != Some(worker_id)
        || current
            .lease_expires_at
            .map(|expires_at| expires_at <= Utc::now())
            .unwrap_or(true)
    {
        return Err(RunStoreError::LeaseLost);
    }
    Ok(())
}

fn ensure_owned_event_append(current: &RunRecord, worker_id: &str) -> Result<(), RunStoreError> {
    ensure_owned_lease(current, worker_id)?;
    if current.cancel_requested_at.is_some() {
        return Err(RunStoreError::CancellationRequested);
    }
    match current.status {
        RunStatus::Running => Ok(()),
        RunStatus::Cancelling | RunStatus::Cancelled => Err(RunStoreError::CancellationRequested),
        status => Err(RunStoreError::Inactive(status.as_str().to_string())),
    }
}

fn ensure_owned_dispatch_start(current: &RunRecord, worker_id: &str) -> Result<(), RunStoreError> {
    ensure_owned_event_append(current, worker_id)
}

fn ensure_owned_dispatch_completion(
    current: &RunRecord,
    worker_id: &str,
) -> Result<(), RunStoreError> {
    if current.lease_owner.as_deref() != Some(worker_id) {
        return Err(RunStoreError::LeaseLost);
    }
    match current.status {
        RunStatus::Running | RunStatus::Cancelling => Ok(()),
        RunStatus::Cancelled => Err(RunStoreError::CancellationRequested),
        status => Err(RunStoreError::Inactive(status.as_str().to_string())),
    }
}

fn terminal_event(run: &RunRecord) -> RunEventDraft {
    RunEventDraft {
        run_id: run.run_id,
        scope: run.scope(),
        kind: if run.status == RunStatus::Completed {
            "RUN_FINISHED".to_string()
        } else {
            "RUN_ERROR".to_string()
        },
        payload: serde_json::json!({
            "runId": run.run_id,
            "threadId": run.thread_id,
            "status": run.status.as_str(),
            "code": run.error_code,
            "message": run.error_message,
        }),
        engine_event_id: Some(format!(
            "run:{}:terminal:{}",
            run.run_id,
            run.status.as_str()
        )),
        operation_id: None,
        event_source: RunEventSource::RunPlane,
        redaction_class: RunEventRedaction::Safe,
    }
}

fn audit_event(
    run_id: Uuid,
    scope: &RunScope,
    action: &str,
    actor_subject: &str,
    actor_role: &str,
    parent_run_id: Option<Uuid>,
    action_id: Option<&str>,
) -> RunEventDraft {
    let mut value = serde_json::json!({
        "action": action,
        "actorSubject": actor_subject,
        "actorRole": actor_role,
        "runId": run_id,
    });
    if let Some(parent_run_id) = parent_run_id {
        value["parentRunId"] = serde_json::json!(parent_run_id);
    }
    if let Some(action_id) = action_id {
        value["actionId"] = serde_json::json!(action_id);
    }

    RunEventDraft {
        run_id,
        scope: scope.clone(),
        kind: "CUSTOM".to_string(),
        payload: serde_json::json!({
            "name": "audit_ref",
            "value": value,
        }),
        engine_event_id: Some(format!("run:{run_id}:audit:{action}")),
        operation_id: None,
        event_source: RunEventSource::RunPlane,
        redaction_class: RunEventRedaction::Safe,
    }
}

fn row_to_run(row: sqlx::postgres::PgRow) -> Result<RunRecord, RunStoreError> {
    let status: String = row
        .try_get("status")
        .map_err(|e| RunStoreError::InvalidData(e.to_string()))?;
    let status = RunStatus::parse(&status)?;
    let stored_error_code: Option<String> = row
        .try_get("error_code")
        .map_err(|e| RunStoreError::InvalidData(e.to_string()))?;
    let error_code =
        normalize_public_error_code(stored_error_code.as_deref(), status).map(str::to_string);
    let public_error_message =
        public_error_message(error_code.as_deref(), status).map(str::to_string);
    Ok(RunRecord {
        run_id: row
            .try_get::<Uuid, _>("id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        tenant_id: TenantId(
            row.try_get("tenant_id")
                .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        ),
        matter_id: MatterId(
            row.try_get("matter_id")
                .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        ),
        principal_kind: row
            .try_get("principal_kind")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        principal_id: row
            .try_get("principal_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        actor_user_id: row
            .try_get::<Option<Uuid>, _>("actor_user_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?
            .map(UserId),
        thread_id: row
            .try_get("thread_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        parent_run_id: row
            .try_get("parent_run_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        client_run_key: row
            .try_get("client_run_key")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        engine: row
            .try_get("engine")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        engine_run_id: row
            .try_get("engine_run_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        engine_checkpoint_id: row
            .try_get("engine_checkpoint_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        engine_receipt_id: row
            .try_get("engine_receipt_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        authority_source: row
            .try_get("authority_source")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        status,
        engine_status: row
            .try_get("engine_status")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        model_id: row
            .try_get("model_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        input_event_id: row
            .try_get("input_event_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        input_payload: row
            .try_get("input_payload")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        dispatch_context: row
            .try_get("dispatch_context")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        lease_owner: row
            .try_get("lease_owner")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        lease_expires_at: row
            .try_get("lease_expires_at")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        cancel_requested_at: row
            .try_get("cancel_requested_at")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        last_event_sequence: row
            .try_get("last_event_sequence")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        error_code,
        error_message: public_error_message,
        created_at: row
            .try_get("created_at")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        started_at: row
            .try_get("started_at")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        finished_at: row
            .try_get("finished_at")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        events_pruned_at: row
            .try_get("events_pruned_at")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        events_pruned_through_sequence: row
            .try_get("events_pruned_through_sequence")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
    })
}

fn row_to_event(row: sqlx::postgres::PgRow) -> Result<StoredRunEvent, RunStoreError> {
    let event_source: String = row
        .try_get("event_source")
        .map_err(|e| RunStoreError::InvalidData(e.to_string()))?;
    let redaction_class: String = row
        .try_get("redaction_class")
        .map_err(|e| RunStoreError::InvalidData(e.to_string()))?;
    Ok(StoredRunEvent {
        run_id: row
            .try_get("run_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        tenant_id: TenantId(
            row.try_get("tenant_id")
                .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        ),
        matter_id: MatterId(
            row.try_get("matter_id")
                .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        ),
        sequence: row
            .try_get("sequence")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        kind: row
            .try_get("type")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        payload: row
            .try_get("payload")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        created_at: row
            .try_get("created_at")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        engine_event_id: row
            .try_get("engine_event_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        operation_id: row
            .try_get("operation_id")
            .map_err(|e| RunStoreError::InvalidData(e.to_string()))?,
        event_source: match event_source.as_str() {
            "engine" => RunEventSource::Engine,
            "run_plane" => RunEventSource::RunPlane,
            "client" => RunEventSource::Client,
            other => {
                return Err(RunStoreError::InvalidData(format!(
                    "unknown event source: {other}"
                )))
            }
        },
        redaction_class: match redaction_class.as_str() {
            "safe" => RunEventRedaction::Safe,
            "sanitized" => RunEventRedaction::Sanitized,
            "internal" => RunEventRedaction::Internal,
            other => {
                return Err(RunStoreError::InvalidData(format!(
                    "unknown redaction class: {other}"
                )))
            }
        },
    })
}

fn authority_for_engine(engine: &str) -> &str {
    match engine.trim().to_ascii_lowercase().as_str() {
        "deerflow" => "deerflow",
        "qm" => "qm",
        _ => "pacgate",
    }
}

fn validate_scope(scope: &RunScope) -> Result<(), RunStoreError> {
    validate_safe_text("principal_id", &scope.principal_id, 512)?;
    validate_safe_text("principal_kind", &scope.principal_kind, 64)?;
    if scope.actor_user_id.is_none() {
        return Err(RunStoreError::InvalidInput(
            "actor_user_id is required for a durable run identity".into(),
        ));
    }
    Ok(())
}

fn validate_scope_actor(
    scope: &RunScope,
    actor: &crate::run_types::RunActor,
) -> Result<(), RunStoreError> {
    validate_scope(scope)?;
    validate_safe_text("principal_id", &actor.principal_id, 512)?;
    validate_safe_text("principal_kind", &actor.principal_kind, 64)?;
    validate_safe_text("actor_subject", &actor.subject, 512)?;
    validate_safe_text("actor_role", &actor.role, 128)?;
    if scope.principal_kind != actor.principal_kind
        || scope.principal_id != actor.principal_id
        || scope.actor_user_id != actor.actor_user_id
    {
        return Err(RunStoreError::InvalidInput(
            "run scope does not match the acting principal".into(),
        ));
    }
    Ok(())
}

fn validate_safe_text(label: &str, value: &str, max_bytes: usize) -> Result<(), RunStoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(RunStoreError::InvalidInput(format!(
            "{label} must not be empty"
        )));
    }
    if value.len() > max_bytes {
        return Err(RunStoreError::InvalidInput(format!("{label} is too long")));
    }
    if value.chars().any(char::is_control) {
        return Err(RunStoreError::InvalidInput(format!(
            "{label} contains control characters"
        )));
    }
    Ok(())
}

fn validate_optional_safe_text(
    label: &str,
    value: Option<&str>,
    max_bytes: usize,
) -> Result<(), RunStoreError> {
    if let Some(value) = value {
        validate_safe_text(label, value, max_bytes)?;
    }
    Ok(())
}

/// Map a native DeerFlow status onto the Pacgate public status graph.
/// Returns `None` for unrecognized values so callers can reject them.
fn map_engine_status(status: &str) -> Option<RunStatus> {
    match status {
        "pending" => Some(RunStatus::Queued),
        "running" => Some(RunStatus::Running),
        "success" => Some(RunStatus::Completed),
        "error" => Some(RunStatus::Failed),
        "interrupted" => Some(RunStatus::Cancelled),
        "interrupted_unknown" => Some(RunStatus::InterruptedUnknown),
        _ => None,
    }
}

/// Deterministic identity for the `source_mismatch` audit event so a replayed
/// snapshot re-emits the same event id and is de-duplicated by the store.
fn mismatch_event_id(state_event_id: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(state_event_id.as_bytes());
    format!("run-plane:source-mismatch:{:x}", digest.finalize())
}

fn engine_state_event_id(
    run_id: Uuid,
    input: &EngineStateInput,
    cancel_acknowledgement: bool,
    safe_error_code: Option<&str>,
    safe_error_message: Option<&str>,
) -> Result<String, RunStoreError> {
    let serialized = serde_json::to_vec(&serde_json::json!({
        "status": input.status,
        "checkpointId": input.checkpoint_id,
        "leaseOwner": input.lease_owner,
        "receiptId": input.receipt_id,
        "errorCode": safe_error_code,
        "errorMessage": safe_error_message,
    }))
    .map_err(|error| {
        RunStoreError::InvalidInput(format!("engine state could not be serialized: {error}"))
    })?;
    let mut digest = Sha256::new();
    digest.update(serialized);
    let prefix = if cancel_acknowledgement {
        "engine-cancel-ack"
    } else {
        "engine-state"
    };
    Ok(format!(
        "run-plane:{prefix}:{run_id}:{:x}",
        digest.finalize()
    ))
}

fn validate_replay_id(value: &str) -> Result<(), RunStoreError> {
    validate_safe_text("replay_id", value, 128)?;
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':' | '/'))
    {
        return Err(RunStoreError::InvalidInput(
            "replay_id contains characters that are not safe for an idempotency key".into(),
        ));
    }
    Ok(())
}

fn normalize_public_error_code(
    error_code: Option<&str>,
    status: RunStatus,
) -> Option<&'static str> {
    match status {
        RunStatus::Cancelled => Some("cancelled"),
        RunStatus::InterruptedUnknown => Some("interrupted_unknown"),
        RunStatus::Failed => Some(match error_code {
            Some("model_error") => "model_error",
            Some("tool_error") => "tool_error",
            Some("journal_unavailable") => "journal_unavailable",
            Some("lease_lost") => "lease_lost",
            Some("run_timeout") => "run_timeout",
            Some("internal_error") => "internal_error",
            _ => "internal_error",
        }),
        _ => None,
    }
}

fn public_error_message(error_code: Option<&str>, status: RunStatus) -> Option<&'static str> {
    match status {
        RunStatus::Cancelled => Some("Run cancelled."),
        RunStatus::InterruptedUnknown => {
            Some("The run was interrupted; the outcome of in-flight work could not be determined.")
        }
        RunStatus::Failed => Some(match error_code {
            Some("model_error") => "The model provider could not complete the run.",
            Some("tool_error") => "A tool could not complete the run.",
            Some("journal_unavailable") => "The run could not persist required execution state.",
            Some("lease_lost") => "The run worker no longer owns the execution lease.",
            Some("run_timeout") => "The run exceeded its allowed execution time.",
            _ => "The run failed.",
        }),
        _ => None,
    }
}

fn duration_seconds(duration: Duration) -> Result<i64, RunStoreError> {
    let seconds = duration.as_secs().min(i64::MAX as u64);
    if seconds == 0 {
        return Err(RunStoreError::InvalidInput(
            "lease duration must be at least one second".into(),
        ));
    }
    Ok(seconds as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_run_statuses_are_immutable() {
        for from in [
            RunStatus::Completed,
            RunStatus::Failed,
            RunStatus::Cancelled,
            RunStatus::InterruptedUnknown,
        ] {
            for to in RunStatus::ALL {
                assert!(transition_run_status(from, to).is_err());
            }
        }
    }

    #[test]
    fn cancellation_can_be_requested_before_a_worker_claims_the_run() {
        assert_eq!(
            transition_run_status(RunStatus::Queued, RunStatus::Cancelled).expect("cancel queued"),
            RunStatus::Cancelled
        );
    }

    #[test]
    fn client_action_type_changes_do_not_reuse_an_audit_reference() {
        let run_id = Uuid::new_v4();
        let scope = RunScope {
            tenant_id: TenantId(Uuid::new_v4()),
            matter_id: MatterId(Uuid::new_v4()),
            principal_kind: "user".to_string(),
            principal_id: Uuid::new_v4().to_string(),
            actor_user_id: Some(UserId(Uuid::new_v4())),
        };
        let payload = serde_json::json!({
            "name": "openui_action",
            "actionId": "stable-action",
            "actor": scope.principal_id.clone(),
            "actionType": "open_url",
            "origin": "https://example.test",
            "path": "/matter/123",
            "urlDigest": format!("sha256:{}", "a".repeat(64)),
        });
        let draft = RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "CUSTOM".to_string(),
            payload: payload.clone(),
            engine_event_id: Some("stable-action".to_string()),
            operation_id: None,
            event_source: RunEventSource::Client,
            redaction_class: RunEventRedaction::Safe,
        };
        let existing = StoredRunEvent {
            run_id,
            tenant_id: scope.tenant_id,
            matter_id: scope.matter_id,
            sequence: 2,
            kind: draft.kind.clone(),
            payload,
            created_at: Utc::now(),
            engine_event_id: draft.engine_event_id.clone(),
            operation_id: Some(Uuid::new_v4().to_string()),
            event_source: draft.event_source,
            redaction_class: draft.redaction_class,
        };
        let mut different_type = draft.clone();
        different_type.payload["actionType"] = serde_json::json!("open_panel");

        assert!(client_action_events_match(&existing, &draft));
        assert!(!client_action_events_match(&existing, &different_type));
    }
}
