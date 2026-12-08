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

/// Did the step actually run the tool it declares?
///
/// `step.tool` used to be enforced only by a sentence in the user message. The
/// model obeys that about half the time, and the executor never checked, so a
/// step that answered in prose without calling its tool was reported as a
/// completed step with output. Measured 2026-12-08 on 项目概况表编制: 3 of 6 runs
/// called `list_documents, kb_search` and stopped, the route returned 200, and
/// no document was produced.
///
/// A step that declares no tool has nothing to comply with - prose-only steps
/// are legitimate and must not be failed by this check.
///
/// The comparison is exact, not a prefix match: `generate_docx_v2` must not
/// satisfy a step declaring `generate_docx`.
fn step_tool_was_called(step: &WorkflowStep, tools_used: &[String]) -> bool {
    let declared = step.tool.trim();
    declared.is_empty() || tools_used.iter().any(|t| t == declared)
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
            // ONE RETRY WHEN THE DECLARED TOOL DID NOT RUN (2026-12-08). The
            // model sometimes answers in prose without calling `step.tool` -
            // measured 3 of 6 runs on 项目概况表编制 - and the loop treats a
            // text-only reply as a successful final answer. Without this retry
            // the step is recorded as complete, the route returns 200, and no
            // document exists: a silent empty success.
            //
            // The retry is bounded to ONE extra turn. A model that ignores the
            // instruction twice is not going to be argued into it, and looping
            // would trade a fast wrong answer for a slow one.
            // FIRST ATTEMPT: full tool set.
            //
            // The model legitimately gathers context first (list_documents,
            // kb_search) before writing. Restricting the FIRST turn to only the
            // declared tool removed that context and made things WORSE - measured
            // 2026-12-08: 0 of 8 runs produced a document, because the model
            // would not call `generate_docx` with no context to put in it.
            let mut turn_result = self
                .agent
                .run_with_router(router, vec![], &user_message, combined_prompt.as_deref(), matter_id)
                .await?;

            if !step_tool_was_called(step, &turn_result.tool_calls_made) {
                tracing::warn!(
                    step = i,
                    name = %step.name,
                    tool = %step.tool,
                    tools_used = ?turn_result.tool_calls_made,
                    "step did not call its declared tool; retrying once with the tool set restricted to it"
                );

                // RETRY: restricted to the declared tool, WITH the context the
                // first turn gathered.
                //
                // The retry used to start a fresh conversation, so the model lost
                // every tool result it had just collected and had nothing to put
                // in the document - measured 2026-12-08, it then refused to call
                // `generate_docx` at all. Carrying the first turn's text forward
                // gives it the material AND removes the substitute tools, which
                // is the combination that works.
                let gathered = turn_result
                    .content
                    .as_deref()
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .unwrap_or("<no text was produced>");

                let retry_message = format!(
                    "{user_message}\n## Context you already gathered\n\n{gathered}\n\n\
                     ## Correction\n\nYou did not call `{}`. Answering in prose does not \
                     complete this step. Call `{}` now, using the context above.",
                    step.tool.trim(),
                    step.tool.trim()
                );

                let retry = self
                    .agent
                    .run_with_router_and_progress_restricted(
                        router,
                        vec![],
                        &retry_message,
                        combined_prompt.as_deref(),
                        matter_id,
                        None,
                        Some(step.tool.as_str()),
                    )
                    .await?;

                // Keep the retry's tool calls AND the first turn's, so the
                // recorded `tools_used` reflects everything that actually ran.
                let mut merged = turn_result.tool_calls_made.clone();
                merged.extend(retry.tool_calls_made.iter().cloned());
                turn_result = crate::AgentTurnResult {
                    tool_calls_made: merged,
                    ..retry
                };
            }

            // Record the result
            let step_result = StepResult {
                step_name: step.name.clone(),
                tool: step.tool.clone(),
                content: turn_result.content.clone(),
                citations: turn_result.citations.clone(),
                tools_used: turn_result.tool_calls_made.clone(),
                max_rounds_reached: turn_result.max_rounds_reached,
            };

            // A step that still has not called its declared tool after the retry
            // is a FAILED step, not a completed one. Reporting it as complete is
            // what let the route return 200 with no document: the caller had no
            // way to tell "generated" from "talked about generating".
            if !step_tool_was_called(step, &turn_result.tool_calls_made) {
                tracing::error!(
                    step = i,
                    name = %step.name,
                    tool = %step.tool,
                    tools_used = ?turn_result.tool_calls_made,
                    "step did not call its declared tool even after a corrective retry"
                );
                return Err(pacgate_core::PacgateError::ValidationError(format!(
                    "workflow step '{}' declares tool '{}' but never called it \
                     (tools used: {}). The step did not complete, so no output was produced.",
                    step.name,
                    step.tool.trim(),
                    if turn_result.tool_calls_made.is_empty() {
                        "none".to_string()
                    } else {
                        turn_result.tool_calls_made.join(", ")
                    }
                )));
            }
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

            results.push(step_result);
        }

        let final_content = results.iter().rev().find_map(|r| r.content.clone());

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

    // ── Step tool compliance ────────────────────────────────────────────────
    //
    // WHY THIS EXISTS (2026-12-08). `step.tool` was enforced ONLY by a sentence
    // in the user message ("Call `generate_docx` ... Do not substitute a
    // different tool"). The model obeys that about half the time. Measured on
    // the 项目概况表编制 step: 3 of 6 single runs answered in prose at round 2
    // without ever calling `generate_docx`, and the executor still reported
    // `steps_completed=1 has_output=true` because it recorded `tools_used` and
    // never compared it to `step.tool`. The route returned 200 and produced no
    // document - the same "silent empty success" shape as the 2026-10-22
    // defect, one layer further out.
    //
    // The check is a pure function so the rule is testable without a model.

    fn step(tool: &str) -> WorkflowStep {
        WorkflowStep {
            name: "Generate project overview".to_string(),
            description: "Generate the project overview table".to_string(),
            tool: tool.to_string(),
            parameters: serde_json::json!({}),
        }
    }

    #[test]
    fn compliance_fails_when_the_declared_tool_never_ran() {
        // The measured failure: context tools ran, the declared tool did not.
        let used = vec!["list_documents".to_string(), "kb_search".to_string()];
        assert!(
            !step_tool_was_called(&step("generate_docx"), &used),
            "a step that never called its declared tool must not be reported as compliant"
        );
    }

    #[test]
    fn compliance_passes_when_the_declared_tool_ran() {
        let used = vec![
            "list_documents".to_string(),
            "kb_search".to_string(),
            "generate_docx".to_string(),
            "read_document".to_string(),
        ];
        assert!(
            step_tool_was_called(&step("generate_docx"), &used),
            "gathering context first is fine as long as the declared tool also ran"
        );
    }

    #[test]
    fn compliance_ignores_a_step_that_declares_no_tool() {
        // A step with no declared tool has nothing to comply with. Treating it
        // as a failure would break every prose-only step in the library.
        assert!(step_tool_was_called(&step(""), &[]));
        assert!(step_tool_was_called(&step("   "), &[]));
    }

    #[test]
    fn compliance_is_exact_not_a_substring_match() {
        // `generate_docx_v2` must not satisfy a step that declares
        // `generate_docx`, and vice versa. A prefix match here would let a
        // renamed tool silently satisfy the wrong step.
        let used = vec!["generate_docx_v2".to_string()];
        assert!(!step_tool_was_called(&step("generate_docx"), &used));
    }

    // ── End-to-end: the retry actually recovers a prose-only first turn ──────
    //
    // This is the measured failure reproduced deterministically. The mock model
    // answers the FIRST request in prose with no tool call (the exact shape that
    // made 3 of 6 live runs produce no document), then calls the declared tool
    // on the retry. Without the retry the step would be recorded as complete
    // with `tools_used: []` and no document.

    /// Answer the first request with prose and no tool call, then answer with a
    /// tool call. Returns (base_url, request_counter).
    fn spawn_prose_then_tool_server(tool: &'static str) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let counter_inner = hits.clone();

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let mut buf = vec![0u8; 65536];
                let _ = stream.read(&mut buf);

                let n = counter.fetch_add(1, Ordering::SeqCst);

                // Request 0: prose only, no tool_calls. This is the failure.
                // Request 1+: the declared tool, with distinct arguments so the
                // identical-round guard does not fire instead.
                let body = if n == 0 {
                    r#"{"choices":[{"message":{"role":"assistant","content":"Here is the project overview table you asked for."}}]}"#.to_string()
                } else {
                    format!(
                        r#"{{"choices":[{{"message":{{"role":"assistant","content":null,"tool_calls":[{{"id":"call_{n}","type":"function","function":{{"name":"{tool}","arguments":"{{\"title\":\"项目概况表\",\"content\":\"x\",\"nonce\":{n}}}"}}}}]}}}}]}}"#
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        (format!("http://127.0.0.1:{port}"), counter_inner)
    }

    /// The model must be OFFERED only the declared tool, not the whole catalogue.
    ///
    /// This is the difference between asking and preventing. The prompt sentence
    /// ("Do not substitute a different tool") was already there and the model
    /// still substituted on 3 of 6 runs; removing the substitutes from the
    /// request is what makes substitution impossible rather than discouraged.
    #[tokio::test]
    async fn the_offered_tool_list_is_restricted_to_the_declared_tool() {
        use pacgate_core::{LlmProvider, LlmTier, ModelConfig};
        use std::sync::Arc;

        let (base, seen) = spawn_capturing_server();
        let cfg = |tier| ModelConfig {
            tier,
            provider: LlmProvider::Ollama {
                base_url: base.clone(),
            },
            model_name: "mock".to_string(),
            max_tokens: 128,
            temperature: 0.1,
        };
        let router = Arc::new(LlmRouter::new(
            vec![cfg(LlmTier::Main), cfg(LlmTier::Mid), cfg(LlmTier::Low)],
            std::collections::HashMap::new(),
        ));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: crate::tests::dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 2,
        };

        let _ = agent
            .run_with_router_and_progress_restricted(
                &router,
                vec![],
                "generate the overview",
                None,
                None,
                None,
                Some("generate_docx"),
            )
            .await;

        let body = seen.lock().unwrap().clone();
        assert!(
            body.contains("generate_docx"),
            "the declared tool must be offered; body was: {body}"
        );
        assert!(
            !body.contains("\"list_documents\""),
            "a substitute tool must NOT be offered when a step declares one; body was: {body}"
        );
        assert!(
            !body.contains("\"kb_search\""),
            "a substitute tool must NOT be offered when a step declares one; body was: {body}"
        );
    }

    /// Answer every request with prose and record the request body.
    fn spawn_capturing_server() -> (String, std::sync::Arc<std::sync::Mutex<String>>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(String::new()));
        let seen_inner = seen.clone();

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let mut buf = vec![0u8; 131072];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Some(idx) = req.find("\r\n\r\n") {
                    *seen_inner.lock().unwrap() = req[idx + 4..].to_string();
                }

                let body = r#"{"choices":[{"message":{"role":"assistant","content":"done"}}]}"#;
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

    /// A tool the model names but was never offered must NOT run.
    ///
    /// Measured 2026-12-08: with the offered set restricted to exactly one tool
    /// (`offered=1 restricted_to="generate_docx"` in the log), the model still
    /// returned `list_documents` and the dispatcher RAN it. Restricting the menu
    /// was not enough - the model hallucinated its way around it. This asserts
    /// the guard that closes that hole.
    #[tokio::test]
    async fn a_tool_that_was_not_offered_is_refused_not_dispatched() {
        use pacgate_core::{LlmProvider, LlmTier, ModelConfig};
        use std::sync::Arc;

        // The mock always answers with `list_documents`, which will NOT be offered.
        let (base, _hits) = spawn_prose_then_tool_server("list_documents");
        let cfg = |tier| ModelConfig {
            tier,
            provider: LlmProvider::Ollama {
                base_url: base.clone(),
            },
            model_name: "mock".to_string(),
            max_tokens: 128,
            temperature: 0.1,
        };
        let router = Arc::new(LlmRouter::new(
            vec![cfg(LlmTier::Main), cfg(LlmTier::Mid), cfg(LlmTier::Low)],
            std::collections::HashMap::new(),
        ));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: crate::tests::dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 2,
        };

        let result = agent
            .run_with_router_and_progress_restricted(
                &router,
                vec![],
                "generate the overview",
                None,
                None,
                None,
                Some("generate_docx"),
            )
            .await
            .expect("the turn itself must not fail; the tool call is refused, not fatal");

        assert!(
            !result.tool_calls_made.iter().any(|t| t == "list_documents"),
            "an unoffered tool must not be recorded as used; got {:?}",
            result.tool_calls_made
        );
    }

    #[tokio::test]
    async fn a_prose_only_first_turn_is_retried_and_then_completes() {
        use pacgate_core::{LlmProvider, LlmTier, ModelConfig};
        use std::sync::Arc;
        let (base, hits) = spawn_prose_then_tool_server("generate_docx");
        let cfg = |tier| ModelConfig {
            tier,
            provider: LlmProvider::Ollama {
                base_url: base.clone(),
            },
            model_name: "mock".to_string(),
            max_tokens: 128,
            temperature: 0.1,
        };
        let router = Arc::new(LlmRouter::new(
            vec![cfg(LlmTier::Main), cfg(LlmTier::Mid), cfg(LlmTier::Low)],
            std::collections::HashMap::new(),
        ));

        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: crate::tests::dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 4,
        };
        let executor = WorkflowExecutor::new(&agent);

        let workflow = Workflow {
            id: pacgate_core::WorkflowId(
                uuid::Uuid::parse_str("00000000-0000-0000-0000-000000001002").unwrap(),
            ),
            name: "项目概况表编制".to_string(),
            description: "Generate the project overview table".to_string(),
            category: "archive_collection".to_string(),
            steps: vec![step("generate_docx")],
        };

        let result = executor
            .execute_with_router(&router, &workflow, None, None, None)
            .await
            .expect("the retry must recover the step, not fail it");

        assert_eq!(result.steps.len(), 1);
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
}
