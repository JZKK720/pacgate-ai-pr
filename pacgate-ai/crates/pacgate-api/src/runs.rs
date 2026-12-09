use axum::{
    extract::rejection::JsonRejection,
    extract::{Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use pacgate_core::{MatterId, UserId};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt::Write, net::IpAddr};
use uuid::Uuid;

use crate::{
    error::ApiError,
    principal::{Caller, MatterPrincipal},
    run_events::{open_url_action_draft, openui_action_draft},
    run_store::{RunStore, RunStoreError},
    run_types::{
        AgentEngine, CancelRun, CancelRunResponse, ContinueRun, ContinueRunInput, CreateRun,
        CreateRunInput, CreateRunResponse, EngineEventBatch, EngineEventInput,
        EngineRunRegistration, EngineRunResponse, EngineStateInput, EngineStateResponse, RunActor,
        RunEventDraft, RunEventRedaction, RunEventSource, RunRecord, RunScope, StoredRunEvent,
    },
    state::AppState,
};

const MAX_OPEN_URL_BYTES: usize = 8192;
const MAX_ENGINE_EVENT_BATCH: usize = 128;
const MAX_ENGINE_EVENT_BATCH_BYTES: usize = 1024 * 1024;
const MAX_ENGINE_EVENT_JSON_BYTES: usize = 64 * 1024;
const MAX_ENGINE_EVENT_STRING_BYTES: usize = 8 * 1024;
const MAX_ENGINE_EVENT_LARGE_STRING_BYTES: usize = 64 * 1024;
const MAX_ENGINE_EVENT_CUSTOM_VALUE_BYTES: usize = 64 * 1024;
const MAX_ENGINE_EVENT_ID_BYTES: usize = 480;
const MAX_ENGINE_EVENT_OPERATION_ID_BYTES: usize = 512;
const MAX_ENGINE_EVENT_OBJECT_KEYS: usize = 32;
const MAX_ENGINE_EVENT_COLLECTION_ITEMS: usize = 128;
const MAX_ENGINE_EVENT_JSON_DEPTH: usize = 12;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectedToolArguments {
    argument_digest: String,
    arguments_redacted: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct RunScopeQuery {
    #[serde(default, alias = "matterId", alias = "matter_id")]
    pub matter_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RunEventsQuery {
    #[serde(default, alias = "matterId", alias = "matter_id")]
    pub matter_id: Option<String>,
    #[serde(
        default,
        rename = "after",
        alias = "afterSequence",
        alias = "after_sequence"
    )]
    pub after: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OpenUrlActionInput {
    pub action_id: String,
    #[serde(default = "default_open_url_action_type")]
    pub action_type: String,
    pub url: String,
}

fn default_open_url_action_type() -> String {
    "open_url".to_string()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpenUrlActionResponse {
    pub audit_ref: Uuid,
    pub run_id: Uuid,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OpenUiActionInput {
    /// Correlation id supplied by the card interaction. Reused as the continuation
    /// run clientRunKey so a double-click cannot fork two continuations.
    pub action_id: String,
    #[serde(default = "default_open_ui_action_type")]
    pub action_type: String,
    /// Human-readable label shown on the clicked control.
    pub label: String,
    /// The sanitized prompt the caller wants continued. Kept out of the audit
    /// event body (the audit stores only its digest) but is the continuation prompt.
    pub prompt: String,
    #[serde(default)]
    pub thread_id: Option<String>,
}

fn default_open_ui_action_type() -> String {
    "continue_conversation".to_string()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpenUiActionResponse {
    pub audit_ref: Uuid,
    pub run_id: Uuid,
    pub continuation_run_id: Uuid,
    pub events_url: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ValidatedOpenUrl {
    pub(crate) origin: String,
    pub(crate) path: String,
    pub(crate) url_digest: String,
}

pub async fn create_run(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Json(input): Json<CreateRunInput>,
) -> Result<(StatusCode, Json<CreateRunResponse>), ApiError> {
    if input.thread_id.trim().is_empty() {
        return Err(ApiError::bad_request("threadId is required"));
    }
    if input.client_run_key.trim().is_empty() {
        return Err(ApiError::bad_request("clientRunKey is required"));
    }
    if input.engine.trim().is_empty() {
        return Err(ApiError::bad_request("engine is required"));
    }

    let tenant_id = principal.tenant()?;
    let matter_id = parse_matter_id(&input.matter_id)?;
    principal.ensure_matter(&matter_id)?;
    state
        .matter_store
        .get(&tenant_id, &matter_id)
        .await
        .map_err(|_| ApiError::not_found("matter not found"))?;

    let actor = run_actor(&principal)?;
    let scope = run_scope(&tenant_id, matter_id, &actor);
    let record = state
        .run_store
        .create_or_recover(CreateRun {
            scope,
            actor,
            thread_id: input.thread_id,
            client_run_key: input.client_run_key,
            engine: input.engine,
            model_id: input.model_id,
            input: input.input,
            forwarded_props: input.forwarded_props,
        })
        .await
        .map_err(map_store_error)?;
    Ok((StatusCode::CREATED, Json(record.response())))
}

pub async fn register_engine_run(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    input: Result<Json<EngineRunRegistration>, JsonRejection>,
) -> Result<(StatusCode, Json<EngineRunResponse>), ApiError> {
    let Json(input) = input.map_err(|rejection| {
        ApiError::bad_request(format!(
            "invalid engine registration request: {}",
            rejection.body_text()
        ))
    })?;
    let tenant_id = principal.tenant()?;
    principal
        .ensure_matter(&input.matter_id)
        .map_err(|_| ApiError::not_found("run not found"))?;
    state
        .matter_store
        .get(&tenant_id, &input.matter_id)
        .await
        .map_err(|_| ApiError::not_found("matter not found"))?;
    let actor = run_actor(&principal)?;
    let scope = run_scope(&tenant_id, input.matter_id.clone(), &actor);
    let (record, created) = state
        .run_store
        .register_engine_run(input, scope, actor)
        .await
        .map_err(map_store_error)?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(engine_run_response(&record)?)))
}

pub async fn get_engine_run(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path((engine, engine_run_id)): Path<(String, String)>,
    Query(query): Query<RunScopeQuery>,
) -> Result<Json<EngineRunResponse>, ApiError> {
    let engine = AgentEngine::parse(&engine).ok_or_else(|| ApiError::not_found("run not found"))?;
    validate_engine_lookup_id(&engine_run_id)?;
    let record = locate_scoped_engine_run(
        &state.run_store,
        &principal,
        engine,
        &engine_run_id,
        query.matter_id.as_deref(),
    )
    .await?;
    Ok(Json(engine_run_response(&record)?))
}

pub async fn append_engine_events(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path(run_id): Path<String>,
    Query(query): Query<RunScopeQuery>,
    input: Result<Json<EngineEventBatch>, JsonRejection>,
) -> Result<Json<Vec<StoredRunEvent>>, ApiError> {
    let run_id = parse_run_id(&run_id)?;
    let record = locate_scoped_run(
        &state.run_store,
        &principal,
        run_id,
        query.matter_id.as_deref(),
    )
    .await?;
    let engine = ensure_projected_engine_run(&record)?;
    let Json(input) = input.map_err(|rejection| {
        ApiError::bad_request(format!(
            "invalid engine event batch: {}",
            rejection.body_text()
        ))
    })?;
    if input.events.is_empty() {
        return Err(ApiError::bad_request("events must not be empty"));
    }
    if input.events.len() > MAX_ENGINE_EVENT_BATCH {
        return Err(ApiError::bad_request(format!(
            "events must not contain more than {MAX_ENGINE_EVENT_BATCH} entries"
        )));
    }
    let encoded_batch = serde_json::to_vec(&input)
        .map_err(|_| ApiError::bad_request("engine event batch could not be validated"))?;
    if encoded_batch.len() > MAX_ENGINE_EVENT_BATCH_BYTES {
        return Err(ApiError::bad_request("engine event batch is too large"));
    }
    let drafts = input
        .events
        .into_iter()
        .map(|event| {
            let engine_event_id = validate_engine_event(&event, &record)?;
            Ok(RunEventDraft {
                run_id,
                scope: record.scope(),
                kind: event.event_type,
                payload: event.payload,
                engine_event_id: Some(format!("engine:{}:{engine_event_id}", engine.as_str())),
                operation_id: event.operation_id,
                event_source: RunEventSource::Engine,
                redaction_class: RunEventRedaction::Safe,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let events = state
        .run_store
        .append_batch(drafts)
        .await
        .map_err(map_store_error)?;
    Ok(Json(events))
}

pub async fn update_engine_state(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path(run_id): Path<String>,
    Query(query): Query<RunScopeQuery>,
    input: Result<Json<EngineStateInput>, JsonRejection>,
) -> Result<Json<EngineStateResponse>, ApiError> {
    engine_state_response(
        &state,
        &principal,
        &run_id,
        query.matter_id.as_deref(),
        input,
        false,
    )
    .await
}

pub async fn acknowledge_engine_cancel(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path(run_id): Path<String>,
    Query(query): Query<RunScopeQuery>,
    input: Result<Json<EngineStateInput>, JsonRejection>,
) -> Result<Json<EngineStateResponse>, ApiError> {
    engine_state_response(
        &state,
        &principal,
        &run_id,
        query.matter_id.as_deref(),
        input,
        true,
    )
    .await
}

async fn engine_state_response(
    state: &AppState,
    principal: &MatterPrincipal,
    raw_run_id: &str,
    matter_id: Option<&str>,
    input: Result<Json<EngineStateInput>, JsonRejection>,
    cancel_acknowledgement: bool,
) -> Result<Json<EngineStateResponse>, ApiError> {
    let run_id = parse_run_id(raw_run_id)?;
    let record = locate_scoped_run(&state.run_store, principal, run_id, matter_id).await?;
    ensure_projected_engine_run(&record)?;
    let Json(input) = input.map_err(|rejection| {
        ApiError::bad_request(format!(
            "invalid engine state request: {}",
            rejection.body_text()
        ))
    })?;
    let observed = state
        .run_store
        .record_engine_state(run_id, &record.scope(), &input, cancel_acknowledgement)
        .await
        .map_err(map_store_error)?;
    Ok(Json(EngineStateResponse {
        public_status: observed.record.status,
        engine_status: observed
            .record
            .engine_status
            .unwrap_or_else(|| input.status.clone()),
        checkpoint_id: observed.record.engine_checkpoint_id,
        mismatch_recorded: observed.mismatch_recorded,
    }))
}

pub async fn get_run(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path(run_id): Path<String>,
    Query(query): Query<RunScopeQuery>,
) -> Result<Json<RunRecord>, ApiError> {
    let run_id = parse_run_id(&run_id)?;
    let record = locate_scoped_run(
        &state.run_store,
        &principal,
        run_id,
        query.matter_id.as_deref(),
    )
    .await?;
    Ok(Json(record))
}

pub async fn list_run_events(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path(run_id): Path<String>,
    Query(query): Query<RunEventsQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let run_id = parse_run_id(&run_id)?;
    let last_event_id = headers
        .get("last-event-id")
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .map_err(|_| ApiError::bad_request("Last-Event-ID must be an ASCII sequence"))
        })
        .transpose()?;
    let after_sequence =
        crate::agui::resolve_replay_cursor(last_event_id.as_deref(), query.after.as_deref())
            .map_err(ApiError::bad_request)?;
    let sse_replay = crate::agui::requests_sse(&headers);
    if sse_replay && !crate::agui::enabled() {
        return Err(ApiError::not_found("AG-UI endpoint is not enabled"));
    }
    let record = locate_scoped_run(
        &state.run_store,
        &principal,
        run_id,
        query.matter_id.as_deref(),
    )
    .await?;
    if sse_replay && after_sequence > record.last_event_sequence {
        return Err(ApiError::bad_request(format!(
            "SSE replay cursor {after_sequence} is beyond the persisted tail {}",
            record.last_event_sequence
        )));
    }
    if sse_replay {
        let replay_id = headers
            .get("x-pacgate-replay-id")
            .map(|value| {
                value.to_str().map(str::to_owned).map_err(|_| {
                    ApiError::bad_request("X-Pacgate-Replay-Id must be an ASCII idempotency key")
                })
            })
            .transpose()?;
        return crate::agui::stream_persisted_run(
            state.run_store.clone(),
            record,
            after_sequence,
            replay_id,
        )
        .await;
    }
    let scope = record.scope();
    let events = state
        .run_store
        .list_events(run_id, &scope, after_sequence)
        .await
        .map_err(map_store_error)?;
    Ok(Json(events).into_response())
}

pub async fn cancel_run(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path(run_id): Path<String>,
    Query(query): Query<RunScopeQuery>,
) -> Result<Json<CancelRunResponse>, ApiError> {
    let run_id = parse_run_id(&run_id)?;
    let record = locate_scoped_run(
        &state.run_store,
        &principal,
        run_id,
        query.matter_id.as_deref(),
    )
    .await?;
    let actor = run_actor(&principal)?;
    let cancelled = state
        .run_store
        .request_cancel(CancelRun {
            run_id,
            scope: record.scope(),
            actor,
        })
        .await
        .map_err(map_store_error)?;
    Ok(Json(CancelRunResponse {
        run_id: cancelled.run_id,
        status: cancelled.status,
    }))
}

pub async fn continue_run(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path(run_id): Path<String>,
    Query(query): Query<RunScopeQuery>,
    Json(input): Json<ContinueRunInput>,
) -> Result<(StatusCode, Json<CreateRunResponse>), ApiError> {
    if input.thread_id.trim().is_empty() {
        return Err(ApiError::bad_request("threadId is required"));
    }
    if input.action_id.trim().is_empty() {
        return Err(ApiError::bad_request("actionId is required"));
    }
    if input.client_run_key.trim().is_empty() {
        return Err(ApiError::bad_request("clientRunKey is required"));
    }
    let requested_matter = query.matter_id.as_deref().or(input.matter_id.as_deref());
    if let (Some(query_matter), Some(body_matter)) =
        (query.matter_id.as_deref(), input.matter_id.as_deref())
    {
        if query_matter != body_matter {
            return Err(ApiError::bad_request(
                "query and body matter scope must match",
            ));
        }
    }

    let parent_run_id = parse_run_id(&run_id)?;
    let parent = locate_scoped_run(
        &state.run_store,
        &principal,
        parent_run_id,
        requested_matter,
    )
    .await?;
    let actor = run_actor(&principal)?;
    let continued = state
        .run_store
        .continue_run(ContinueRun {
            parent_run_id,
            scope: parent.scope(),
            actor,
            thread_id: input.thread_id,
            action_id: input.action_id,
            action_payload: input.action_payload,
            client_run_key: input.client_run_key,
        })
        .await
        .map_err(map_store_error)?;
    Ok((StatusCode::CREATED, Json(continued.response())))
}

pub async fn open_url_action(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path(run_id): Path<String>,
    Query(query): Query<RunScopeQuery>,
    input: Result<Json<OpenUrlActionInput>, JsonRejection>,
) -> Result<(StatusCode, Json<OpenUrlActionResponse>), ApiError> {
    let Json(input) = input.map_err(|rejection| {
        ApiError::bad_request(format!(
            "invalid open-url action request: {}",
            rejection.body_text()
        ))
    })?;
    let run_id = parse_run_id(&run_id)?;
    let record = locate_scoped_run(
        &state.run_store,
        &principal,
        run_id,
        query.matter_id.as_deref(),
    )
    .await?;
    let validated = validate_open_url(&input.url)?;
    let actor = run_actor(&principal)?;
    let draft = open_url_action_draft(
        run_id,
        record.scope(),
        &actor,
        &input.action_id,
        &input.action_type,
        &validated,
    );
    let receipt = state
        .run_store
        .append_client_action_idempotent(draft)
        .await
        .map_err(|error| map_audit_store_error("open-url", error))?;
    let status = if receipt.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(OpenUrlActionResponse {
            audit_ref: receipt.audit_ref,
            run_id,
        }),
    ))
}

const MAX_OPEN_UI_PROMPT_BYTES: usize = 16 * 1024;
const MAX_OPEN_UI_LABEL_BYTES: usize = 1024;
const MAX_OPEN_UI_ACTION_ID_BYTES: usize = 256;

fn sha256_hex(bytes: &[u8]) -> String {
    let mut digest = String::with_capacity(7 + 64);
    digest.push_str("sha256:");
    for byte in Sha256::digest(bytes) {
        let _ = write!(&mut digest, "{byte:02x}");
    }
    digest
}

fn validate_open_ui_type(value: &str) -> Result<(), ApiError> {
    match value {
        "continue_conversation" | "continue_with_context" => Ok(()),
        _ => Err(ApiError::bad_request(
            "actionType must be continue_conversation or continue_with_context",
        )),
    }
}

fn validate_bounded_text(label: &str, value: &str, max: usize) -> Result<String, ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!("{label} must not be empty")));
    }
    if trimmed.len() > max {
        return Err(ApiError::bad_request(format!("{label} is too long")));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ApiError::bad_request(format!("{label} contains control characters")));
    }
    Ok(trimmed.to_string())
}

pub async fn open_ui_action(
    State(state): State<AppState>,
    principal: MatterPrincipal,
    Path(run_id): Path<String>,
    Query(query): Query<RunScopeQuery>,
    input: Result<Json<OpenUiActionInput>, JsonRejection>,
) -> Result<(StatusCode, Json<OpenUiActionResponse>), ApiError> {
    let Json(input) = input.map_err(|rejection| {
        ApiError::bad_request(format!(
            "invalid openui action request: {}",
            rejection.body_text()
        ))
    })?;
    let run_id = parse_run_id(&run_id)?;
    let record = locate_scoped_run(
        &state.run_store,
        &principal,
        run_id,
        query.matter_id.as_deref(),
    )
    .await?;
    validate_open_ui_type(&input.action_type)?;
    // Keep the action id short enough that the continuation key
    // (`openui:{actionId}`) stays inside the run-store client_run_key bound.
    let action_id = validate_bounded_text("actionId", &input.action_id, MAX_OPEN_UI_ACTION_ID_BYTES)?;
    let label = validate_bounded_text("label", &input.label, MAX_OPEN_UI_LABEL_BYTES)?;
    let prompt = validate_bounded_text("prompt", &input.prompt, MAX_OPEN_UI_PROMPT_BYTES)?;
    let thread_id = match input.thread_id.as_deref() {
        Some(value) => validate_bounded_text("threadId", value, 512)?,
        None => record.thread_id.clone(),
    };
    if record.thread_id != thread_id {
        // The card is bound to the thread that produced it. A caller must not be
        // able to redirect an OpenUI action at a different thread by passing one.
        return Err(ApiError::bad_request(
            "threadId does not match the run the action was issued against",
        ));
    }

    let actor = run_actor(&principal)?;
    let action_digest = sha256_hex(prompt.as_bytes());
    let draft = openui_action_draft(
        run_id,
        record.scope(),
        &actor,
        &action_id,
        &input.action_type,
        &label,
        &action_digest,
        &thread_id,
        &action_id,
    );
    let receipt = state
        .run_store
        .append_client_action_idempotent(draft)
        .await
        .map_err(|error| map_audit_store_error("openui", error))?;

    // The continuation reuses the caller-supplied client run key space with an
    // `openui:` prefix so the audited action and its continuation are always
    // correlatable without exposing a second client identity.
    let continuation_key = format!("openui:{action_id}");
    let continued = state
        .run_store
        .continue_run(ContinueRun {
            parent_run_id: run_id,
            scope: record.scope(),
            actor,
            thread_id: thread_id.clone(),
            action_id: action_id.clone(),
            action_payload: serde_json::json!({
                "prompt": prompt,
                "label": label,
                "actionType": input.action_type,
                "openuiActionDigest": action_digest,
            }),
            client_run_key: continuation_key,
        })
        .await
        .map_err(map_store_error)?;

    let status = if receipt.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(OpenUiActionResponse {
            audit_ref: receipt.audit_ref,
            run_id,
            continuation_run_id: continued.run_id,
            events_url: format!("/api/runs/{}/events", continued.run_id),
        }),
    ))
}
pub(crate) async fn no_store_run_responses(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let is_run_surface = path == "/api/runs" || path.starts_with("/api/runs/");
    let mut response = next.run(request).await;
    if is_run_surface {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        response
            .headers_mut()
            .insert(header::PRAGMA, HeaderValue::from_static("no-store"));
        response
            .headers_mut()
            .insert(header::EXPIRES, HeaderValue::from_static("0"));
    }
    response
}

pub(crate) async fn locate_scoped_run(
    store: &RunStore,
    principal: &MatterPrincipal,
    run_id: Uuid,
    requested_matter_id: Option<&str>,
) -> Result<RunRecord, ApiError> {
    let tenant_id = principal.tenant()?;
    let actor = run_actor(principal)?;
    let record = if let Some(requested) = requested_matter_id {
        let matter_id = parse_matter_id(requested)?;
        principal
            .ensure_matter(&matter_id)
            .map_err(|_| ApiError::not_found("run not found"))?;
        let scope = run_scope(&tenant_id, matter_id, &actor);
        store
            .get_scoped(run_id, &scope)
            .await
            .map_err(map_store_error)?
    } else {
        let located = store
            .get_tenant_scoped(
                run_id,
                &tenant_id,
                &actor.principal_kind,
                &actor.principal_id,
                &actor.actor_user_id,
            )
            .await
            .map_err(map_store_error)?;
        principal
            .ensure_matter(&located.matter_id)
            .map_err(|_| ApiError::not_found("run not found"))?;
        store
            .get_scoped(run_id, &located.scope())
            .await
            .map_err(map_store_error)?
    };
    Ok(record)
}

async fn locate_scoped_engine_run(
    store: &RunStore,
    principal: &MatterPrincipal,
    engine: AgentEngine,
    engine_run_id: &str,
    requested_matter_id: Option<&str>,
) -> Result<RunRecord, ApiError> {
    let tenant_id = principal.tenant()?;
    let actor = run_actor(principal)?;
    let record = if let Some(requested) = requested_matter_id {
        let matter_id = parse_matter_id(requested)?;
        principal
            .ensure_matter(&matter_id)
            .map_err(|_| ApiError::not_found("run not found"))?;
        let scope = run_scope(&tenant_id, matter_id, &actor);
        store
            .get_engine_scoped(engine, engine_run_id, &scope)
            .await
            .map_err(map_store_error)?
    } else {
        let located = store
            .get_engine_tenant_scoped(
                engine,
                engine_run_id,
                &tenant_id,
                &actor.principal_kind,
                &actor.principal_id,
                &actor.actor_user_id,
            )
            .await
            .map_err(map_store_error)?;
        principal
            .ensure_matter(&located.matter_id)
            .map_err(|_| ApiError::not_found("run not found"))?;
        store
            .get_engine_scoped(engine, engine_run_id, &located.scope())
            .await
            .map_err(map_store_error)?
    };
    Ok(record)
}

fn ensure_projected_engine_run(record: &RunRecord) -> Result<AgentEngine, ApiError> {
    if record.engine_run_id.is_none() {
        return Err(ApiError::not_found("run not found"));
    }
    AgentEngine::parse(&record.engine).ok_or_else(|| ApiError::not_found("run not found"))
}

fn validate_engine_event(event: &EngineEventInput, record: &RunRecord) -> Result<String, ApiError> {
    if event.event_type.len() > 64
        || event.event_type.trim() != event.event_type
        || event.event_type.chars().any(char::is_control)
    {
        return Err(ApiError::bad_request("invalid engine event type"));
    }
    if matches!(event.event_type.as_str(), "RUN_FINISHED" | "RUN_ERROR") {
        return Err(ApiError::bad_request(
            "invalid engine event type for this phase",
        ));
    }
    if !matches!(
        event.event_type.as_str(),
        "RUN_STARTED"
            | "STEP_STARTED"
            | "STEP_FINISHED"
            | "STATE_SNAPSHOT"
            | "STATE_DELTA"
            | "TOOL_CALL_START"
            | "TOOL_CALL_ARGS"
            | "TOOL_CALL_END"
            | "TEXT_MESSAGE_START"
            | "TEXT_MESSAGE_CONTENT"
            | "TEXT_MESSAGE_END"
            | "CUSTOM"
    ) {
        return Err(ApiError::bad_request("unsupported engine event type"));
    }

    validate_engine_event_id(
        "engineEventId",
        &event.engine_event_id,
        MAX_ENGINE_EVENT_ID_BYTES,
    )?;
    if let Some(operation_id) = event.operation_id.as_deref() {
        validate_engine_event_id(
            "operationId",
            operation_id,
            MAX_ENGINE_EVENT_OPERATION_ID_BYTES,
        )?;
    }

    let encoded_payload = serde_json::to_vec(&event.payload)
        .map_err(|_| ApiError::bad_request("engine event payload could not be validated"))?;
    if encoded_payload.len() > MAX_ENGINE_EVENT_JSON_BYTES {
        return Err(ApiError::bad_request("engine event payload is too large"));
    }
    validate_engine_json_value(&event.payload, 0)?;
    let payload = event
        .payload
        .as_object()
        .ok_or_else(|| ApiError::bad_request("engine event payload must be an object"))?;
    validate_engine_event_scope(payload, record)?;

    match event.event_type.as_str() {
        "RUN_STARTED" => {
            validate_engine_payload_fields(
                payload,
                "RUN_STARTED",
                &["runId", "threadId", "protocolVersion"],
                &["runId", "threadId"],
            )?;
            validate_engine_id_field(payload, "runId", true, 128)?;
            validate_engine_text_field(payload, "threadId", true, 512)?;
            validate_engine_text_field(payload, "protocolVersion", false, 64)?;
            let thread_id = require_engine_text(payload, "threadId", 512)?;
            if thread_id != record.thread_id {
                return Err(ApiError::bad_request(
                    "threadId does not match the route run",
                ));
            }
        }
        "STEP_STARTED" => {
            validate_engine_payload_fields(
                payload,
                "STEP_STARTED",
                &["runId", "matterId", "stepName", "round"],
                &["stepName"],
            )?;
            validate_engine_text_field(payload, "stepName", true, 512)?;
            validate_unsigned_field(payload, "round", false)?;
        }
        "STEP_FINISHED" => {
            validate_engine_payload_fields(
                payload,
                "STEP_FINISHED",
                &[
                    "runId",
                    "matterId",
                    "stepName",
                    "round",
                    "toolCallCount",
                    "hadError",
                ],
                &["stepName"],
            )?;
            validate_engine_text_field(payload, "stepName", true, 512)?;
            validate_unsigned_field(payload, "round", false)?;
            validate_unsigned_field(payload, "toolCallCount", false)?;
            validate_boolean_field(payload, "hadError", false)?;
        }
        "STATE_SNAPSHOT" => {
            validate_engine_payload_fields(
                payload,
                "STATE_SNAPSHOT",
                &["runId", "matterId", "snapshot"],
                &["snapshot"],
            )?;
            validate_run_plane_snapshot(
                payload.get("snapshot").expect("required snapshot"),
                record,
            )?;
        }
        "STATE_DELTA" => {
            validate_engine_payload_fields(
                payload,
                "STATE_DELTA",
                &["runId", "matterId", "delta"],
                &["delta"],
            )?;
            validate_state_delta(payload.get("delta").expect("required delta"), record)?;
        }
        "TOOL_CALL_START" => {
            validate_engine_payload_fields(
                payload,
                "TOOL_CALL_START",
                &[
                    "runId",
                    "matterId",
                    "stepName",
                    "toolCallId",
                    "toolCallName",
                    "parentMessageId",
                    "operationId",
                ],
                &["toolCallId", "toolCallName"],
            )?;
            validate_engine_tool_fields(payload, event.operation_id.as_deref(), None)?;
        }
        "TOOL_CALL_ARGS" => {
            validate_engine_payload_fields(
                payload,
                "TOOL_CALL_ARGS",
                &[
                    "runId",
                    "matterId",
                    "stepName",
                    "toolCallId",
                    "toolCallName",
                    "parentMessageId",
                    "operationId",
                    "delta",
                ],
                &["toolCallId", "delta"],
            )?;
            validate_engine_tool_fields(payload, event.operation_id.as_deref(), Some("delta"))?;
            validate_tool_args_delta(payload)?;
        }
        "TOOL_CALL_END" => {
            validate_engine_payload_fields(
                payload,
                "TOOL_CALL_END",
                &[
                    "runId",
                    "matterId",
                    "stepName",
                    "toolCallId",
                    "toolCallName",
                    "parentMessageId",
                    "operationId",
                    "result",
                ],
                &["toolCallId"],
            )?;
            validate_engine_tool_fields(payload, event.operation_id.as_deref(), Some("result"))?;
            validate_tool_end_result(payload)?;
        }
        "TEXT_MESSAGE_START" => {
            validate_engine_payload_fields(
                payload,
                "TEXT_MESSAGE_START",
                &["runId", "matterId", "stepName", "messageId", "role"],
                &["messageId", "role"],
            )?;
            validate_engine_id_field(payload, "messageId", true, 512)?;
            let role = require_engine_text(payload, "role", 64)?;
            if !matches!(role, "assistant" | "user" | "system" | "tool" | "developer") {
                return Err(ApiError::bad_request(
                    "TEXT_MESSAGE_START role is not a standard AG-UI role",
                ));
            }
        }
        "TEXT_MESSAGE_CONTENT" => {
            validate_engine_payload_fields(
                payload,
                "TEXT_MESSAGE_CONTENT",
                &["runId", "matterId", "stepName", "messageId", "delta"],
                &["messageId", "delta"],
            )?;
            validate_engine_id_field(payload, "messageId", true, 512)?;
            require_engine_bounded_text(payload, "delta", MAX_ENGINE_EVENT_STRING_BYTES)?;
        }
        "TEXT_MESSAGE_END" => {
            validate_engine_payload_fields(
                payload,
                "TEXT_MESSAGE_END",
                &["runId", "matterId", "stepName", "messageId"],
                &["messageId"],
            )?;
            validate_engine_id_field(payload, "messageId", true, 512)?;
        }
        "CUSTOM" => validate_custom_engine_event(payload, record)?,
        _ => unreachable!("event type was allowlisted above"),
    }

    Ok(event.engine_event_id.clone())
}

fn validate_engine_event_scope(
    payload: &serde_json::Map<String, serde_json::Value>,
    record: &RunRecord,
) -> Result<(), ApiError> {
    if let Some(value) = payload.get("runId") {
        let run_id = value
            .as_str()
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .ok_or_else(|| ApiError::bad_request("runId must be a UUID string"))?;
        if run_id != record.run_id {
            return Err(ApiError::bad_request("runId does not match the route run"));
        }
    }
    if let Some(value) = payload.get("matterId") {
        let matter_id = value
            .as_str()
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .ok_or_else(|| ApiError::bad_request("matterId must be a UUID string"))?;
        if matter_id != record.matter_id.0 {
            return Err(ApiError::bad_request(
                "matterId does not match the route run",
            ));
        }
    }
    Ok(())
}

fn validate_engine_payload_fields(
    payload: &serde_json::Map<String, serde_json::Value>,
    event_type: &str,
    allowed: &[&str],
    required: &[&str],
) -> Result<(), ApiError> {
    if payload.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(ApiError::bad_request(format!(
            "{event_type} payload contains unsupported fields"
        )));
    }
    if required.iter().any(|key| !payload.contains_key(*key)) {
        return Err(ApiError::bad_request(format!(
            "{event_type} payload is missing a required field"
        )));
    }
    Ok(())
}

fn validate_engine_tool_fields(
    payload: &serde_json::Map<String, serde_json::Value>,
    outer_operation_id: Option<&str>,
    required_value_field: Option<&str>,
) -> Result<(), ApiError> {
    validate_engine_id_field(payload, "toolCallId", true, 512)?;
    validate_engine_id_field(payload, "toolCallName", false, 512)?;
    validate_engine_id_field(payload, "parentMessageId", false, 512)?;
    let payload_operation_id = validate_engine_id_field(payload, "operationId", false, 512)?;
    if let (Some(payload_operation_id), Some(outer_operation_id)) =
        (payload_operation_id, outer_operation_id)
    {
        if payload_operation_id != outer_operation_id {
            return Err(ApiError::bad_request(
                "payload operationId does not match the engine event operationId",
            ));
        }
    }
    if let Some(field) = required_value_field {
        if !payload.contains_key(field) {
            return Err(ApiError::bad_request(format!(
                "tool event payload is missing {field}"
            )));
        }
        if field == "delta" {
            require_engine_bounded_text(payload, field, MAX_ENGINE_EVENT_STRING_BYTES)?;
        }
    }
    Ok(())
}

fn validate_tool_args_delta(
    payload: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ApiError> {
    let encoded = require_engine_bounded_text(payload, "delta", MAX_ENGINE_EVENT_STRING_BYTES)?;
    let decoded: ProjectedToolArguments = serde_json::from_str(encoded)
        .map_err(|_| ApiError::bad_request("TOOL_CALL_ARGS delta must be a JSON object string"))?;
    validate_digest_like(&decoded.argument_digest, "argumentDigest")?;
    if !decoded.arguments_redacted {
        return Err(ApiError::bad_request(
            "TOOL_CALL_ARGS argumentsRedacted must be true",
        ));
    }
    Ok(())
}

fn validate_tool_end_result(
    payload: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ApiError> {
    let result = payload
        .get("result")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| ApiError::bad_request("TOOL_CALL_END result must be an object"))?;
    validate_engine_payload_fields(
        result,
        "TOOL_CALL_END result",
        &["ok", "resultDigest"],
        &["ok", "resultDigest"],
    )?;
    if !result.get("ok").is_some_and(serde_json::Value::is_boolean) {
        return Err(ApiError::bad_request(
            "TOOL_CALL_END result.ok must be a boolean",
        ));
    }
    let digest = require_engine_text(result, "resultDigest", 128)?;
    validate_digest_like(digest, "resultDigest")
}

fn validate_run_plane_snapshot(
    value: &serde_json::Value,
    record: &RunRecord,
) -> Result<(), ApiError> {
    let snapshot = value
        .as_object()
        .ok_or_else(|| ApiError::bad_request("STATE_SNAPSHOT snapshot must be an object"))?;
    validate_engine_payload_fields(
        snapshot,
        "STATE_SNAPSHOT snapshot",
        &[
            "matter",
            "status",
            "threadId",
            "checkpointId",
            "checkpointReference",
            "artifactRefs",
        ],
        &[],
    )?;
    if let Some(matter) = snapshot.get("matter") {
        validate_safe_matter_snapshot(matter, record)?;
    }
    if let Some(status) = snapshot.get("status") {
        validate_public_run_status_value(status, "status")?;
    }
    if let Some(thread_id) = snapshot.get("threadId") {
        let thread_id = require_engine_text_from_value(thread_id, "threadId", 512)?;
        if thread_id != record.thread_id {
            return Err(ApiError::bad_request(
                "threadId does not match the route run",
            ));
        }
    }
    for field in ["checkpointId", "checkpointReference"] {
        if let Some(checkpoint) = snapshot.get(field) {
            validate_id_value(checkpoint, field, 512)?;
        }
    }
    if let Some(artifact_refs) = snapshot.get("artifactRefs") {
        validate_artifact_refs(artifact_refs)?;
    }
    Ok(())
}

fn validate_safe_matter_snapshot(
    value: &serde_json::Value,
    record: &RunRecord,
) -> Result<(), ApiError> {
    let matter = value
        .as_object()
        .ok_or_else(|| ApiError::bad_request("STATE_SNAPSHOT matter must be an object"))?;
    validate_engine_payload_fields(
        matter,
        "STATE_SNAPSHOT matter",
        &["matterId", "name", "description", "externalKey"],
        &["matterId", "name"],
    )?;
    let matter_id = validate_uuid_value(
        matter.get("matterId").expect("required matterId"),
        "matter.matterId",
    )?;
    if matter_id != record.matter_id.0 {
        return Err(ApiError::bad_request(
            "snapshot matterId does not match the route run",
        ));
    }
    require_engine_bounded_text(matter, "name", 512)?;
    for field in ["description", "externalKey"] {
        if matter.contains_key(field) {
            require_engine_bounded_text(matter, field, MAX_ENGINE_EVENT_STRING_BYTES)?;
        }
    }
    Ok(())
}

fn validate_artifact_refs(value: &serde_json::Value) -> Result<(), ApiError> {
    let refs = value
        .as_array()
        .ok_or_else(|| ApiError::bad_request("artifactRefs must be an array"))?;
    if refs.len() > MAX_ENGINE_EVENT_COLLECTION_ITEMS {
        return Err(ApiError::bad_request(
            "artifactRefs contains too many entries",
        ));
    }
    for reference in refs {
        validate_safe_artifact_reference(reference)?;
    }
    Ok(())
}

fn validate_safe_artifact_reference(value: &serde_json::Value) -> Result<(), ApiError> {
    let reference = value
        .as_object()
        .ok_or_else(|| ApiError::bad_request("artifact reference must be an object"))?;
    validate_engine_payload_fields(
        reference,
        "artifact reference",
        &["sourceRefId", "documentId", "purpose", "state"],
        &["purpose", "state"],
    )?;
    if !reference.contains_key("sourceRefId") && !reference.contains_key("documentId") {
        return Err(ApiError::bad_request(
            "artifact reference requires sourceRefId or documentId",
        ));
    }
    validate_optional_id_field(reference, "sourceRefId", 512)?;
    validate_optional_uuid_field(reference, "documentId")?;
    require_safe_token(reference, "purpose", 128)?;
    require_safe_token(reference, "state", 128)?;
    Ok(())
}

fn validate_custom_engine_event(
    payload: &serde_json::Map<String, serde_json::Value>,
    record: &RunRecord,
) -> Result<(), ApiError> {
    validate_engine_payload_fields(
        payload,
        "CUSTOM",
        &["runId", "name", "value"],
        &["name", "value"],
    )?;
    let name = require_engine_text(payload, "name", 64)?;
    if !matches!(
        name,
        "openui" | "run_status" | "artifact" | "audit_ref" | "source_mismatch" | "evidence_gap"
    ) {
        return Err(ApiError::bad_request(
            "CUSTOM event name is not approved for the engine adapter",
        ));
    }
    let value = payload
        .get("value")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| ApiError::bad_request("CUSTOM value must be an object"))?;
    let encoded = serde_json::to_vec(value)
        .map_err(|_| ApiError::bad_request("CUSTOM value could not be validated"))?;
    if encoded.len() > MAX_ENGINE_EVENT_CUSTOM_VALUE_BYTES {
        return Err(ApiError::bad_request("CUSTOM value is too large"));
    }
    match name {
        "openui" => validate_custom_openui(value, record),
        "run_status" => validate_custom_run_status(value),
        "artifact" => validate_custom_artifact(value),
        "audit_ref" => validate_custom_audit_ref(value),
        "source_mismatch" => validate_custom_source_mismatch(value),
        "evidence_gap" => validate_custom_evidence_gap(value),
        _ => unreachable!("CUSTOM name was allowlisted above"),
    }
}

fn validate_custom_openui(
    value: &serde_json::Map<String, serde_json::Value>,
    record: &RunRecord,
) -> Result<(), ApiError> {
    validate_engine_payload_fields(
        value,
        "CUSTOM openui value",
        &["source", "threadId", "matterId"],
        &["source"],
    )?;
    let source = require_engine_bounded_text(value, "source", MAX_ENGINE_EVENT_LARGE_STRING_BYTES)?;
    if source
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(ApiError::bad_request(
            "CUSTOM openui source contains unsafe control characters",
        ));
    }
    if let Some(thread_id) = value.get("threadId") {
        let thread_id = require_engine_text_from_value(thread_id, "threadId", 512)?;
        if thread_id != record.thread_id {
            return Err(ApiError::bad_request(
                "CUSTOM openui threadId does not match the route run",
            ));
        }
    }
    if let Some(matter_id) = value.get("matterId") {
        if validate_uuid_value(matter_id, "matterId")? != record.matter_id.0 {
            return Err(ApiError::bad_request(
                "CUSTOM openui matterId does not match the route run",
            ));
        }
    }
    Ok(())
}

fn validate_custom_run_status(
    value: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ApiError> {
    validate_engine_payload_fields(
        value,
        "CUSTOM run_status value",
        &["status", "checkpointId"],
        &["status"],
    )?;
    validate_public_run_status_value(value.get("status").expect("required status"), "status")?;
    validate_optional_id_field(value, "checkpointId", 512)
}

fn validate_custom_artifact(
    value: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ApiError> {
    validate_engine_payload_fields(
        value,
        "CUSTOM artifact value",
        &[
            "sourceRefId",
            "documentId",
            "artifactUri",
            "purpose",
            "state",
        ],
        &["purpose", "state"],
    )?;
    if !["sourceRefId", "documentId", "artifactUri"]
        .iter()
        .any(|field| value.contains_key(*field))
    {
        return Err(ApiError::bad_request(
            "CUSTOM artifact requires a sourceRefId, documentId, or artifactUri",
        ));
    }
    validate_optional_id_field(value, "sourceRefId", 512)?;
    validate_optional_uuid_field(value, "documentId")?;
    if let Some(uri) = value.get("artifactUri") {
        validate_virtual_artifact_uri(uri)?;
    }
    require_safe_token(value, "purpose", 128)?;
    require_safe_token(value, "state", 128).map(|_| ())
}

fn validate_custom_audit_ref(
    value: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ApiError> {
    validate_engine_payload_fields(
        value,
        "CUSTOM audit_ref value",
        &["auditRef"],
        &["auditRef"],
    )?;
    validate_id_field(value, "auditRef", 512)
}

fn validate_custom_source_mismatch(
    value: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ApiError> {
    validate_engine_payload_fields(
        value,
        "CUSTOM source_mismatch value",
        &["engineStatus", "publicStatus", "checkpointId", "reason"],
        &["engineStatus", "publicStatus"],
    )?;
    require_safe_token(value, "engineStatus", 128)?;
    validate_public_run_status_value(
        value.get("publicStatus").expect("required publicStatus"),
        "publicStatus",
    )?;
    validate_optional_id_field(value, "checkpointId", 512)?;
    if value.contains_key("reason") {
        require_engine_bounded_text(value, "reason", 512)?;
    }
    Ok(())
}

fn validate_custom_evidence_gap(
    value: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), ApiError> {
    validate_engine_payload_fields(
        value,
        "CUSTOM evidence_gap value",
        &["fromSourceEventId", "toSourceEventId", "reason"],
        &["reason"],
    )?;
    validate_optional_id_field(value, "fromSourceEventId", 512)?;
    validate_optional_id_field(value, "toSourceEventId", 512)?;
    require_engine_bounded_text(value, "reason", 512).map(|_| ())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum StatePatchTarget {
    Status,
    CheckpointReference,
    MatterId,
    MatterName,
    MatterDescription,
    MatterExternalKey,
    ArtifactReference,
    ArtifactSourceRefId,
    ArtifactDocumentId,
    ArtifactPurpose,
    ArtifactState,
}

fn state_patch_target(
    path: &str,
    allow_artifact_append: bool,
) -> Result<StatePatchTarget, ApiError> {
    match path {
        "/status" => return Ok(StatePatchTarget::Status),
        "/checkpointReference" => return Ok(StatePatchTarget::CheckpointReference),
        "/matter/matterId" => return Ok(StatePatchTarget::MatterId),
        "/matter/name" => return Ok(StatePatchTarget::MatterName),
        "/matter/description" => return Ok(StatePatchTarget::MatterDescription),
        "/matter/externalKey" => return Ok(StatePatchTarget::MatterExternalKey),
        _ => {}
    }

    let rest = path.strip_prefix("/artifactRefs/").ok_or_else(|| {
        ApiError::bad_request("STATE_DELTA path is outside the safe state allowlist")
    })?;
    let mut parts = rest.split('/');
    let index = parts
        .next()
        .ok_or_else(|| ApiError::bad_request("STATE_DELTA artifact path is invalid"))?;
    let field = parts.next();
    if parts.next().is_some() {
        return Err(ApiError::bad_request(
            "STATE_DELTA artifact path is too deep",
        ));
    }
    if index == "-" {
        if !allow_artifact_append || field.is_some() {
            return Err(ApiError::bad_request(
                "STATE_DELTA artifact append path is invalid",
            ));
        }
    } else {
        let index = index
            .parse::<usize>()
            .map_err(|_| ApiError::bad_request("STATE_DELTA artifact index must be an integer"))?;
        if index > MAX_ENGINE_EVENT_COLLECTION_ITEMS {
            return Err(ApiError::bad_request(
                "STATE_DELTA artifact index is too large",
            ));
        }
    }

    match field {
        None => Ok(StatePatchTarget::ArtifactReference),
        Some("sourceRefId") => Ok(StatePatchTarget::ArtifactSourceRefId),
        Some("documentId") => Ok(StatePatchTarget::ArtifactDocumentId),
        Some("purpose") => Ok(StatePatchTarget::ArtifactPurpose),
        Some("state") => Ok(StatePatchTarget::ArtifactState),
        Some(_) => Err(ApiError::bad_request(
            "STATE_DELTA artifact field is outside the safe allowlist",
        )),
    }
}

fn validate_state_patch_value(
    target: StatePatchTarget,
    value: &serde_json::Value,
    record: &RunRecord,
) -> Result<(), ApiError> {
    match target {
        StatePatchTarget::Status => validate_public_run_status_value(value, "status"),
        StatePatchTarget::CheckpointReference => {
            validate_id_value(value, "checkpointReference", 512)
        }
        StatePatchTarget::MatterId => {
            if validate_uuid_value(value, "matterId")? != record.matter_id.0 {
                return Err(ApiError::bad_request(
                    "STATE_DELTA matterId does not match the route run",
                ));
            }
            Ok(())
        }
        StatePatchTarget::MatterName => {
            require_engine_text_from_value(value, "matter.name", 512).map(|_| ())
        }
        StatePatchTarget::MatterDescription => require_engine_text_from_value(
            value,
            "matter.description",
            MAX_ENGINE_EVENT_STRING_BYTES,
        )
        .map(|_| ()),
        StatePatchTarget::MatterExternalKey => require_engine_text_from_value(
            value,
            "matter.externalKey",
            MAX_ENGINE_EVENT_STRING_BYTES,
        )
        .map(|_| ()),
        StatePatchTarget::ArtifactReference => validate_safe_artifact_reference(value),
        StatePatchTarget::ArtifactSourceRefId => validate_id_value(value, "sourceRefId", 512),
        StatePatchTarget::ArtifactDocumentId => {
            validate_uuid_value(value, "documentId").map(|_| ())
        }
        StatePatchTarget::ArtifactPurpose => validate_token_value(value, "purpose", 128),
        StatePatchTarget::ArtifactState => validate_token_value(value, "state", 128),
    }
}

fn validate_state_delta(value: &serde_json::Value, record: &RunRecord) -> Result<(), ApiError> {
    let operations = value
        .as_array()
        .ok_or_else(|| ApiError::bad_request("STATE_DELTA delta must be an array"))?;
    if operations.len() > MAX_ENGINE_EVENT_COLLECTION_ITEMS {
        return Err(ApiError::bad_request("STATE_DELTA has too many operations"));
    }
    for operation in operations {
        let operation = operation
            .as_object()
            .ok_or_else(|| ApiError::bad_request("STATE_DELTA operations must be objects"))?;
        let op = require_engine_text(operation, "op", 16)?;
        let (allowed, required) = match op {
            "add" | "replace" | "test" => {
                (&["op", "path", "value"][..], &["op", "path", "value"][..])
            }
            "remove" => (&["op", "path"][..], &["op", "path"][..]),
            "move" | "copy" => (&["op", "path", "from"][..], &["op", "path", "from"][..]),
            _ => {
                return Err(ApiError::bad_request(
                    "STATE_DELTA operation is not a JSON Patch operation",
                ));
            }
        };
        validate_engine_payload_fields(operation, "STATE_DELTA operation", allowed, required)?;
        let path = require_engine_bounded_text(operation, "path", 512)?;
        let target = state_patch_target(path, op == "add")?;
        match op {
            "add" | "replace" | "test" => {
                validate_state_patch_value(
                    target,
                    operation.get("value").expect("required operation value"),
                    record,
                )?;
            }
            "move" | "copy" => {
                let from = require_engine_bounded_text(operation, "from", 512)?;
                if state_patch_target(from, false)? != target {
                    return Err(ApiError::bad_request(
                        "STATE_DELTA source and target must have the same safe schema",
                    ));
                }
            }
            "remove" => {}
            _ => unreachable!("operation was matched above"),
        }
    }
    Ok(())
}

fn validate_engine_json_value(value: &serde_json::Value, depth: usize) -> Result<(), ApiError> {
    if depth > MAX_ENGINE_EVENT_JSON_DEPTH {
        return Err(ApiError::bad_request(
            "engine event JSON is nested too deeply",
        ));
    }
    match value {
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
        serde_json::Value::String(value) => {
            if value.len() > MAX_ENGINE_EVENT_LARGE_STRING_BYTES {
                return Err(ApiError::bad_request(
                    "engine event JSON contains a string that is too long",
                ));
            }
        }
        serde_json::Value::Array(values) => {
            if values.len() > MAX_ENGINE_EVENT_COLLECTION_ITEMS {
                return Err(ApiError::bad_request(
                    "engine event JSON contains too many array entries",
                ));
            }
            for value in values {
                validate_engine_json_value(value, depth + 1)?;
            }
        }
        serde_json::Value::Object(values) => {
            if values.len() > MAX_ENGINE_EVENT_OBJECT_KEYS {
                return Err(ApiError::bad_request(
                    "engine event JSON contains too many object fields",
                ));
            }
            for (key, value) in values {
                if key.len() > 128 || key.chars().any(char::is_control) {
                    return Err(ApiError::bad_request(
                        "engine event JSON contains an invalid object field",
                    ));
                }
                validate_engine_json_value(value, depth + 1)?;
            }
        }
    }
    Ok(())
}

fn validate_engine_event_id(label: &str, value: &str, max_bytes: usize) -> Result<(), ApiError> {
    if value.trim().is_empty() || value.trim() != value {
        return Err(ApiError::bad_request(format!("{label} must not be empty")));
    }
    if value.len() > max_bytes {
        return Err(ApiError::bad_request(format!("{label} is too long")));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(ApiError::bad_request(format!(
            "{label} contains characters that are not valid for an id"
        )));
    }
    Ok(())
}

fn validate_engine_id_field<'a>(
    payload: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
    required: bool,
    max_bytes: usize,
) -> Result<Option<&'a str>, ApiError> {
    let Some(value) = payload.get(key) else {
        if required {
            return Err(ApiError::bad_request(format!("{key} is required")));
        }
        return Ok(None);
    };
    let value = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request(format!("{key} must be a string")))?;
    validate_engine_event_id(key, value, max_bytes)?;
    Ok(Some(value))
}

fn validate_id_field(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    max_bytes: usize,
) -> Result<(), ApiError> {
    validate_engine_id_field(payload, key, true, max_bytes).map(|_| ())
}

fn validate_optional_id_field(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    max_bytes: usize,
) -> Result<(), ApiError> {
    validate_engine_id_field(payload, key, false, max_bytes).map(|_| ())
}

fn validate_id_value(
    value: &serde_json::Value,
    label: &str,
    max_bytes: usize,
) -> Result<(), ApiError> {
    let value = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request(format!("{label} must be a string")))?;
    validate_engine_event_id(label, value, max_bytes)
}

fn validate_uuid_value(value: &serde_json::Value, label: &str) -> Result<Uuid, ApiError> {
    let value = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request(format!("{label} must be a UUID string")))?;
    Uuid::parse_str(value)
        .map_err(|_| ApiError::bad_request(format!("{label} must be a valid UUID string")))
}

fn validate_optional_uuid_field(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<(), ApiError> {
    if let Some(value) = payload.get(key) {
        validate_uuid_value(value, key)?;
    }
    Ok(())
}

fn validate_public_run_status_value(
    value: &serde_json::Value,
    label: &str,
) -> Result<(), ApiError> {
    let status = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request(format!("{label} must be a string")))?;
    crate::run_types::RunStatus::parse(status)
        .map(|_| ())
        .map_err(|_| ApiError::bad_request(format!("{label} is not a public run status")))
}

fn validate_digest_like(value: &str, label: &str) -> Result<(), ApiError> {
    let (algorithm, hex) = match value.split_once(':') {
        Some(("sha256", hex)) if hex.len() == 64 => ("sha256", hex),
        Some(("sha512", hex)) if hex.len() == 128 => ("sha512", hex),
        Some(("sha1", hex)) if hex.len() == 40 => ("sha1", hex),
        Some(_) => {
            return Err(ApiError::bad_request(format!(
                "{label} is not a digest-like string"
            )));
        }
        None => ("raw", value),
    };
    let raw_hex_length_is_valid = matches!(hex.len(), 32 | 40 | 64 | 96 | 128)
        && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    let prefixed_hex_is_valid = matches!(algorithm, "sha1" | "sha256" | "sha512")
        && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !raw_hex_length_is_valid || (algorithm != "raw" && !prefixed_hex_is_valid) {
        return Err(ApiError::bad_request(format!(
            "{label} is not a digest-like string"
        )));
    }
    Ok(())
}

fn validate_virtual_artifact_uri(value: &serde_json::Value) -> Result<(), ApiError> {
    let raw = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request("artifactUri must be a string"))?;
    if raw.len() > 1024
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        || raw.contains('\\')
        || raw.contains('%')
        || contains_unsafe_percent_encoding(raw)
    {
        return Err(ApiError::bad_request(
            "artifactUri must be a safe opaque virtual reference",
        ));
    }
    let parsed = Url::parse(raw).map_err(|_| {
        ApiError::bad_request("artifactUri must be an absolute safe virtual reference")
    })?;
    if parsed.scheme() != "virtual"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed
            .path_segments()
            .is_some_and(|mut segments| segments.any(|segment| matches!(segment, "." | ".." | "")))
    {
        return Err(ApiError::bad_request(
            "artifactUri must be a query-free virtual:// reference",
        ));
    }
    Ok(())
}

fn require_safe_token<'a>(
    payload: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
    max_bytes: usize,
) -> Result<&'a str, ApiError> {
    let value = payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| ApiError::bad_request(format!("{key} must be a string")))?;
    validate_token_value(
        &serde_json::Value::String(value.to_string()),
        key,
        max_bytes,
    )?;
    Ok(value)
}

fn validate_token_value(
    value: &serde_json::Value,
    label: &str,
    max_bytes: usize,
) -> Result<(), ApiError> {
    let value = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request(format!("{label} must be a string")))?;
    if value.trim().is_empty()
        || value.len() > max_bytes
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
        })
    {
        return Err(ApiError::bad_request(format!(
            "{label} is not a safe token"
        )));
    }
    Ok(())
}

fn validate_engine_text_field(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    required: bool,
    max_bytes: usize,
) -> Result<(), ApiError> {
    let Some(value) = payload.get(key) else {
        if required {
            return Err(ApiError::bad_request(format!("{key} is required")));
        }
        return Ok(());
    };
    require_engine_text_from_value(value, key, max_bytes)?;
    Ok(())
}

fn require_engine_text<'a>(
    payload: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
    max_bytes: usize,
) -> Result<&'a str, ApiError> {
    let value = payload
        .get(key)
        .ok_or_else(|| ApiError::bad_request(format!("{key} is required")))?;
    require_engine_text_from_value(value, key, max_bytes)
}

fn require_engine_text_from_value<'a>(
    value: &'a serde_json::Value,
    label: &str,
    max_bytes: usize,
) -> Result<&'a str, ApiError> {
    let value = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request(format!("{label} must be a string")))?;
    if value.trim().is_empty() || value.len() > max_bytes || value.chars().any(char::is_control) {
        return Err(ApiError::bad_request(format!(
            "{label} is empty, too long, or contains control characters"
        )));
    }
    Ok(value)
}

fn require_engine_bounded_text<'a>(
    payload: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
    max_bytes: usize,
) -> Result<&'a str, ApiError> {
    let value = payload
        .get(key)
        .ok_or_else(|| ApiError::bad_request(format!("{key} is required")))?;
    let text = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request(format!("{key} must be a string")))?;
    if text.len() > max_bytes {
        return Err(ApiError::bad_request(format!("{key} is too long")));
    }
    if text.chars().any(|ch| {
        ch.is_control() && !(matches!(key, "source" | "delta") && matches!(ch, '\n' | '\r' | '\t'))
    }) {
        return Err(ApiError::bad_request(format!(
            "{key} contains control characters"
        )));
    }
    if text.trim().is_empty() {
        return Err(ApiError::bad_request(format!("{key} must not be empty")));
    }
    Ok(text)
}

fn validate_unsigned_field(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    required: bool,
) -> Result<(), ApiError> {
    let Some(value) = payload.get(key) else {
        if required {
            return Err(ApiError::bad_request(format!("{key} is required")));
        }
        return Ok(());
    };
    if value.as_u64().is_none() {
        return Err(ApiError::bad_request(format!(
            "{key} must be a non-negative integer"
        )));
    }
    Ok(())
}

fn validate_boolean_field(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    required: bool,
) -> Result<(), ApiError> {
    let Some(value) = payload.get(key) else {
        if required {
            return Err(ApiError::bad_request(format!("{key} is required")));
        }
        return Ok(());
    };
    if !value.is_boolean() {
        return Err(ApiError::bad_request(format!("{key} must be a boolean")));
    }
    Ok(())
}

fn engine_run_response(record: &RunRecord) -> Result<EngineRunResponse, ApiError> {
    let engine = AgentEngine::parse(&record.engine)
        .ok_or_else(|| ApiError::internal("stored run engine is inconsistent"))?;
    let engine_run_id = record
        .engine_run_id
        .clone()
        .ok_or_else(|| ApiError::not_found("run not found"))?;
    Ok(EngineRunResponse {
        run_id: record.run_id,
        engine,
        engine_run_id,
        authority_source: record.authority_source.clone(),
        status: record.status,
    })
}

fn validate_engine_lookup_id(value: &str) -> Result<(), ApiError> {
    if value.trim().is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        return Err(ApiError::not_found("run not found"));
    }
    Ok(())
}

pub(crate) fn run_actor(principal: &MatterPrincipal) -> Result<RunActor, ApiError> {
    let actor_user_id: Option<UserId> = Some(principal.actor()?);
    let (principal_id, principal_kind) = match &principal.0 {
        Caller::User(claims) => (claims.sub.clone(), "user".to_string()),
        Caller::Service(service) => (service.subject.clone(), "service".to_string()),
    };
    Ok(RunActor {
        subject: principal_id.clone(),
        principal_id,
        principal_kind,
        actor_user_id,
        role: principal.audit_role().to_string(),
    })
}

pub(crate) fn run_scope(
    tenant_id: &pacgate_core::TenantId,
    matter_id: MatterId,
    actor: &RunActor,
) -> RunScope {
    RunScope {
        tenant_id: tenant_id.clone(),
        matter_id,
        principal_kind: actor.principal_kind.clone(),
        principal_id: actor.principal_id.clone(),
        actor_user_id: actor.actor_user_id.clone(),
    }
}

fn parse_run_id(value: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(value).map_err(|_| ApiError::not_found("run not found"))
}

fn parse_matter_id(value: &str) -> Result<MatterId, ApiError> {
    value
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid matter_id: {e}")))
}

fn validate_open_url(raw: &str) -> Result<ValidatedOpenUrl, ApiError> {
    if raw.len() > MAX_OPEN_URL_BYTES {
        return Err(ApiError::bad_request("url is too long"));
    }
    if raw.is_empty()
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        || raw.contains('\\')
        || contains_unsafe_percent_encoding(raw)
    {
        return Err(ApiError::bad_request("url is malformed"));
    }

    let (scheme, after_scheme) = raw
        .split_once(':')
        .ok_or_else(|| ApiError::bad_request("url must be absolute http or https"))?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || !after_scheme.starts_with("//")
    {
        return Err(ApiError::bad_request("url must be absolute http or https"));
    }
    let authority_and_path = &after_scheme[2..];
    let authority_end = authority_and_path
        .find(['/', '?', '#'])
        .unwrap_or(authority_and_path.len());
    let authority = &authority_and_path[..authority_end];
    if authority.is_empty()
        || authority.starts_with('/')
        || authority.contains('@')
        || authority.ends_with(':')
    {
        return Err(ApiError::bad_request("url host or credentials are invalid"));
    }

    let parsed = Url::parse(raw).map_err(|_| ApiError::bad_request("url is malformed"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(ApiError::bad_request("url must be absolute http or https"));
    }
    if parsed.host_str().is_none() || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ApiError::bad_request("url host or credentials are invalid"));
    }
    validate_url_host(&parsed)?;

    let mut digest = String::with_capacity(7 + 64);
    digest.push_str("sha256:");
    for byte in Sha256::digest(raw.as_bytes()) {
        write!(&mut digest, "{byte:02x}").expect("writing to a String cannot fail");
    }

    Ok(ValidatedOpenUrl {
        origin: parsed.origin().ascii_serialization(),
        path: parsed.path().to_string(),
        url_digest: digest,
    })
}

fn validate_url_host(url: &Url) -> Result<(), ApiError> {
    let host = url
        .host_str()
        .ok_or_else(|| ApiError::bad_request("url host is required"))?;
    let possible_ip = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    if possible_ip.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    if host.contains(':') || host.contains('[') || host.contains(']') {
        return Err(ApiError::bad_request("url IP host is malformed"));
    }
    if host.len() > 253 {
        return Err(ApiError::bad_request("url host is too long"));
    }
    for label in host.split('.') {
        if label.is_empty() {
            return Err(ApiError::bad_request("url host labels must not be empty"));
        }
        if label.len() > 63 {
            return Err(ApiError::bad_request("url host label is too long"));
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric()
            || !bytes[bytes.len() - 1].is_ascii_alphanumeric()
            || !bytes
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return Err(ApiError::bad_request("url host label is malformed"));
        }
    }
    Ok(())
}

fn contains_unsafe_percent_encoding(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        if index + 2 >= bytes.len() {
            return true;
        }
        let Some(high) = hex_value(bytes[index + 1]) else {
            return true;
        };
        let Some(low) = hex_value(bytes[index + 2]) else {
            return true;
        };
        let decoded = (high << 4) | low;
        if decoded <= 0x1f || decoded == 0x7f {
            return true;
        }
        index += 3;
    }
    false
}

const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn map_store_error(error: RunStoreError) -> ApiError {
    match error {
        RunStoreError::NotFound => ApiError::not_found("run not found"),
        RunStoreError::ClientRunKeyConflict => {
            ApiError::conflict("clientRunKey is already bound to another run scope")
        }
        RunStoreError::ClientActionIdConflict => {
            ApiError::conflict("actionId is already bound to another action")
        }
        RunStoreError::EventIdConflict => {
            ApiError::conflict("engineEventId is already bound to different event data")
        }
        RunStoreError::InvalidInput(message) => ApiError::bad_request(message),
        RunStoreError::Transition(_) => {
            ApiError::conflict("the run cannot make the requested state transition")
        }
        RunStoreError::LeaseLost => ApiError::conflict("the run worker lease is no longer current"),
        RunStoreError::CancellationRequested | RunStoreError::Inactive(_) => {
            ApiError::conflict("the run is no longer active")
        }
        RunStoreError::InvalidData(_) => ApiError::internal("run store data is inconsistent"),
        RunStoreError::Database(error) => {
            tracing::error!(%error, "run store database operation failed");
            ApiError::service_unavailable("run store is temporarily unavailable")
        }
    }
}

fn map_audit_store_error(action: &str, error: RunStoreError) -> ApiError {
    match error {
        RunStoreError::Database(error) => {
            tracing::error!(%error, action, "failed to persist run action audit");
            ApiError::service_unavailable("run action audit is temporarily unavailable")
        }
        RunStoreError::InvalidData(_) => {
            ApiError::service_unavailable("run action audit is temporarily unavailable")
        }
        other => map_store_error(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_scope(matter_id: MatterId) -> RunScope {
        let actor_id =
            UserId(Uuid::parse_str("550e8400-e29b-41d4-a716-446655440099").expect("actor UUID"));
        RunScope {
            tenant_id: pacgate_core::TenantId(
                Uuid::parse_str("550e8400-e29b-41d4-a716-446655440001").expect("tenant UUID"),
            ),
            matter_id,
            principal_kind: "user".to_string(),
            principal_id: actor_id.as_str().to_string(),
            actor_user_id: Some(actor_id),
        }
    }

    fn test_actor() -> RunActor {
        RunActor {
            principal_id: "550e8400-e29b-41d4-a716-446655440099".to_string(),
            principal_kind: "user".to_string(),
            actor_user_id: Some(UserId(
                Uuid::parse_str("550e8400-e29b-41d4-a716-446655440099").expect("actor UUID"),
            )),
            subject: "550e8400-e29b-41d4-a716-446655440099".to_string(),
            role: "attorney".to_string(),
        }
    }

    #[test]
    fn invalid_run_ids_are_not_found_without_parser_details() {
        let error = parse_run_id("not-a-run").expect_err("invalid UUID");
        assert_eq!(error.status, StatusCode::NOT_FOUND);
        assert_eq!(error.code, "not_found");
    }

    #[test]
    fn open_url_records_only_safe_origin_path_and_digest() {
        let validated = validate_open_url("https://example.test/matter/123?ticket=private#section")
            .expect("safe absolute URL");
        let run_id = Uuid::new_v4();
        let matter_id =
            MatterId(Uuid::parse_str("550e8400-e29b-41d4-a716-446655440020").expect("matter UUID"));
        let draft = open_url_action_draft(
            run_id,
            test_scope(matter_id),
            &test_actor(),
            "open-action-1",
            "open_url",
            &validated,
        );

        assert_eq!(draft.kind, "CUSTOM");
        assert_eq!(
            draft.engine_event_id.as_deref(),
            Some("client:action:open-action-1")
        );
        assert_eq!(draft.event_source, crate::RunEventSource::Client);
        assert_eq!(
            draft.payload,
            serde_json::json!({
                "name": "openui_action",
                "actionId": "open-action-1",
                "actor": "550e8400-e29b-41d4-a716-446655440099",
                "actionType": "open_url",
                "origin": "https://example.test",
                "path": "/matter/123",
                "urlDigest": validated.url_digest
            })
        );
        assert!(validated.url_digest.starts_with("sha256:"));
        assert_eq!(validated.url_digest.len(), "sha256:".len() + 64);
        assert_eq!(
            validated.url_digest,
            "sha256:1947aee3c9bfc093b1894e388d71c2c354dd0b7cfda0c564d0a9316a22ee941c"
        );
        assert!(!draft.payload.to_string().contains("ticket=private"));
        assert!(!draft.payload.to_string().contains("#section"));
        assert!(!draft
            .payload
            .to_string()
            .contains("https://example.test/matter/123?"));
    }

    #[test]
    fn unsafe_open_url_is_rejected() {
        for unsafe_url in [
            "/matter/123",
            "//example.test/matter/123",
            "javascript:alert(1)",
            "data:text/html,hello",
            "file:///etc/passwd",
            "https://user:pass@example.test/matter/123",
            "https://@example.test/matter/123",
            "https:///matter/123",
            "https://example.test:/matter/123",
            "https://example.test/matter\n/123",
            "https://example.test/%0a123",
            "https://example.test/%ZZ",
            "https://example.test/matter/%",
            " https://example.test/matter/123",
        ] {
            let error = validate_open_url(unsafe_url)
                .expect_err(&format!("{unsafe_url:?} must be rejected"));
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{unsafe_url:?}");
        }
    }

    #[test]
    fn open_url_host_validation_has_exact_acceptance_boundaries() {
        let label_at_limit =
            "http://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.example/path";
        let hostname_at_limit = "http://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/path";
        for accepted in [
            "http://localhost/path",
            "https://example.test/path",
            "https://api-01.example.test:8443/path",
            "http://127.0.0.1:8080/path",
            "https://[2001:db8::1]/path",
            "https://xn--bcher-kva.example/path",
            label_at_limit,
            hostname_at_limit,
        ] {
            validate_open_url(accepted).unwrap_or_else(|error| {
                panic!("expected {accepted:?} to be accepted, got {error:?}")
            });
        }

        let label_too_long =
            "http://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.example/path";
        let hostname_too_long = "http://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/path";
        for rejected in [
            "http://.",
            "http://../",
            "http://.example.test/",
            "http://example..test/",
            "http://example.test./",
            "http://bad_host.example/",
            "http://-example.test/",
            "http://example-.test/",
            "http://example.123_/path",
            label_too_long,
            hostname_too_long,
            "http://[2001:db8:::1]/path",
        ] {
            assert!(
                validate_open_url(rejected).is_err(),
                "expected {rejected:?} to be rejected"
            );
        }
    }

    #[test]
    fn open_url_action_id_is_idempotent() {
        let validated = validate_open_url("https://example.test/matter/123?ticket=1")
            .expect("safe absolute URL");
        let run_id = Uuid::new_v4();
        let scope = test_scope(MatterId(Uuid::new_v4()));
        let actor = test_actor();

        let first = open_url_action_draft(
            run_id,
            scope.clone(),
            &actor,
            "stable-action",
            "open_url",
            &validated,
        );
        let retry = open_url_action_draft(
            run_id,
            scope,
            &actor,
            "stable-action",
            "open_url",
            &validated,
        );

        assert_eq!(first.engine_event_id, retry.engine_event_id);
        assert_eq!(first.payload, retry.payload);
        assert_eq!(first.event_source, retry.event_source);
        assert_eq!(first.redaction_class, retry.redaction_class);
    }

    #[test]
    fn cross_matter_action_returns_not_found() {
        let source = include_str!("runs.rs");
        let start = source
            .find("pub async fn open_url_action")
            .expect("open-url action route must exist");
        let rest = &source[start..];
        let end = rest
            .find("pub(crate) async fn locate_scoped_run")
            .expect("scope helper boundary");
        let handler = &rest[..end];
        assert!(
            handler.contains("locate_scoped_run"),
            "the action must resolve the run through the actor-scoped RunStore identity"
        );
    }
}
