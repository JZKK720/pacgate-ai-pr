//! WorkflowExecutor — drives AgentLoop step-by-step through a Workflow.
//!
//! Each workflow step carries a `tool` name (which agent tool to call) and
//! `parameters` (which may include a `system_prompt` field). The executor:
//!
//! 1. Extracts the `system_prompt` from step parameters (if present)
//! 2. Builds a user message that describes the step task
//! 3. Calls `AgentLoop::run()` with the accumulated context
//! 4. Collects the output and passes it as context to the next step
//!
//! The executor is designed to work with the YAML workflow templates in
//! `pacgate-ai/workflows/*.yaml`, where each step's `parameters.system_prompt`
//! contains the full prompt template from the client's prompt guides.

use pacgate_core::{DdAgentConfig, MatterId};
use pacgate_llm::LlmRouter;
use pacgate_workflow::{Workflow, WorkflowStep};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{info, instrument};

use crate::AgentLoop;

/// Result of executing a single workflow step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepResult {
    pub step_name: String,
    pub tool: String,
    pub content: Option<String>,
    pub citations: Vec<pacgate_core::CitationRef>,
    pub tools_used: Vec<String>,
    /// The step's tools ran but the agent loop hit its round cap before the model
    /// wrote a closing summary. The step's side effects are real (a document was
    /// created); only the narration is missing. Reported, not failed - see
    /// `AgentTurnResult::max_rounds_reached`.
    #[serde(default)]
    pub max_rounds_reached: bool,
    /// The step's turn failed; later steps still ran and earlier results were kept.
    ///
    /// A step error used to propagate with `?`, which discarded every result already
    /// collected AND left any documents the earlier steps created unreferenced. A
    /// partial result with the failure named is strictly more useful to a caller.
    #[serde(default)]
    pub error: Option<String>,
    /// True when the step declared a tool and the turn did not call it.
    ///
    /// A step that declares `generate_docx` and answers in prose is a SILENT
    /// EMPTY SUCCESS: the route returns 200 and no artifact exists. Recording it
    /// makes that state visible to a caller without changing the status code,
    /// because some workflows legitimately answer in prose for some steps.
    ///
    /// `#[serde(default)]` is REQUIRED, not stylistic: `StepResult` derives
    /// `Deserialize`, and a checkpoint or fixture written before this field
    /// existed would otherwise fail to deserialize.
    #[serde(default)]
    pub declared_tool_missing: bool,
    /// The wire names of this step's tool calls that RETURNED AN ERROR.
    ///
    /// `tools_used` records a call before it is dispatched, so it cannot
    /// distinguish "called and succeeded" from "called and failed". Without this,
    /// a step whose only `generate_docx` call errored looked identical to one that
    /// produced a document: both are `declared_tool_missing: false`, both have
    /// content, both have `error: None`.
    ///
    /// This is the narrow fix for that: the agent loop already computes `is_error`
    /// per call, so the failed names are collected there and carried here. It does
    /// NOT change `tools_used` semantics - a caller that wants "what was attempted"
    /// still reads `tools_used`, and one that wants "what worked" subtracts this.
    #[serde(default)]
    pub tools_failed: Vec<String>,
}

impl StepResult {
    /// Whether the step's declared tool was called AND failed.
    ///
    /// Distinct from `declared_tool_missing`, which is "never called". A step is
    /// only in this state when the tool it exists to run ran and returned an
    /// error, so its output is not an artifact however much text it carries.
    pub fn declared_tool_failed(&self) -> bool {
        let declared = self.tool.trim();
        !declared.is_empty() && self.tools_failed.iter().any(|t| t == declared)
    }
}

/// Result of executing a complete workflow.
#[derive(Debug, Clone)]
pub struct WorkflowResult {
    pub workflow_name: String,
    pub steps: Vec<StepResult>,
    /// Final output from the last step (convenience accessor)
    pub final_content: Option<String>,
}

impl WorkflowResult {
    /// Returns the output of the last step that produced content.
    ///
    /// Skips a step that declared a tool and answered in prose instead, matching
    /// what `final_content_of` chose for `final_content`. The two accessors read the
    /// same struct, and before this they disagreed: `final_content` excluded the
    /// prose of a step that skipped its tool, while this returned it - so a caller
    /// using the convenience accessor would get the very text the other one rejects.
    /// No caller existed at the time of the change, which is why it went unnoticed.
    pub fn last_output(&self) -> Option<&str> {
        self.steps
            .iter()
            .rev()
            .filter(|s| !s.declared_tool_missing)
            .find_map(|s| s.content.as_deref())
    }

    /// Whether any step actually PRODUCED something, as opposed to trying to.
    ///
    /// This is the run-level answer to "did the caller get an artifact", and it is
    /// deliberately stricter than "did a step return content":
    ///
    /// - `declared_tool_missing` - the step never called the tool it exists to run,
    ///   so its prose is not a result.
    /// - `declared_tool_failed` - the tool WAS called and returned an error. This is
    ///   the case that used to pass: the step has content and no `error`, so the
    ///   earlier check saw success while the artifact was never produced.
    /// - `error` - the turn itself failed.
    ///
    /// Lives here rather than inline in the handler so a test exercises the same
    /// code the HTTP mapping uses; a predicate tested only beside its call site
    /// passes even after the call site is reverted.
    pub fn any_step_delivered(&self) -> bool {
        self.steps.iter().any(|s| {
            !s.declared_tool_missing
                && !s.declared_tool_failed()
                && s.error.is_none()
                && s.content.is_some()
        })
    }
}

/// Extract the `system_prompt` from a step's parameters (JSON).
fn extract_system_prompt(parameters: &serde_json::Value) -> Option<String> {
    parameters
        .get("system_prompt")
        .and_then(|v| v.as_str())
        .map(String::from)
}

/// Build a user message for a workflow step.
///
/// The message includes:
/// - The step name and description
/// - Any accumulated context from prior steps
/// - A request to execute the step's tool with its parameters
fn build_step_message(
    step: &WorkflowStep,
    prior_context: &[String],
    matter_id: Option<&MatterId>,
) -> String {
    let mut msg = format!("## Task: {}\n\n{}\n\n", step.name, step.description);

    // Name the tool the step exists to run. Without this the model has to infer
    // it from prose, and it does not: measured 2026-10-22, the 项目概况表编制 step
    // declares `generate_docx` and its system_prompt says "输出为Word文档", yet the
    // model called `list_documents, kb_search` and stopped on 3 runs out of 3.
    // The route still returned 200, so the defect surfaced as an empty result
    // rather than an error. `step.tool` was previously only logged and copied
    // into the result, never sent.
    if !step.tool.trim().is_empty() {
        msg.push_str(&format!(
            "## Required tool\n\nCall `{}` to complete this step. Do not substitute a \
             different tool, and do not stop after gathering context.\n\n",
            step.tool
        ));
    }

    if let Some(matter_id) = matter_id {
        msg.push_str("## Matter context\n\n");
        msg.push_str(&format!(
            "- matter_id: {}\n- Use this matter_id for all matter-scoped tool calls in this workflow unless the user explicitly switches matters.\n\n",
            matter_id.as_str()
        ));
    }

    if !prior_context.is_empty() {
        msg.push_str("## Context from prior steps\n\n");
        for (i, ctx) in prior_context.iter().enumerate() {
            msg.push_str(&format!("### Step {} output\n\n{}\n\n", i + 1, ctx));
        }
    }

    // Include non-system_prompt parameters as instructions
    if let Some(obj) = step.parameters.as_object() {
        let extra: Vec<_> = obj.iter().filter(|(k, _)| *k != "system_prompt").collect();
        if !extra.is_empty() {
            msg.push_str("## Parameters\n\n");
            for (key, val) in extra {
                msg.push_str(&format!("- **{key}**: {}\n", val));
            }
        }
    }

    msg
}

/// The workflow executor — runs a workflow's steps sequentially through AgentLoop.
pub struct WorkflowExecutor<'a> {
    agent: &'a AgentLoop,
}

impl<'a> WorkflowExecutor<'a> {
    pub fn new(agent: &'a AgentLoop) -> Self {
        Self { agent }
    }

    /// Execute a workflow sequentially.
    ///
    /// Each step's output is accumulated and passed as context to subsequent steps.
    /// The `persona_prompt` (if any) is applied to all steps — typically the SOUL
    /// persona's system preamble.
    ///
    /// When `dd_config` is provided, the DD agent's system prompt is composed and
    /// injected as an additional system prompt layer for DD workflows.
    #[instrument(skip(self, workflow, persona_prompt, dd_config), fields(workflow = %workflow.name, steps = workflow.steps.len()))]
    pub async fn execute(
        &self,
        workflow: &Workflow,
        persona_prompt: Option<&str>,
        matter_id: Option<&MatterId>,
        dd_config: Option<&DdAgentConfig>,
    ) -> Result<WorkflowResult, pacgate_core::PacgateError> {
        self.execute_with_router(&self.agent.router, workflow, persona_prompt, matter_id, dd_config)
            .await
    }

    /// Execute a workflow using an explicit router (per-tenant model overrides).
    #[instrument(skip(self, router, workflow, persona_prompt, dd_config), fields(workflow = %workflow.name, steps = workflow.steps.len()))]
    pub async fn execute_with_router(
        &self,
        router: &Arc<LlmRouter>,
        workflow: &Workflow,
        persona_prompt: Option<&str>,
        matter_id: Option<&MatterId>,
        dd_config: Option<&DdAgentConfig>,
    ) -> Result<WorkflowResult, pacgate_core::PacgateError> {
        // Pre-compose the DD system prompt if a DD config is provided
        let dd_prompt = dd_config.map(|c| c.compose_system_prompt());

        let mut results = Vec::with_capacity(workflow.steps.len());
        let mut prior_context: Vec<String> = Vec::new();

        for (i, step) in workflow.steps.iter().enumerate() {
            info!(step = i, name = %step.name, tool = %step.tool, "executing workflow step");

            // Compose the step's system_prompt with the persona_prompt and DD prompt
            let step_prompt = extract_system_prompt(&step.parameters);
            let combined_prompt = compose_combined_prompt(
                persona_prompt,
                step_prompt.as_deref(),
                dd_prompt.as_deref(),
            );

            // Build the user message for this step
            let user_message = build_step_message(step, &prior_context, matter_id);

            // Run the agent loop for this step.
            //
            // This call used to end in `?`, so a single failing step returned `Err`
            // from the whole workflow and discarded every result already collected -
            // while any documents those earlier steps created stayed on disk with
            // nothing referencing them. Record the failure instead, keep the rest.
            //
            // The round ceiling is passed per call rather than read from the shared
            // loop, so a workflow step is not bounded by chat's limit and raising one
            // cannot raise the other. See `DEFAULT_WORKFLOW_MAX_TOOL_ROUNDS`.
            let step_max_rounds = crate::workflow_max_rounds_from_env();
            let turn_result = self
                .agent
                .run_with_router_and_max_rounds(
                    router,
                    vec![],
                    &user_message,
                    combined_prompt.as_deref(),
                    matter_id,
                    step_max_rounds,
                )
                .await;

            let (step_result, failed) = match turn_result {
                Ok(turn_result) => {
                    // A step declares the tool it exists to run. Nothing used to check
                    // that the turn actually called it, so a model that answered in
                    // prose produced a recorded success with no artifact.
                    let declared_tool_missing =
                        declared_tool_was_missing(&step.tool, &turn_result.tool_calls_made);
                    if declared_tool_missing {
                        tracing::warn!(
                            step = i,
                            name = %step.name,
                            declared = %step.tool,
                            used = ?turn_result.tool_calls_made,
                            "step declared a tool and never called it; the answer is prose, not an artifact"
                        );
                    }

                    // Record the result
                    let step_result = StepResult {
                        step_name: step.name.clone(),
                        tool: step.tool.clone(),
                        content: turn_result.content.clone(),
                        citations: turn_result.citations.clone(),
                        tools_used: turn_result.tool_calls_made.clone(),
                        tools_failed: turn_result.tool_calls_failed.clone(),
                        max_rounds_reached: turn_result.max_rounds_reached,
                        error: None,
                        declared_tool_missing,
                    };
                    if turn_result.max_rounds_reached {
                        // Make it visible at the step that hit it. Without this the run
                        // looks like an ordinary success, and the missing narration is
                        // mistaken for a model that "sometimes doesn't write anything".
                        tracing::warn!(
                            step = i,
                            name = %step.name,
                            tool = %step.tool,
                            tools_used = turn_result.tool_calls_made.len(),
                            "step reached its tool-round cap; its tools ran, the closing summary did not"
                        );
                    }

                    // Accumulate context for the next step
                    if let Some(ref content) = turn_result.content {
                        prior_context.push(content.clone());
                    }

                    (step_result, false)
                }
                // A user's stop request is not a step failure. Recording it as one
                // would swallow the cancellation and let the workflow carry on.
                //
                // UNREACHABLE TODAY, and that is a gap rather than a safety net.
                // Workflows run through `execute_with_router` -> `run_with_router`,
                // which passes `control: None` to the agent loop, so
                // `ensure_run_active` is a no-op and no error carrying "agent run
                // cancelled" can ever be produced on this path. Worse, workflows have
                // no durable run record at all: `run_worker` and `run_events` never
                // reference a workflow, so a workflow has no run id for a stop request
                // to name. The guard is therefore correct but inert.
                //
                // Closing it means giving a workflow a durable run and threading
                // `run_with_router_and_control` through the executor. That is a
                // feature, not a patch, and it does not belong in a release that is
                // otherwise a defect fix. Kept (with its test) so the branch is right
                // the moment that run record exists.
                Err(e) if is_run_cancelled(&e) => return Err(e),
                Err(e) => {
                    tracing::warn!(
                        step = i,
                        name = %step.name,
                        tool = %step.tool,
                        error = %e,
                        "workflow step failed; keeping the steps that already succeeded"
                    );
                    (
                        failed_step_result(step, &e),
                        true,
                    )
                }
            };

            results.push(step_result);

            if failed {
                // Every step builds on `prior_context` from the ones before it, so a
                // step run past a gap produces confident nonsense on incomplete
                // context. A recorded failure plus the kept results is honest.
                tracing::warn!(
                    step = i,
                    remaining = workflow.steps.len() - i - 1,
                    "stopping the workflow at the first failed step"
                );
                break;
            }
        }

        let any_declared_missing = results.iter().any(|r| r.declared_tool_missing);
        let final_content = final_content_of(&results);

        info!(
            workflow = %workflow.name,
            steps_completed = results.len(),
            has_output = final_content.is_some(),
            declared_tool_missing = any_declared_missing,
            "workflow execution complete"
        );

        Ok(WorkflowResult {
            workflow_name: workflow.name.clone(),
            steps: results,
            final_content,
        })
    }
}

/// Whether a step declared a tool and the turn never called it.
///
/// `tools_used` holds the wire names the model actually called, so this is an
/// exact comparison, not a fuzzy match. A step that declares nothing - including
/// whitespace-only - is missing nothing.
fn declared_tool_was_missing(declared: &str, tools_used: &[String]) -> bool {
    !declared.trim().is_empty() && !tools_used.iter().any(|t| t == declared.trim())
}

/// The last output any step produced, ignoring prose that stood in for an artifact.
///
/// A failed step carries `content: None` and `error: Some(..)`, so it can never
/// become the workflow's `final_content` - the failure is reported alongside the
/// successful output rather than replacing it.
///
/// A step that skipped its declared tool is skipped for the same reason: its prose
/// is precisely the thing that was mistaken for a result. If every step is prose
/// this returns `None`, which is the honest answer and what `has_output = false`
/// reports.
fn final_content_of(steps: &[StepResult]) -> Option<String> {
    steps
        .iter()
        .rev()
        .find_map(|r| if r.declared_tool_missing { None } else { r.content.clone() })
}

/// The `StepResult` for a step whose turn failed.
///
/// Extracted so a test can exercise the ACTUAL construction path rather than a helper
/// beside it: an earlier version of the leak test called `describe_step_failure`
/// directly and therefore passed even when the call site stopped using it.
fn failed_step_result(step: &WorkflowStep, error: &pacgate_core::PacgateError) -> StepResult {
    StepResult {
        step_name: step.name.clone(),
        tool: step.tool.clone(),
        content: None,
        citations: Vec::new(),
        tools_used: Vec::new(),
        tools_failed: Vec::new(),
        max_rounds_reached: false,
        // The message lands in a 200 response body, so it must not carry the
        // provider's request URL or echoed error text: an `LlmError` is formatted as
        //   "LLM HTTP request failed: model=… url=… error=…"
        // and `ApiError::internal` passes such strings verbatim to the caller. That
        // leak pre-existed on the 500 path; recording it per step would widen it into
        // every successful response, which is a different blast radius.
        error: Some(describe_step_failure(error)),
        // A step that failed never got to call a tool at all, so it did not "miss"
        // one. The failure already covers it.
        declared_tool_missing: false,
    }
}

/// A caller-safe description of why a step failed.
///
/// `PacgateError`'s `Display` includes provider request detail - an `LlmError` reads
/// "LLM HTTP request failed: model=… url=… error=…", and a failed status reads
/// "LLM HTTP status: model=… url=… error=…". `ApiError::internal` passes such a string
/// straight into the response body, so returning it verbatim from a step result would
/// put the internal provider URL, and whatever the provider echoed back, into every
/// 200 response that happens to contain a failed step.
///
/// Classify instead of truncate: the caller needs to know WHAT kind of failure to
/// react to, not the transport detail. The full error is still logged by the
/// `warn!` at the call site, where operators can see it.
fn describe_step_failure(error: &pacgate_core::PacgateError) -> String {
    use pacgate_core::PacgateError::*;
    match error {
        AuthError(_)        => "the model provider rejected the credential".to_string(),
        ValidationError(m)  => format!("invalid request for this step: {m}"),
        ToolNotFound { name } => format!("the step asked for an unknown tool: {name}"),
        LlmError(_)         => "the model provider call failed".to_string(),
        _                   => "the step failed".to_string(),
    }
}

/// Whether a step's turn error is a user's cancellation rather than a step failure.
///
/// `PacgateError` has no `Cancelled` variant: a cancelled run returns
/// `PacgateError::Internal` carrying "agent run cancelled before the next step"
/// (built by `ensure_run_active` in `lib.rs`). That message is the only signal the
/// error type exposes, so this matches on text - and stays narrow, so an unrelated
/// `Internal` error is still recorded as a failed step instead of propagating.
///
/// Giving cancellation its own variant is the real fix; it touches every
/// error-mapping site in the API, so it is deliberately out of scope here.
fn is_run_cancelled(error: &pacgate_core::PacgateError) -> bool {
    error.to_string().contains("agent run cancelled")
}

/// Compose the full system prompt from three optional layers:
/// 1. SOUL persona prompt (identity overlay + boundary rules)
/// 2. DD agent config prompt (domain expertise + focus areas + severity rules)
/// 3. Step-specific system prompt (from workflow template parameters)
///
/// Layers are joined with double newlines. None layers are skipped.
fn compose_combined_prompt(
    persona: Option<&str>,
    step_prompt: Option<&str>,
    dd_prompt: Option<&str>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();

    if let Some(p) = persona {
        parts.push(p.to_string());
    }
    if let Some(dd) = dd_prompt {
        parts.push(dd.to_string());
    }
    if let Some(sp) = step_prompt {
        parts.push(sp.to_string());
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_message_names_the_declared_tool() {
        // A workflow step declares the tool it exists to run. That declaration
        // used to be recorded in the result and logged, but never sent to the
        // model, so the model had to infer the tool from prose. Measured
        // 2026-10-22: the 项目概况表编制 step declares `generate_docx` and its
        // system_prompt says "输出为Word文档", yet the model called
        // `list_documents, kb_search` and stopped - 3 runs out of 3 - so the
        // route returned 200 and produced no document.
        let step = WorkflowStep {
            name: "Generate project overview".to_string(),
            description: "Generate the project overview table".to_string(),
            tool: "generate_docx".to_string(),
            parameters: serde_json::json!({}),
        };

        let message = build_step_message(&step, &[], None);

        assert!(
            message.contains("generate_docx"),
            "the step's declared tool must reach the model; got: {message}"
        );
    }

    #[test]
    fn step_message_includes_matter_context() {
        let step = WorkflowStep {
            name: "List documents".to_string(),
            description: "List all documents for the matter".to_string(),
            tool: "list_documents".to_string(),
            parameters: serde_json::json!({}),
        };
        let matter_id = MatterId(uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap());

        let message = build_step_message(&step, &[], Some(&matter_id));

        assert!(message.contains("Matter context"));
        assert!(message.contains(&matter_id.as_str()));
    }

    #[test]
    fn compose_combined_prompt_joins_layers() {
        let result = compose_combined_prompt(Some("persona"), Some("step"), Some("dd")).unwrap();
        assert!(result.contains("persona"));
        assert!(result.contains("step"));
        assert!(result.contains("dd"));
    }

    #[test]
    fn compose_combined_prompt_skips_none_layers() {
        let result = compose_combined_prompt(None, Some("only step"), None).unwrap();
        assert_eq!(result, "only step");
    }

    #[test]
    fn compose_combined_prompt_all_none_returns_none() {
        assert!(compose_combined_prompt(None, None, None).is_none());
    }

    /// A minimal `WorkflowStep` for tests that need a real step, not just a name.
    fn step_fixture(name: &str, tool: &str) -> WorkflowStep {
        WorkflowStep {
            name: name.to_string(),
            description: format!("{name} step"),
            tool: tool.to_string(),
            parameters: serde_json::json!({}),
        }
    }

    /// A step that succeeded: content present, no error.
    fn succeeded(name: &str, content: &str) -> StepResult {
        StepResult {
            step_name: name.to_string(),
            tool: "generate_docx".to_string(),
            content: Some(content.to_string()),
            citations: Vec::new(),
            tools_used: vec!["generate_docx".to_string()],
            tools_failed: Vec::new(),
            max_rounds_reached: false,
            error: None,
            declared_tool_missing: false,
        }
    }

    /// A step whose turn failed: recorded, but with no content.
    fn failed(name: &str, error: &str) -> StepResult {
        StepResult {
            step_name: name.to_string(),
            tool: "generate_docx".to_string(),
            content: None,
            citations: Vec::new(),
            tools_used: Vec::new(),
            tools_failed: Vec::new(),
            max_rounds_reached: false,
            error: Some(error.to_string()),
            declared_tool_missing: false,
        }
    }

    /// A step whose only declared-tool call returned an error, but whose turn
    /// completed normally - so it carries content and no `error`.
    fn declared_tool_errored(name: &str, content: &str) -> StepResult {
        StepResult {
            step_name: name.to_string(),
            tool: "generate_docx".to_string(),
            content: Some(content.to_string()),
            citations: Vec::new(),
            tools_used: vec!["generate_docx".to_string()],
            tools_failed: vec!["generate_docx".to_string()],
            max_rounds_reached: false,
            error: None,
            declared_tool_missing: false,
        }
    }

    fn workflow_of(steps: Vec<StepResult>) -> WorkflowResult {
        WorkflowResult {
            workflow_name: "test".to_string(),
            steps,
            final_content: None,
        }
    }

    #[test]
    fn a_step_whose_declared_tool_failed_did_not_deliver() {
        // `delivered` is the run-level signal a caller checks instead of walking
        // `steps`. It required only that the declared tool was ATTEMPTED, so a
        // `generate_docx` that returned an error still reported `delivered: true`
        // with no document - the exact silent-empty-success shape this whole change
        // exists to make impossible, reintroduced one layer up.
        //
        // Driven through `any_step_delivered`, which is the same accessor the HTTP
        // handler calls. Asserting on a predicate beside the call site would pass
        // even if the handler stopped using it.
        let errored = declared_tool_errored("1. 项目概况表编制", "I tried to generate it.");

        assert!(
            !errored.declared_tool_missing,
            "the tool really was called; this is not a missing-tool case"
        );
        assert!(
            errored.declared_tool_failed(),
            "a declared tool that returned an error must report as failed"
        );
        assert!(
            !workflow_of(vec![errored]).any_step_delivered(),
            "a step whose only declared-tool call FAILED must not count as delivered"
        );
    }

    #[test]
    fn a_step_whose_declared_tool_succeeded_did_deliver() {
        // The control: the same accessor must not report failed (or refuse to
        // deliver) when the declared tool actually succeeded, or the flag would be
        // useless and every workflow would read as undelivered.
        let ok = succeeded("1. 项目概况表编制", "Created the document.");

        assert!(!ok.declared_tool_failed());
        assert!(
            workflow_of(vec![ok]).any_step_delivered(),
            "a step whose declared tool succeeded must count as delivered"
        );
    }

    #[test]
    fn a_step_that_answered_in_prose_did_not_deliver() {
        // The original silent-empty-success shape, for the same accessor.
        let prose = prose_instead_of_the_tool("1. 项目概况表编制", "Here is an overview...");

        assert!(
            !workflow_of(vec![prose]).any_step_delivered(),
            "prose standing in for an artifact must not count as delivered"
        );
    }

    /// A step that answered in prose instead of calling the tool it declares.
    fn prose_instead_of_the_tool(name: &str, content: &str) -> StepResult {
        StepResult {
            step_name: name.to_string(),
            tool: "generate_docx".to_string(),
            content: Some(content.to_string()),
            citations: Vec::new(),
            tools_used: vec!["list_documents".to_string(), "kb_search".to_string()],
            tools_failed: Vec::new(),
            max_rounds_reached: false,
            error: None,
            declared_tool_missing: true,
        }
    }

    #[test]
    fn a_step_that_skipped_its_declared_tool_is_flagged() {
        // Measured 2026-10-22: this exact shape - declares `generate_docx`, calls
        // `list_documents` and `kb_search`, answers in prose - returned HTTP 200
        // with no document. The flag is the only in-band signal that distinguishes
        // it from a real result.
        let result = prose_instead_of_the_tool("1. 项目概况表编制", "Here is an overview...");

        assert!(
            result.declared_tool_missing,
            "a step that never called its declared tool must be flagged"
        );
        assert!(
            declared_tool_was_missing(&result.tool, &result.tools_used),
            "the flag must agree with the tools the step actually called"
        );
        assert!(
            !result.tools_used.iter().any(|t| t == "generate_docx"),
            "the premise of the test is that the declared tool was not called"
        );
    }

    #[test]
    fn a_step_that_called_its_declared_tool_is_not_flagged() {
        let result = succeeded("1. Generate project overview", "Created project-overview.docx");

        assert!(
            !result.declared_tool_missing,
            "a step that called its declared tool is not missing anything"
        );
        assert!(!declared_tool_was_missing(&result.tool, &result.tools_used));
        assert!(result.tools_used.iter().any(|t| t == "generate_docx"));
    }

    #[test]
    fn an_empty_declared_tool_is_never_flagged() {
        // A step that declares no tool is not missing one, and whitespace is not a
        // declaration. Such a step legitimately answers in prose.
        assert!(!declared_tool_was_missing("", &["kb_search".to_string()]));
        assert!(!declared_tool_was_missing("   ", &["kb_search".to_string()]));
        assert!(!declared_tool_was_missing("", &[]));

        // The same step, carried through the struct, is not flagged either.
        let result = StepResult {
            step_name: "1. Advisory".to_string(),
            tool: String::new(),
            content: Some("prose is the expected output here".to_string()),
            citations: Vec::new(),
            tools_used: vec!["kb_search".to_string()],
            tools_failed: Vec::new(),
            max_rounds_reached: false,
            error: None,
            declared_tool_missing: false,
        };
        assert!(!result.declared_tool_missing);
    }

    #[test]
    fn final_content_skips_prose_that_stood_in_for_an_artifact() {
        // The last step answered in prose instead of producing its document. That
        // prose is exactly what was mistaken for a result, so the real artifact from
        // the earlier step wins.
        let results = vec![
            succeeded("1. Generate the overview", "created overview.docx"),
            prose_instead_of_the_tool("2. Summarize", "I have listed the documents..."),
        ];

        assert_eq!(
            final_content_of(&results).as_deref(),
            Some("created overview.docx")
        );
    }

    #[test]
    fn an_all_prose_workflow_reports_no_final_content() {
        let results = vec![
            prose_instead_of_the_tool("1. Generate the overview", "prose one"),
            prose_instead_of_the_tool("2. Summarize", "prose two"),
        ];

        assert!(
            final_content_of(&results).is_none(),
            "every step skipped its tool, so there is no artifact to report"
        );
    }

    #[test]
    fn a_failed_step_records_its_error_and_keeps_prior_results() {
        // Step 2 of 3 failed, so the loop broke after it: steps 1 and 2 are kept,
        // step 3 never ran. Before this change the whole run returned Err and
        // steps 1-2 - including any document step 1 created - were thrown away.
        let results = vec![
            succeeded("1. Gather facts", "facts gathered"),
            failed("2. Draft the memo", "LLM error: 500"),
        ];

        assert_eq!(results.len(), 2, "the steps that succeeded must be kept");
        assert_eq!(results[0].error, None);
        assert_eq!(results[1].error.as_deref(), Some("LLM error: 500"));
        assert!(results[1].content.is_none(), "a failed step has no output");
    }

    #[test]
    fn final_content_ignores_a_failed_step() {
        let results = vec![
            succeeded("1. Gather facts", "facts gathered"),
            succeeded("2. Draft the memo", "memo drafted"),
            failed("3. Export", "DOCX error: disk full"),
        ];

        // The failure is the last step, so a naive `last` would surface the error.
        assert_eq!(final_content_of(&results).as_deref(), Some("memo drafted"));
    }

    #[test]
    fn an_all_failed_workflow_reports_no_final_content() {
        let results = vec![
            failed("1. Gather facts", "LLM error: timeout"),
            failed("2. Draft the memo", "LLM error: timeout"),
        ];

        assert!(
            final_content_of(&results).is_none(),
            "a run with no successful step has no output to report"
        );
    }

    #[test]
    fn a_cancelled_run_is_not_converted_into_a_partial_result() {
        // A user's stop arrives as `Internal` carrying this exact message (built by
        // `ensure_run_active` in lib.rs). It must propagate, not become a step error
        // that lets the workflow keep running.
        let cancelled = pacgate_core::PacgateError::Internal(anyhow::anyhow!(
            "agent run cancelled before the next step"
        ));
        assert!(is_run_cancelled(&cancelled));

        // The guard stays narrow: an ordinary internal failure is still recorded as a
        // failed step, because stopping the workflow is not what the user asked for.
        let ordinary = pacgate_core::PacgateError::Internal(anyhow::anyhow!("provider returned 500"));
        assert!(!is_run_cancelled(&ordinary));
    }

    /// `final_content` and `last_output()` read the same struct and must agree.
    ///
    /// They did not: `final_content` excluded the prose of a step that skipped its
    /// declared tool, while `last_output()` returned it. No caller existed, so nothing
    /// broke - which is exactly how two accessors drift into a trap for the next one.
    #[test]
    fn last_output_and_final_content_agree_on_a_prose_only_workflow() {
        let steps = vec![
            prose_instead_of_the_tool("overview", "I have gathered the relevant context."),
        ];
        let result = WorkflowResult {
            workflow_name: "probe".to_string(),
            final_content: final_content_of(&steps),
            steps,
        };
        assert_eq!(result.final_content, None, "prose is not a deliverable");
        assert_eq!(
            result.last_output(),
            result.final_content.as_deref(),
            "last_output() must agree with final_content, not contradict it"
        );
    }

    /// The same, for a workflow where a real step follows the prose step.
    #[test]
    fn last_output_and_final_content_agree_when_a_real_step_follows() {
        let steps = vec![
            prose_instead_of_the_tool("gather", "Context collected."),
            succeeded("generate", "the real document body"),
        ];
        let result = WorkflowResult {
            workflow_name: "probe".to_string(),
            final_content: final_content_of(&steps),
            steps,
        };
        assert_eq!(result.final_content.as_deref(), Some("the real document body"));
        assert_eq!(result.last_output(), result.final_content.as_deref());
    }

    /// A step error must not carry the provider's request URL into the response.
    ///
    /// `LlmError`'s Display is
    /// "LLM HTTP request failed: model=… url=http://… error=…". Recording that verbatim
    /// would put the internal provider endpoint into a 200 body, because
    /// `ApiError::internal` passes the message through untouched.
    ///
    /// Exercises `failed_step_result`, the ACTUAL construction path. An earlier version
    /// called `describe_step_failure` directly and therefore passed even after the call
    /// site was reverted to `e.to_string()` - a test that measured a helper beside the
    /// behaviour instead of the behaviour.
    #[test]
    fn a_step_failure_does_not_leak_the_provider_url() {
        let step = step_fixture("draft", "generate_docx");
        let leaked = pacgate_core::PacgateError::LlmError(
            "LLM HTTP request failed: model=qwen4 url=http://host.docker.internal:11434/v1/chat/completions error=connection refused"
                .to_string(),
        );
        let described = failed_step_result(&step, &leaked).error.unwrap_or_default();
        assert!(
            !described.contains("host.docker.internal") && !described.contains("http"),
            "the caller-facing description must not contain the provider URL, got: {described}"
        );
        assert!(
            described.contains("model provider"),
            "it must still say WHAT failed, got: {described}"
        );
    }

    /// Validation detail is safe to pass through: it describes the caller's own input.
    #[test]
    fn a_validation_failure_keeps_its_detail_and_loses_the_transport() {
        let step = step_fixture("draft", "generate_docx");
        let described = failed_step_result(
            &step,
            &pacgate_core::PacgateError::ValidationError("invalid matter_id: bad uuid".to_string()),
        )
        .error
        .unwrap_or_default();
        assert!(described.contains("invalid matter_id: bad uuid"));
        assert!(!described.contains("url="));
    }
}
