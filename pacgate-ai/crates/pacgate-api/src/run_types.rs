use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use pacgate_core::{MatterId, TenantId, UserId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentEngine {
    Pacgate,
    Deerflow,
    Qm,
}

impl AgentEngine {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pacgate => "pacgate",
            Self::Deerflow => "deerflow",
            Self::Qm => "qm",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pacgate" => Some(Self::Pacgate),
            "deerflow" => Some(Self::Deerflow),
            "qm" => Some(Self::Qm),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineRunRegistration {
    pub engine: AgentEngine,
    pub engine_run_id: String,
    pub thread_id: String,
    pub matter_id: MatterId,
    #[serde(default)]
    pub parent_run_id: Option<Uuid>,
    #[serde(default)]
    pub continuation_action_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub checkpoint_id: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineRunResponse {
    pub run_id: Uuid,
    pub engine: AgentEngine,
    pub engine_run_id: String,
    pub authority_source: String,
    pub status: RunStatus,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineEventInput {
    pub engine_event_id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default)]
    pub operation_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineEventBatch {
    pub events: Vec<EngineEventInput>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineStateInput {
    pub status: String,
    #[serde(default)]
    pub checkpoint_id: Option<String>,
    #[serde(default)]
    pub lease_owner: Option<String>,
    #[serde(default)]
    pub receipt_id: Option<String>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStateResponse {
    pub public_status: RunStatus,
    pub engine_status: String,
    pub checkpoint_id: Option<String>,
    pub mismatch_recorded: bool,
}

/// Internal projection of an engine-state observation. `mismatch_recorded` is
/// true when the engine-observed status disagrees with the public status the
/// run plane held before this observation and had to be overridden.
#[derive(Clone, Debug)]
pub struct EngineStateProjection {
    pub record: RunRecord,
    pub mismatch_recorded: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRunInput {
    pub thread_id: String,
    pub client_run_key: String,
    pub engine: String,
    pub matter_id: String,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub forwarded_props: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRunResponse {
    pub run_id: Uuid,
    pub thread_id: String,
    pub status: RunStatus,
    pub events_url: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContinueRunInput {
    pub thread_id: String,
    pub action_id: String,
    #[serde(default)]
    pub action_payload: Value,
    pub client_run_key: String,
    #[serde(default)]
    pub matter_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelRunResponse {
    pub run_id: Uuid,
    pub status: RunStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
    InterruptedUnknown,
}

impl RunStatus {
    pub const ALL: [Self; 7] = [
        Self::Queued,
        Self::Running,
        Self::Cancelling,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
        Self::InterruptedUnknown,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::InterruptedUnknown => "interrupted_unknown",
        }
    }

    pub fn parse(value: &str) -> Result<Self, RunTransitionError> {
        match value {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "cancelling" => Ok(Self::Cancelling),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "interrupted_unknown" => Ok(Self::InterruptedUnknown),
            other => Err(RunTransitionError::UnknownStatus(other.to_string())),
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::InterruptedUnknown
        )
    }

    pub const fn is_cancellation_requested(self) -> bool {
        matches!(self, Self::Cancelling | Self::Cancelled)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RunTransitionError {
    #[error("unknown run status: {0}")]
    UnknownStatus(String),
    #[error("run status cannot transition from {from:?} to {to:?}")]
    InvalidTransition { from: RunStatus, to: RunStatus },
}

/// The only place allowed to decide whether a run status may change.
pub fn transition_run_status(
    from: RunStatus,
    to: RunStatus,
) -> Result<RunStatus, RunTransitionError> {
    if from == to && !from.is_terminal() {
        return Ok(to);
    }

    let allowed = matches!(
        (from, to),
        (RunStatus::Queued, RunStatus::Running)
            | (RunStatus::Queued, RunStatus::Cancelling)
            | (RunStatus::Queued, RunStatus::Cancelled)
            | (RunStatus::Running, RunStatus::Cancelling)
            | (RunStatus::Running, RunStatus::Completed)
            | (RunStatus::Running, RunStatus::Failed)
            | (RunStatus::Running, RunStatus::Cancelled)
            | (RunStatus::Running, RunStatus::InterruptedUnknown)
            | (RunStatus::Cancelling, RunStatus::Cancelled)
            | (RunStatus::Cancelling, RunStatus::Failed)
            | (RunStatus::Cancelling, RunStatus::InterruptedUnknown)
    );

    if allowed {
        Ok(to)
    } else {
        Err(RunTransitionError::InvalidTransition { from, to })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunScope {
    pub tenant_id: TenantId,
    pub matter_id: MatterId,
    pub principal_kind: String,
    pub principal_id: String,
    pub actor_user_id: Option<UserId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunActor {
    pub principal_id: String,
    pub principal_kind: String,
    pub actor_user_id: Option<UserId>,
    pub subject: String,
    pub role: String,
}

#[derive(Clone, Debug)]
pub struct CreateRun {
    pub scope: RunScope,
    pub actor: RunActor,
    pub thread_id: String,
    pub client_run_key: String,
    pub engine: String,
    pub model_id: Option<String>,
    pub input: Value,
    pub forwarded_props: Value,
}

#[derive(Clone, Debug)]
pub struct ContinueRun {
    pub parent_run_id: Uuid,
    pub scope: RunScope,
    pub actor: RunActor,
    pub thread_id: String,
    pub action_id: String,
    pub action_payload: Value,
    pub client_run_key: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CancelRun {
    pub run_id: Uuid,
    pub scope: RunScope,
    pub actor: RunActor,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub run_id: Uuid,
    pub tenant_id: TenantId,
    pub matter_id: MatterId,
    pub principal_kind: String,
    pub principal_id: String,
    pub actor_user_id: Option<UserId>,
    pub thread_id: String,
    pub parent_run_id: Option<Uuid>,
    pub client_run_key: Option<String>,
    pub engine: String,
    pub engine_run_id: Option<String>,
    pub engine_checkpoint_id: Option<String>,
    pub authority_source: String,
    pub status: RunStatus,
    pub engine_status: Option<String>,
    pub model_id: Option<String>,
    pub input_event_id: Option<String>,
    #[serde(skip_serializing)]
    pub input_payload: Value,
    #[serde(skip_serializing)]
    pub dispatch_context: Value,
    pub lease_owner: Option<String>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing)]
    pub cancel_requested_at: Option<DateTime<Utc>>,
    pub last_event_sequence: i64,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    #[serde(skip_serializing)]
    pub engine_receipt_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub events_pruned_at: Option<DateTime<Utc>>,
    #[serde(skip)]
    pub events_pruned_through_sequence: i64,
    pub updated_at: DateTime<Utc>,
}

impl RunRecord {
    pub fn response(&self) -> CreateRunResponse {
        CreateRunResponse {
            run_id: self.run_id,
            thread_id: self.thread_id.clone(),
            status: self.status,
            events_url: format!("/api/runs/{}/events", self.run_id),
        }
    }

    pub fn scope(&self) -> RunScope {
        RunScope {
            tenant_id: self.tenant_id.clone(),
            matter_id: self.matter_id.clone(),
            principal_kind: self.principal_kind.clone(),
            principal_id: self.principal_id.clone(),
            actor_user_id: self.actor_user_id.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunEventSource {
    Engine,
    RunPlane,
    Client,
}

impl RunEventSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Engine => "engine",
            Self::RunPlane => "run_plane",
            Self::Client => "client",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunEventRedaction {
    Safe,
    Sanitized,
    Internal,
}

impl RunEventRedaction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Sanitized => "sanitized",
            Self::Internal => "internal",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RunEventDraft {
    pub run_id: Uuid,
    pub scope: RunScope,
    pub kind: String,
    pub payload: Value,
    pub engine_event_id: Option<String>,
    pub operation_id: Option<String>,
    pub event_source: RunEventSource,
    pub redaction_class: RunEventRedaction,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredRunEvent {
    pub run_id: Uuid,
    pub tenant_id: TenantId,
    pub matter_id: MatterId,
    pub sequence: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
    pub engine_event_id: Option<String>,
    pub operation_id: Option<String>,
    pub event_source: RunEventSource,
    pub redaction_class: RunEventRedaction,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunArtifactReference {
    pub run_id: Uuid,
    pub tenant_id: TenantId,
    pub matter_id: MatterId,
    pub source_ref_id: Option<String>,
    pub document_id: Option<Uuid>,
    pub artifact_uri: Option<String>,
    pub purpose: String,
    pub state: String,
    pub lineage: Value,
}

#[derive(Clone, Debug)]
pub struct CreateRunArtifact {
    pub run_id: Uuid,
    pub scope: RunScope,
    pub source_ref_id: Option<String>,
    pub document_id: Option<Uuid>,
    pub artifact_uri: Option<String>,
    pub purpose: String,
    pub state: String,
    pub lineage: Value,
}
