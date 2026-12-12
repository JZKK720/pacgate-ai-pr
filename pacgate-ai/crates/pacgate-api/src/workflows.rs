use axum::{
    extract::{Extension, Path, Query, State},
    Json,
};
use pacgate_core::{MatterId, SoulPersona};
use serde::{Deserialize, Serialize};

use crate::{error::ApiError, state::AppState};

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkflowSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub step_count: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkflowDetail {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub steps: Vec<WorkflowStepDetail>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkflowStepDetail {
    pub name: String,
    pub description: String,
    pub tool: String,
}

/// Query parameters for workflow listing.
/// `category` filters by workflow category (e.g., "fund_formation", "litigation").
/// `search` filters by keyword match in name or description.
#[derive(Debug, Deserialize)]
pub struct WorkflowListQuery {
    pub category: Option<String>,
    pub search: Option<String>,
}

pub async fn list_workflows(
    State(state): State<AppState>,
    Query(query): Query<WorkflowListQuery>,
) -> Result<Json<Vec<WorkflowSummary>>, ApiError> {
    let workflows = state
        .config
        .workflows_dir
        .as_ref()
        .map(|dir| pacgate_workflow::list_all_workflows(Some(dir.as_path())))
        .unwrap_or_else(pacgate_workflow::list_workflows);

    let search_lower = query.search.as_ref().map(|s| s.to_lowercase());

    let summaries: Vec<WorkflowSummary> = workflows
        .iter()
        .filter(|w| {
            // Category filter
            let category_match = query
                .category
                .as_ref()
                .is_none_or(|cat| &w.category == cat);

            // Search filter (case-insensitive substring match on name + description)
            let search_match = search_lower.as_ref().is_none_or(|s| {
                w.name.to_lowercase().contains(s) || w.description.to_lowercase().contains(s)
            });

            category_match && search_match
        })
        .map(|w| WorkflowSummary {
            id: w.id.to_string(),
            name: w.name.clone(),
            description: w.description.clone(),
            category: w.category.clone(),
            step_count: w.steps.len(),
        })
        .collect();

    Ok(Json(summaries))
}

pub async fn get_workflow(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<WorkflowDetail>, ApiError> {
    if id.trim().is_empty() {
        return Err(ApiError::bad_request("workflow id must not be empty"));
    }

    let workflow_id: pacgate_core::WorkflowId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid workflow id: {e}")))?;

    let workflow = state
        .config
        .workflows_dir
        .as_ref()
        .and_then(|dir| pacgate_workflow::get_workflow_all(&workflow_id, Some(dir.as_path())))
        .or_else(|| pacgate_workflow::get_workflow(&workflow_id))
        .ok_or_else(|| ApiError::not_found("workflow not found"))?;

    Ok(Json(WorkflowDetail {
        id: workflow.id.to_string(),
        name: workflow.name.clone(),
        description: workflow.description.clone(),
        category: workflow.category.clone(),
        steps: workflow
            .steps
            .iter()
            .map(|s| WorkflowStepDetail {
                name: s.name.clone(),
                description: s.description.clone(),
                tool: s.tool.clone(),
            })
            .collect(),
    }))
}

// ─────────────────────────────────────────────────────────────────────────────
// Workflow categories
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct CategoryInfo {
    pub category: String,
    pub workflow_count: usize,
}

/// List all distinct workflow categories with counts.
/// `GET /api/workflows/categories`
pub async fn list_workflow_categories(
    State(state): State<AppState>,
) -> Result<Json<Vec<CategoryInfo>>, ApiError> {
    let workflows = state
        .config
        .workflows_dir
        .as_ref()
        .map(|dir| pacgate_workflow::list_all_workflows(Some(dir.as_path())))
        .unwrap_or_else(pacgate_workflow::list_workflows);

    // Group by category and count
    let mut categories: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for w in &workflows {
        *categories.entry(w.category.clone()).or_insert(0) += 1;
    }

    let result: Vec<CategoryInfo> = categories
        .into_iter()
        .map(|(category, count)| CategoryInfo {
            category,
            workflow_count: count,
        })
        .collect();

    Ok(Json(result))
}

// ─────────────────────────────────────────────────────────────────────────────
// Workflow execution
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct ExecuteWorkflowRequest {
    /// The matter context (used for document/kb tools)
    pub matter_id: String,
    /// Optional explicit persona ID override (otherwise uses SOUL from request extensions)
    pub persona_id: Option<String>,
    /// Optional DD domain for injecting DD agent config as system prompt.
    /// When set, the WorkflowExecutor injects the matching DdAgentConfig's
    /// system prompt (focus areas, severity rules, Chinese-law citations).
    /// Valid values: "legal", "finance", "commercial", "product_tech",
    /// "cybersecurity", "hr", "tax", "regulatory", "esg".
    pub dd_domain: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ExecuteWorkflowResponse {
    pub workflow_name: String,
    pub steps: Vec<ExecuteStepResult>,
    pub final_content: Option<String>,
    /// True when at least one step stopped at its tool-round cap.
    ///
    /// A capped step still returns content, so the HTTP status stays 200 - but the
    /// content is a fallback message, not a finished artifact. Exposing it as a
    /// run-level flag means a caller does not have to walk every step to notice.
    pub round_capped: bool,
    /// True when at least one step reported an error.
    ///
    /// The route no longer fails the whole request when a step fails (partial results
    /// are kept), so an HTTP 200 alone does not mean the run succeeded. This is the
    /// flag that says otherwise without the caller walking `steps`.
    pub failed: bool,
    /// True when at least one step produced usable output: content present, no error,
    /// and it did not skip the tool it declared.
    ///
    /// A run can be `failed: false` and still have delivered nothing - a step that
    /// answered in prose skipped its declared tool and was filtered out of
    /// `final_content`. Without this flag that run looks like a clean success.
    pub delivered: bool,
    /// Steps the workflow DECLARES.
    pub steps_total: usize,
    /// Steps that actually ran. Less than `steps_total` means the loop stopped early.
    pub steps_started: usize,
}

#[derive(Debug, Serialize)]
pub struct ExecuteStepResult {
    pub step_name: String,
    pub tool: String,
    pub content: Option<String>,
    pub citations: Vec<pacgate_core::CitationRef>,
    pub tools_used: Vec<String>,
    /// The wire names of this step's tool calls that returned an error.
    ///
    /// `tools_used` is appended BEFORE dispatch, so it reports what was attempted.
    /// Without this field a step whose only `generate_docx` call failed is
    /// indistinguishable over HTTP from one that produced a document: both have
    /// content, `error: null`, and `declared_tool_missing: false`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools_failed: Vec<String>,
    /// The step's tools ran, but the agent loop hit its tool-call round cap before
    /// the model wrote a closing summary. Its side effects are real (a document was
    /// created) - only the narration is missing.
    ///
    /// Surfaced to the caller so a client can say "the document was created but the
    /// summary was truncated" instead of showing a bare success, and so this is
    /// never again mistaken for a failed generation. See
    /// deploy/defects/DEFECT-agent-loop-max-rounds.md.
    pub max_rounds_reached: bool,
    /// Why this step failed, when it did. `None` on a successful step.
    ///
    /// Without this the executor's partial-result handling was invisible over HTTP:
    /// the workflow returned 200 with the failed step simply missing its content, so a
    /// caller could not tell a failed step from a quiet one. The plan that introduced
    /// the recording scoped itself to the agent crate and left this mapping behind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The step declared a tool (`step.tool`) and the turn never called it.
    ///
    /// A step that declares `generate_docx` and answers in prose returns content, so
    /// the status stays 200 and no document exists. Surfacing the flag is what lets a
    /// caller detect that shape instead of showing the prose as a result.
    pub declared_tool_missing: bool,
}

/// Execute a workflow: load the template, run each step through AgentLoop.
///
/// POST /api/workflows/:id/execute
/// Body: { "matter_id": "...", "persona_id": "optional-uuid", "dd_domain": "optional-domain" }
pub async fn execute_workflow(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Extension(soul): Extension<Option<SoulPersona>>,
    Path(id): Path<String>,
    Json(req): Json<ExecuteWorkflowRequest>,
) -> Result<Json<ExecuteWorkflowResponse>, ApiError> {
    if id.trim().is_empty() {
        return Err(ApiError::bad_request("workflow id must not be empty"));
    }

    let workflow_id: pacgate_core::WorkflowId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid workflow id: {e}")))?;
    let tenant_id = principal.tenant()?;
    let matter_id: MatterId = req
        .matter_id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid matter id: {e}")))?;

    // A scoped worker may only execute a workflow against a matter it names.
    principal.ensure_matter(&matter_id)?;

    state
        .matter_store
        .get(&tenant_id, &matter_id)
        .await
        .map_err(|_| ApiError::not_found("matter not found"))?;

    // Load the workflow (YAML first, then built-in fallback)
    let workflow = state
        .config
        .workflows_dir
        .as_ref()
        .and_then(|dir| pacgate_workflow::get_workflow_all(&workflow_id, Some(dir.as_path())))
        .or_else(|| pacgate_workflow::get_workflow(&workflow_id))
        .ok_or_else(|| ApiError::not_found("workflow not found"))?;

    // Compose persona prompt from SOUL + explicit persona_id
    let persona_prompt =
        compose_persona_prompt_for_workflow(soul.as_ref(), req.persona_id.as_deref());

    let dd_config = match req.dd_domain.as_deref() {
        Some(raw_domain) => {
            let domain = pacgate_core::dd_domain_from_str(raw_domain).ok_or_else(|| {
                ApiError::bad_request(
                    "invalid dd_domain; expected one of: legal, finance, commercial, product_tech, cybersecurity, hr, tax, regulatory, esg",
                )
            })?;

            Some(
                pacgate_core::dd_config_for_domain(domain).ok_or_else(|| {
                    ApiError::bad_request("dd_domain is recognized but has no configured DD agent")
                })?,
            )
        }
        None => None,
    };

    if dd_config.is_some() {
        tracing::info!(
            workflow_id = %workflow_id.as_str(),
            dd_domain = ?req.dd_domain,
            "injecting DD agent config into workflow execution"
        );
    }

    // Execute the workflow via WorkflowExecutor (per-tenant model overrides)
    let router = state
        .router_for_tenant(&tenant_id)
        .await
        .map_err(ApiError::from)?;
    let executor = pacgate_agent::WorkflowExecutor::new(state.agent_loop.as_ref());
    let result = executor
        .execute_with_router(
            &router,
            &workflow,
            persona_prompt.as_deref(),
            Some(&matter_id),
            dd_config.as_ref(),
        )
        .await
        .map_err(ApiError::from)?;

    // Run-level signals, so a caller does not have to walk `steps` to decide whether
    // the run is usable. Without `failed` and `steps_total`, "2 of 3 steps with step 2
    // failed" and "this workflow has 2 steps" serialise identically.
    //
    // `steps_total` is the DECLARED count, taken before execution: a step that never
    // ran (the loop breaks on the first failure) must still be counted, otherwise the
    // reader cannot tell a truncated run from a short workflow.
    let steps_total = workflow.steps.len();
    let failed = result.steps.iter().any(|s| s.error.is_some());
    // "Delivered" means an artifact-producing step actually SUCCEEDED, not that it
    // tried. The predicate lives on `WorkflowResult` so the test drives this same
    // code path rather than a copy of it.
    let delivered = result.any_step_delivered();

    let body = ExecuteWorkflowResponse {
        round_capped: result.steps.iter().any(|s| s.max_rounds_reached),
        failed,
        delivered,
        steps_total,
        steps_started: result.steps.len(),
        workflow_name: result.workflow_name,
        steps: result
            .steps
            .iter()
            .map(|s| ExecuteStepResult {
                step_name: s.step_name.clone(),
                tool: s.tool.clone(),
                content: s.content.clone(),
                citations: s.citations.clone(),
                tools_used: s.tools_used.clone(),
                tools_failed: s.tools_failed.clone(),
                max_rounds_reached: s.max_rounds_reached,
                error: s.error.clone(),
                declared_tool_missing: s.declared_tool_missing,
            })
            .collect(),
        final_content: result.final_content,
    };

    tracing::info!(
        workflow_id = %workflow_id.as_str(),
        steps = body.steps.len(),
        has_output = body.final_content.is_some(),
        round_capped = %body.round_capped,
        "workflow execution finished"
    );

    Ok(Json(body))
}

/// Compose persona prompt for workflow execution.
/// Reuses the same logic as chat.rs::compose_persona_prompt but in a standalone
/// form to avoid circular dependencies between modules.
fn compose_persona_prompt_for_workflow(
    soul: Option<&SoulPersona>,
    persona_id: Option<&str>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();

    if let Some(s) = soul {
        if !s.system_preamble.is_empty() {
            parts.push(format!("## IDENTITY OVERLAY\n\n{}", s.system_preamble));
        }
        if !s.boundary_rules.is_empty() {
            let rules: Vec<String> = s
                .boundary_rules
                .iter()
                .map(|r| format!("- {}", r.rule))
                .collect();
            parts.push(format!(
                "## BOUNDARY RULES (red lines)\n\n{}",
                rules.join("\n")
            ));
        }
        match s.output_format {
            pacgate_core::OutputFormat::Decision3Part => {
                parts.push("## OUTPUT FORMAT\n\nStructure your response in 3 parts: (1) conclusion, (2) options, (3) recommendation.".to_string());
            }
            pacgate_core::OutputFormat::LegalOpinion3Part => {
                parts.push("## OUTPUT FORMAT\n\nStructure your response in 3 parts: (1) 结论/结论建议, (2) 依据, (3) 待确认事项.".to_string());
            }
            pacgate_core::OutputFormat::Standard => {}
        }
    }

    if let Some(pid) = persona_id {
        if let Ok(uuid) = uuid::Uuid::parse_str(pid) {
            if let Some(practice_persona) = pacgate_persona::list_personas()
                .iter()
                .find(|p| p.id.0 == uuid)
            {
                parts.push(format!(
                    "## PRACTICE AREA INSTRUCTIONS\n\n{}",
                    practice_persona.system_prompt
                ));
            }
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}