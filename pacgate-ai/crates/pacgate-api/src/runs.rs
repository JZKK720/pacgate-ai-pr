use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use pacgate_core::{MatterId, UserId};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    error::ApiError,
    principal::{Caller, MatterPrincipal},
    run_store::{RunStore, RunStoreError},
    run_types::{
        CancelRun, CancelRunResponse, ContinueRun, ContinueRunInput, CreateRun, CreateRunInput,
        CreateRunResponse, RunActor, RunRecord, RunScope,
    },
    state::AppState,
};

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

pub(crate) fn map_store_error(error: RunStoreError) -> ApiError {
    match error {
        RunStoreError::NotFound => ApiError::not_found("run not found"),
        RunStoreError::ClientRunKeyConflict => {
            ApiError::conflict("clientRunKey is already bound to another run scope")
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
            ApiError::internal("run store operation failed")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_run_ids_are_not_found_without_parser_details() {
        let error = parse_run_id("not-a-run").expect_err("invalid UUID");
        assert_eq!(error.status, StatusCode::NOT_FOUND);
        assert_eq!(error.code, "not_found");
    }
}
