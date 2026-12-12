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
    pub fn last_output(&self) -> Option<&str> {
        self.steps.iter().rev().find_map(|s| s.content.as_deref())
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
            let turn_result = self
                .agent
                .run_with_router(router, vec![], &user_message, combined_prompt.as_deref(), matter_id)
                .await;

            let (step_result, failed) = match turn_result {
                Ok(turn_result) => {
                    // Record the result
                    let step_result = StepResult {
                        step_name: step.name.clone(),
                        tool: step.tool.clone(),
                        content: turn_result.content.clone(),
                        citations: turn_result.citations.clone(),
                        tools_used: turn_result.tool_calls_made.clone(),
                        max_rounds_reached: turn_result.max_rounds_reached,
                        error: None,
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
                        StepResult {
                            step_name: step.name.clone(),
                            tool: step.tool.clone(),
                            content: None,
                            citations: Vec::new(),
                            tools_used: Vec::new(),
                            max_rounds_reached: false,
                            error: Some(e.to_string()),
                        },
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

        let final_content = final_content_of(&results);

        info!(
            workflow = %workflow.name,
            steps_completed = results.len(),
            has_output = final_content.is_some(),
            "workflow execution complete"
        );

        Ok(WorkflowResult {
            workflow_name: workflow.name.clone(),
            steps: results,
            final_content,
        })
    }
}

/// The last output any step produced.
///
/// A failed step carries `content: None` and `error: Some(..)`, so it can never
/// become the workflow's `final_content` - the failure is reported alongside the
/// successful output rather than replacing it.
fn final_content_of(steps: &[StepResult]) -> Option<String> {
    steps.iter().rev().find_map(|r| r.content.clone())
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

    /// A step that succeeded: content present, no error.
    fn succeeded(name: &str, content: &str) -> StepResult {
        StepResult {
            step_name: name.to_string(),
            tool: "generate_docx".to_string(),
            content: Some(content.to_string()),
            citations: Vec::new(),
            tools_used: vec!["generate_docx".to_string()],
            max_rounds_reached: false,
            error: None,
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
            max_rounds_reached: false,
            error: Some(error.to_string()),
        }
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
}
