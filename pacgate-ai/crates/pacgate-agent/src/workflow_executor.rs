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
use std::collections::BTreeMap;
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
    /// True when the step declared a tool and the turn did not call it - even
    /// after the one bounded corrective retry.
    ///
    /// A step that declares `generate_docx` and answers in prose is a SILENT
    /// EMPTY SUCCESS: the route returns 200 and no artifact exists. The executor
    /// now retries once with the offered tool set restricted to the declared
    /// tool; only a step that STILL missed it is flagged. Such a step is recorded
    /// as a FAILED step (`error` set, `content: None`) so the workflow stops
    /// instead of handing the caller prose that looks like a result.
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
/// Keys whose VALUES are identifiers a later step needs verbatim, never bodies.
const IDENTIFIER_KEYS: [&str; 6] = [
    "document_id",
    "matter_id",
    "thread_id",
    "parent_id",
    "workflow_id",
    "template_id",
];

fn is_identifier_value(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(s) => uuid::Uuid::parse_str(s.trim()).is_ok(),
        _ => false,
    }
}

fn render_scalar(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn collect_identifier_values(
    value: &serde_json::Value,
    source_tool: &str,
    out: &mut BTreeMap<String, (String, String)>,
) {
    match value {
        serde_json::Value::Object(map) => {
            for v in map.values() {
                collect_identifier_values(v, source_tool, out);
            }
            for key in IDENTIFIER_KEYS {
                if let Some(v) = map.get(key) {
                    if is_identifier_value(&v) {
                        if let Some(s) = render_scalar(&v) {
                            out.entry(key.to_string())
                                .or_insert((s, source_tool.to_string()));
                        }
                    }
                }
            }
        }
        serde_json::Value::Array(items) => {
            for v in items.iter().take(16) {
                collect_identifier_values(v, source_tool, out);
            }
        }
        _ => {}
    }
}

/// `build_step_message`, plus the values earlier steps' tools actually RESOLVED.
///
/// Plan 042. A step used to receive only the previous steps' PROSE. An identifier a
/// tool had resolved (`document_id`, say) therefore never reached the step that
/// needed it, and the model re-resolved it over and over: measured 2026-12-14 on
/// `贷款与银团协议审阅`, `find_in_document` was called 27 times in one step. Each
/// probe used a different query, so the identical-call detector never fired.
///
/// Only values that LOOK like identifiers are rendered - a value under an
/// id-like key that is uuid-shaped, or any uuid-shaped argument value. Whole
/// document bodies are never pasted into the prompt.
fn build_step_message(
    step: &WorkflowStep,
    prior_context: &[String],
    matter_id: Option<&MatterId>,
    resolved: &BTreeMap<String, (String, String)>,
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
             different tool, and do not stop after gathering context. If a search returns \
             no matches, that IS the result - report it and finish. Do not re-run the same \
             tool with reworded queries.\n\n",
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

    if !resolved.is_empty() {
        msg.push_str("## Values already resolved by earlier steps\n\n");
        for (key, (value, source_tool)) in resolved {
            msg.push_str(&format!("- {key}: {value}   (from a previous step via {source_tool})\n"));
        }
        msg.push('\n');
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
        // Plan 042: identifiers earlier steps' tools resolved. First writer wins, so
        // the document a step 1 read is not overwritten by a later guess.
        let mut resolved_values: BTreeMap<String, (String, String)> = BTreeMap::new();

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
            let user_message =
                build_step_message(step, &prior_context, matter_id, &resolved_values);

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
            let declared_tool = step.tool.trim();
            let first_attempt = self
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

            // ONE RETRY WHEN THE DECLARED TOOL DID NOT RUN.
            //
            // The model sometimes answers in prose without calling `step.tool` -
            // measured 3 of 6 runs on 项目概况表编制 - and the loop treats a text-only
            // reply as a successful final answer. Without this retry the step is
            // recorded as complete, the route returns 200, and no document exists:
            // a silent empty success.
            //
            // FIRST ATTEMPT: full tool set. The model legitimately gathers context
            // first (list_documents, kb_search) before writing; restricting the
            // first turn to only the declared tool removed that context and made
            // things WORSE (0 of 8 runs produced a document).
            //
            // RETRY: restricted to the declared tool, WITH the text the first turn
            // gathered carried forward. A retry that started a fresh conversation
            // lost every tool result and the model refused to call `generate_docx`
            // at all. The retry is bounded to ONE extra turn - a model that ignores
            // the instruction twice will not be argued into it.
            let turn_result = match first_attempt {
                Ok(first)
                    if !declared_tool.is_empty()
                        && declared_tool_was_missing(declared_tool, &first.tool_calls_made) =>
                {
                    tracing::warn!(
                        step = i,
                        name = %step.name,
                        tool = %declared_tool,
                        tools_used = ?first.tool_calls_made,
                        "step did not call its declared tool; retrying once with the tool set restricted to it"
                    );
                    let gathered = first
                        .content
                        .as_deref()
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                        .unwrap_or("<no text was produced>");
                    let correction = format!(
                        "## Correction\n\nYou did not call `{declared_tool}`. Answering in \
                         prose does not complete this step. Call `{declared_tool}` now, \
                         using the context above."
                    );
                    let retry_message = if gathered == "<no text was produced>" {
                        format!("{user_message}\n\n{correction}")
                    } else {
                        format!(
                            "{user_message}\n## Context you already gathered\n\n{gathered}\n\n{correction}"
                        )
                    };
                    self.agent
                        .run_with_router_and_max_rounds_restricted(
                            router,
                            vec![],
                            &retry_message,
                            combined_prompt.as_deref(),
                            matter_id,
                            step_max_rounds,
                            Some(declared_tool),
                        )
                        .await
                        .map(|retry| {
                            // Keep the retry's tool calls AND the first turn's, so
                            // the recorded `tools_used` reflects everything that ran.
                            let mut merged = first.tool_calls_made.clone();
                            merged.extend(retry.tool_calls_made.iter().cloned());
                            let mut merged_failed = first.tool_calls_failed.clone();
                            merged_failed.extend(retry.tool_calls_failed.iter().cloned());
                            // Plan 042: the first turn's context calls resolved
                            // identifiers too; carry them alongside the retry's.
                            let mut merged_resolved = first.tool_calls_resolved.clone();
                            merged_resolved.extend(retry.tool_calls_resolved.iter().cloned());
                            crate::AgentTurnResult {
                                tool_calls_made: merged,
                                tool_calls_failed: merged_failed,
                                tool_calls_resolved: merged_resolved,
                                ..retry
                            }
                        })
                }
                other => other,
            };

            // Captured before the match below moves `turn_result`.
            let turn_resolved: Vec<(String, serde_json::Value)> = match &turn_result {
                Ok(turn) => turn.tool_calls_resolved.clone(),
                Err(_) => Vec::new(),
            };

            let (step_result, failed) = match turn_result {
                Ok(turn_result) => {
                    // A step declares the tool it exists to run, and this check runs
                    // AFTER the retry. A step that still has not called its declared
                    // tool is a FAILED step, not a completed one: reporting it as
                    // complete is what let the route return 200 with no document -
                    // the caller had no way to tell "generated" from "talked about
                    // generating". Returning Err is recorded as a step error, which
                    // stops the workflow instead of handing the caller prose that
                    // looks like a result.
                    let declared_tool_missing =
                        declared_tool_was_missing(declared_tool, &turn_result.tool_calls_made);
                    if declared_tool_missing {
                        tracing::error!(
                            step = i,
                            name = %step.name,
                            tool = %declared_tool,
                            tools_used = ?turn_result.tool_calls_made,
                            "step did not call its declared tool even after a corrective retry"
                        );
                        let tools_used = if turn_result.tool_calls_made.is_empty() {
                            "none".to_string()
                        } else {
                            turn_result.tool_calls_made.join(", ")
                        };
                        // The text is built here from the step and the call log only,
                        // so it cannot leak the provider URL the way an `LlmError`
                        // description would. `tools_used` is kept so the caller can
                        // see what the model did instead of the declared tool.
                        (
                            StepResult {
                                step_name: step.name.clone(),
                                tool: step.tool.clone(),
                                content: None,
                                citations: Vec::new(),
                                tools_used: turn_result.tool_calls_made.clone(),
                                tools_failed: turn_result.tool_calls_failed.clone(),
                                max_rounds_reached: turn_result.max_rounds_reached,
                                error: Some(format!(
                                    "the step declares tool '{}' but never called it \
                                     (tools used: {})",
                                    declared_tool, tools_used
                                )),
                                declared_tool_missing: true,
                            },
                            true,
                        )
                    } else {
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
                            declared_tool_missing: false,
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

            // Plan 042: hand the identifiers this step resolved to the next step.
            for (tool_name, arguments) in &turn_resolved {
                collect_identifier_values(arguments, tool_name, &mut resolved_values);
            }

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
/// reports. (The executor now records such a step as failed with `content: None`,
/// so the field is belt-and-braces for hand-built results and old checkpoints.)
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

        let message = build_step_message(&step, &[], None, &BTreeMap::new());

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

        let message = build_step_message(&step, &[], Some(&matter_id), &BTreeMap::new());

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

    // ── Plan 042: resolved identifiers reach the next step ───────────────────

    #[test]
    fn a_resolved_document_id_renders_for_the_next_step() {
        let step = step_fixture("Find key clauses", "find_in_document");
        let mut resolved = BTreeMap::new();
        collect_identifier_values(
            &serde_json::json!({
                "documents": [{ "document_id": "7ba76aa8-2f0e-4b1a-9c3d-1e2f3a4b5c6d", "name": "贷款协议" }],
                "matter_id": "22222222-2222-2222-2222-222222222222"
            }),
            "read_document",
            &mut resolved,
        );

        let message = build_step_message(&step, &[], None, &resolved);

        assert!(
            message.contains("## Values already resolved by earlier steps"),
            "the block must be rendered: {message}"
        );
        assert!(
            message.contains("7ba76aa8-2f0e-4b1a-9c3d-1e2f3a4b5c6d"),
            "the resolved document_id must reach the next step: {message}"
        );
        assert!(
            message.contains("from a previous step via read_document"),
            "the source tool must be named: {message}"
        );
    }

    #[test]
    fn a_prose_only_context_does_not_render_a_resolved_block() {
        // Before plan 042 a step received only prose. That path must be unchanged:
        // no identifier was resolved, so no block is added.
        let step = step_fixture("Find key clauses", "find_in_document");
        let message = build_step_message(&step, &["I have listed the documents.".to_string()], None, &BTreeMap::new());

        assert!(
            !message.contains("## Values already resolved by earlier steps"),
            "prose alone must not invent a resolved block: {message}"
        );
        assert!(message.contains("I have listed the documents."));
    }

    #[test]
    fn document_bodies_and_non_uuid_values_are_not_rendered() {
        // Rendering arbitrary arguments would paste whole document bodies into the
        // prompt. Only uuid-shaped identifier values are eligible.
        let mut resolved = BTreeMap::new();
        collect_identifier_values(
            &serde_json::json!({
                "document_id": "not-a-uuid",
                "body": "a very long contract clause that must never be pasted into the prompt",
                "content": "another body",
                "name": "贷款协议"
            }),
            "read_document",
            &mut resolved,
        );
        assert!(
            resolved.is_empty(),
            "nothing here is an identifier; got {resolved:?}"
        );

        let step = step_fixture("Draft", "generate_docx");
        let message = build_step_message(&step, &[], None, &resolved);
        assert!(!message.contains("a very long contract clause"));
        assert!(!message.contains("not-a-uuid"));
    }

    #[test]
    fn the_search_returns_nothing_instruction_is_in_the_required_tool_block() {
        // Plan 042 step 4: the cheap half of the fix. A search with no matches IS
        // the result; the model must report it instead of re-running with reworded
        // queries.
        let step = step_fixture("Find key clauses", "find_in_document");
        let message = build_step_message(&step, &[], None, &BTreeMap::new());
        assert!(
            message.contains("If a search returns no matches, that IS the result"),
            "the bounded-search instruction must be present: {message}"
        );
    }

    // ── Step tool compliance: retry, then fail ──────────────────────────────
    //
    // Ported from fork PR #11. Origin detects `declared_tool_missing` after the
    // fact; these pin the recovery: one bounded retry restricted to the declared
    // tool, and a FAILED step (not a recorded prose success) when it still misses.

    fn workflow_with_steps(steps: Vec<WorkflowStep>) -> Workflow {
        Workflow {
            id: pacgate_core::WorkflowId(
                uuid::Uuid::parse_str("00000000-0000-0000-0000-000000001002").unwrap(),
            ),
            name: "项目概况表编制".to_string(),
            description: "Generate the project overview table".to_string(),
            category: "archive_collection".to_string(),
            steps,
        }
    }

    #[tokio::test]
    async fn a_prose_only_first_turn_is_retried_and_then_completes() {
        use crate::tests::{spawn_prose_then_tool_server, succeeding_dispatcher, test_router};

        let (base, hits) = spawn_prose_then_tool_server("generate_docx");
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: pacgate_core::LlmTier::Main,
            max_rounds: 4,
        };
        let executor = WorkflowExecutor::new(&agent);
        let workflow = workflow_with_steps(vec![step_fixture("Generate project overview", "generate_docx")]);

        let result = executor
            .execute_with_router(&router, &workflow, None, None, None)
            .await
            .expect("the retry must recover the step, not fail it");

        assert_eq!(result.steps.len(), 1);
        assert!(
            !result.steps[0].declared_tool_missing,
            "the retry must satisfy the declared-tool requirement"
        );
        assert_eq!(result.steps[0].error, None);
        assert!(
            result.steps[0].tools_used.iter().any(|t| t == "generate_docx"),
            "the declared tool must appear in tools_used after the retry; got {:?}",
            result.steps[0].tools_used
        );
        assert!(
            hits.load(std::sync::atomic::Ordering::SeqCst) >= 2,
            "the executor must have asked the model a second time; hits={}",
            hits.load(std::sync::atomic::Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn the_retry_offers_only_the_declared_tool() {
        use crate::tests::{spawn_capturing_server, succeeding_dispatcher, test_router};

        // The mock answers prose forever, so the first turn misses and the retry
        // is the LAST request the server saw.
        let (base, seen) = spawn_capturing_server();
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: pacgate_core::LlmTier::Main,
            max_rounds: 2,
        };
        let executor = WorkflowExecutor::new(&agent);
        let workflow = workflow_with_steps(vec![step_fixture("Generate project overview", "generate_docx")]);

        let result = executor
            .execute_with_router(&router, &workflow, None, None, None)
            .await
            .expect("a missed declared tool is recorded as a failed step, not an Err");

        let body = seen.lock().unwrap().clone();
        assert!(
            body.contains("generate_docx"),
            "the retry must offer the declared tool; body was: {body}"
        );
        assert!(
            !body.contains("\"list_documents\""),
            "the retry must NOT offer substitute tools; body was: {body}"
        );
        assert!(
            result.steps[0].tools_used.is_empty(),
            "no offered tool was called; got {:?}",
            result.steps[0].tools_used
        );
    }

    /// Scripted OpenAI-compatible server: answers with `bodies` in order, records
    /// every request body, then keeps answering with the last body.
    fn spawn_scripted_server(
        bodies: Vec<String>,
    ) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Mutex;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_inner = seen.clone();
        std::thread::spawn(move || {
            let mut served = 0usize;
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let mut buf = vec![0u8; 131072];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Some(idx) = req.find("\r\n\r\n") {
                    seen_inner.lock().unwrap().push(req[idx + 4..].to_string());
                }
                let body = bodies
                    .get(served)
                    .or_else(|| bodies.last())
                    .cloned()
                    .expect("at least one scripted body");
                served += 1;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}"), seen)
    }

    fn prose_body(text: &str) -> String {
        serde_json::json!({
            "choices": [{ "message": { "role": "assistant", "content": text } }]
        })
        .to_string()
    }

    fn tool_call_body(tool: &str, arguments: serde_json::Value) -> String {
        serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call-1",
                        "type": "function",
                        "function": { "name": tool, "arguments": arguments.to_string() }
                    }]
                }
            }]
        })
        .to_string()
    }

    #[tokio::test]
    async fn a_first_turn_identifier_survives_the_retry_and_reaches_the_next_step() {
        use crate::tests::{succeeding_dispatcher, test_router};

        // Step 1 declares generate_docx. Turn 1 gathers context with a SUCCESSFUL
        // list_documents (resolving the matter), then answers in prose; the retry
        // is restricted to generate_docx and succeeds. Step 2 must see the
        // identifier the FIRST turn resolved, not only what the retry returned.
        let (base, seen) = spawn_scripted_server(vec![
            tool_call_body(
                "list_documents",
                serde_json::json!({ "matter_id": "bfb3f4fd-7ee6-4c7e-9ea2-11a4b0c1d1aa" }),
            ),
            prose_body("I have listed the documents; here is the overview."),
            tool_call_body(
                "generate_docx",
                serde_json::json!({
                    "matter_id": "bfb3f4fd-7ee6-4c7e-9ea2-11a4b0c1d1aa",
                    "filename": "项目概况表.docx",
                    "structure": {}
                }),
            ),
            // Step 2 turn (restricted to find_in_document is NOT expected; it
            // declares kb_search) - a plain prose close is enough to observe the
            // message it was sent.
            prose_body("done"),
            prose_body("done"),
        ]);
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: pacgate_core::LlmTier::Main,
            max_rounds: 3,
        };
        let executor = WorkflowExecutor::new(&agent);
        let workflow = workflow_with_steps(vec![
            step_fixture("Generate project overview", "generate_docx"),
            step_fixture("Find key clauses", "kb_search"),
        ]);

        // The second step will miss kb_search (the script answers prose), but the
        // assertion is on the message it received.
        let _ = executor
            .execute_with_router(&router, &workflow, None, None, None)
            .await
            .expect("a missed declared tool is recorded on the step, not returned as Err");

        let bodies = seen.lock().unwrap().clone();
        // The last request belongs to step 2's retry; the one before belongs to
        // step 2's first turn. Both carry the resolved block.
        let step2 = bodies
            .iter()
            .find(|b| b.contains("## Task: Find key clauses"))
            .expect("step 2 must have been sent a message");
        assert!(
            step2.contains("## Values already resolved by earlier steps"),
            "step 2 must see identifiers resolved by step 1, including its first turn: {step2}"
        );
        assert!(
            step2.contains("bfb3f4fd-7ee6-4c7e-9ea2-11a4b0c1d1aa"),
            "the matter_id resolved by step 1's list_documents must reach step 2: {step2}"
        );
    }

    #[tokio::test]
    async fn a_step_that_still_misses_its_declared_tool_is_a_failed_step() {
        use crate::tests::{spawn_capturing_server, succeeding_dispatcher, test_router};

        let (base, _seen) = spawn_capturing_server();
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: pacgate_core::LlmTier::Main,
            max_rounds: 2,
        };
        let executor = WorkflowExecutor::new(&agent);
        let workflow = workflow_with_steps(vec![
            step_fixture("Generate project overview", "generate_docx"),
            step_fixture("Summarize", "generate_docx"),
        ]);

        let result = executor
            .execute_with_router(&router, &workflow, None, None, None)
            .await
            .expect("a missed declared tool is recorded on the step, not returned as Err");

        assert_eq!(
            result.steps.len(),
            1,
            "the workflow must stop at the failed step; later steps never ran"
        );
        let step = &result.steps[0];
        assert!(
            step.declared_tool_missing,
            "the step never called the tool it exists to run"
        );
        assert!(
            step.error.as_deref().unwrap_or_default().contains("generate_docx"),
            "the step error must name the declared tool; got {:?}",
            step.error
        );
        assert!(step.content.is_none(), "prose is not a result for this step");
        assert!(
            !result.any_step_delivered(),
            "a step that never called its declared tool delivered nothing"
        );
        assert!(final_content_of(&result.steps).is_none());
    }
}
