//! pacgate-agent — Agent loop and tool dispatcher.
//!
//! Implements the in-process legal-journey agent loop: document tools,
//! knowledge-base and external legal search, the bundled default legal skills
//! catalog (`list_skills` / `read_skill` / `read_skill_file`) and the IMA
//! OpenAPI client (`ima_api`) — all with type-safe tool definitions, async
//! execution, and a citation extraction pass on assistant messages.
//!
//! Also provides `WorkflowExecutor` for running multi-step legal workflow
//! templates sequentially through the agent loop.

pub mod ima;
pub mod ima_upload;
pub mod skills;

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use pacgate_core::{
    AgentMessage, CitationRef, DocumentId, LlmTier, MatterId, MessageId, PacgateError, Result,
    ToolCall, ToolResult,
};
use pacgate_llm::{ChatMessage, LlmRouter, OaiFunctionDef, OaiTool};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, instrument, warn};

pub mod workflow_executor;
pub use workflow_executor::{StepResult, WorkflowExecutor, WorkflowResult};

// ─────────────────────────────────────────────────────────────────────────────
// Tool argument / result schemas
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct ReadDocumentArgs {
    pub document_id: String,
    /// Optional version; defaults to latest
    pub version: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct FindInDocumentArgs {
    pub document_id: String,
    pub query: String,
}

#[derive(Debug, Deserialize)]
pub struct FetchDocumentsArgs {
    pub document_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct ListDocumentsArgs {
    pub matter_id: String,
}

#[derive(Debug, Deserialize)]
pub struct GenerateDocxArgs {
    pub matter_id: String,
    pub filename: String,
    pub structure: serde_json::Value,
}

#[derive(Debug, Deserialize)]
pub struct EditDocumentArgs {
    pub document_id: String,
    pub find: String,
    pub replace: String,
    pub context_before: Option<String>,
    pub context_after: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReplicateDocumentArgs {
    pub document_id: String,
    /// 1–20
    pub count: u32,
}

#[derive(Debug, Deserialize)]
pub struct ReadWorkflowArgs {
    pub workflow_id: String,
}

#[derive(Debug, Deserialize)]
pub struct ReadTableCellsArgs {
    pub matter_id: String,
    pub document_ids: Vec<String>,
    pub columns: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct KbSearchArgs {
    pub matter_id: String,
    pub query: String,
    pub top_k: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct LegalSearchArgs {
    /// Search keywords
    pub query: String,
    /// Optional jurisdiction filter (e.g., "ChinaMainland", "UnitedStates")
    pub jurisdiction: Option<String>,
    /// Optional document type (e.g., "law", "case", "regulation")
    pub doc_type: Option<String>,
    /// Max results (default 10)
    pub limit: Option<u32>,
    /// Optional: search only a specific connector (e.g., "courtlistener", "gleif")
    pub connector: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Document store trait (re-exported from pacgate-core)
// ─────────────────────────────────────────────────────────────────────────────
// The trait now lives in pacgate-core to avoid cyclic dependencies
// (pacgate-docx implements DocumentStore, pacgate-agent uses it).
pub use pacgate_core::{DocumentStore, FindResult, KbChunk, KbStore, WorkflowStore};

// ─────────────────────────────────────────────────────────────────────────────
// Tool dispatcher
// ─────────────────────────────────────────────────────────────────────────────

pub struct ToolDispatcher {
    pub docs: Arc<dyn DocumentStore>,
    pub workflows: Arc<dyn WorkflowStore>,
    pub kb: Arc<dyn KbStore>,
    /// Optional external legal database search router.
    /// When set, the `legal_search` tool is available to the agent.
    pub search_router: Option<Arc<pacgate_search::SearchRouter>>,
    /// Bundled default legal skills root (`PACGATE_SKILLS_DIR`, mounted read-only
    /// at `/app/skills` in pacgate-api). When set, `list_skills`, `read_skill`
    /// and `read_skill_file` read it — the same seeds `GET /api/skills` serves.
    pub skills_dir: Option<PathBuf>,
    /// IMA OpenAPI configuration (credential directory + base URL). When set,
    /// the `ima_api` tool can call the allowlisted note/knowledge-base endpoints.
    pub ima: Option<ima::ImaConfig>,
}

#[derive(Clone, Debug)]
pub struct ToolDispatchContext {
    pub run_id: uuid::Uuid,
    pub matter_id: MatterId,
    pub operation_id: String,
}

/// Tools that take the durable mutating-dispatch fence (journal the start
/// before dispatching; refuse a duplicate operation id on recovery).
///
/// `ima_api` and `ima_upload_to_kb` are included even though some of their
/// endpoints are reads: the same tools can write to the user's IMA account
/// (`import_doc`, `append_doc`, `add_knowledge`, `import_urls`), and a
/// duplicate external write after a crash is worse than a run conservatively
/// reported as `interrupted_unknown`.
pub fn is_mutating_tool(name: &str) -> bool {
    matches!(
        name,
    "generate_docx" | "edit_document" | "replicate_document" | "ima_api" | "ima_upload_to_kb"
    )
}

impl ToolDispatcher {
    /// Case-insensitive `(line_number, context)` for each match, capped at 40.
    ///
    /// Local to the dispatcher so the agent never has to call the docx store's
    /// `find_in`, which reads the unredacted original.
    fn find_matches(haystack: &str, needle: &str) -> Vec<(usize, String)> {
        if needle.is_empty() {
            return Vec::new();
        }
        let needle_lower = needle.to_lowercase();
        let mut out = Vec::new();
        for (idx, line) in haystack.lines().enumerate() {
            if line.to_lowercase().contains(&needle_lower) {
                out.push((idx + 1, line.trim().to_string()));
                if out.len() >= 40 {
                    break;
                }
            }
        }
        out
    }

    /// The document text the AGENT is allowed to see.
    ///
    /// `docs.read()` returns the stored ORIGINAL - the redaction lives in
    /// `kb_chunks`. MEASURED 2026-11-03: `fetch_documents`, `read_document` and
    /// `find_in_document` all went through it, so the agent read raw client
    /// identifiers while the database and every gate said `sanitized`. The agent
    /// then reported that sanitisation had done nothing, and it was right.
    ///
    /// That is the same defect as the HTTP `/download` endpoint, on a second path.
    /// Both had to be fixed; fixing only one would have left the agent reading
    /// originals through the tool surface.
    ///
    /// Refuses rather than silently falling back to the original: a tool that hands
    /// back unredacted text under a `sanitized` label is worse than one that errors.
    async fn sanitised_or_refuse(&self, id: &DocumentId) -> Result<String> {
        match self.kb.sanitised_text(id).await? {
            Some(text) => Ok(text),
            None => Err(PacgateError::ValidationError(
                "this document has no sanitised text available; it is either still \
                 pending or its format cannot be rebuilt from chunks. Refusing to \
                 return the unredacted original."
                    .to_string(),
            )),
        }
    }

    pub fn new(
        docs: Arc<dyn DocumentStore>,
        workflows: Arc<dyn WorkflowStore>,
        kb: Arc<dyn KbStore>,
    ) -> Self {
        Self {
            docs,
            workflows,
            kb,
            search_router: None,
            skills_dir: None,
            ima: None,
        }
    }

    pub fn with_search_router(mut self, router: Arc<pacgate_search::SearchRouter>) -> Self {
        self.search_router = Some(router);
        self
    }

    /// Enable the bundled-skills tools over the read-only seed directory.
    pub fn with_skills_dir(mut self, dir: PathBuf) -> Self {
        self.skills_dir = Some(dir);
        self
    }

    /// Enable the native `ima_api` tool with the given credential directory
    /// (e.g. `/data/ima`, which holds `client_id` and `api_key`).
    pub fn with_ima(mut self, config: ima::ImaConfig) -> Self {
        self.ima = Some(config);
        self
    }

    #[instrument(skip(self), fields(tool = %call.tool_name))]
    pub async fn dispatch(&self, call: &ToolCall) -> ToolResult {
        let result = match call.tool_name.as_str() {
            "read_document" => self.read_document(call).await,
            "find_in_document" => self.find_in_document(call).await,
            "fetch_documents" => self.fetch_documents(call).await,
            "list_documents" => self.list_documents(call).await,
            "generate_docx" => self.generate_docx(call).await,
            "edit_document" => self.edit_document(call).await,
            "replicate_document" => self.replicate_document(call).await,
            "read_workflow" => self.read_workflow(call).await,
            "read_table_cells" => self.read_table_cells(call).await,
            "kb_search" => self.kb_search(call).await,
            "legal_search" => self.legal_search(call).await,
            "list_skills" => self.list_skills().await,
            "read_skill" => self.read_skill(call).await,
            "read_skill_file" => self.read_skill_file(call).await,
            "ima_api" => self.ima_api(call).await,
            "ima_upload_to_kb" => self.ima_upload_to_kb(call).await,
            unknown => Err(PacgateError::ToolNotFound {
                name: unknown.to_string(),
            }),
        };

        match result {
            Ok(value) => ToolResult {
                tool_call_id: call.id.clone(),
                content: value,
                is_error: false,
            },
            Err(e) => {
                warn!(tool = %call.tool_name, error = %e, "tool execution failed");
                ToolResult {
                    tool_call_id: call.id.clone(),
                    content: serde_json::json!({ "error": e.to_string() }),
                    is_error: true,
                }
            }
        }
    }

    #[instrument(
        skip(self, context),
        fields(
            tool = %call.tool_name,
            run_id = %context.run_id,
            operation_id = %context.operation_id
        )
    )]
    pub async fn dispatch_in_run(
        &self,
        call: &ToolCall,
        context: &ToolDispatchContext,
    ) -> ToolResult {
        if let Err(error) = self.ensure_matter_scope(call, context).await {
            warn!(
                tool = %call.tool_name,
                run_id = %context.run_id,
                operation_id = %context.operation_id,
                error = %error,
                "tool execution refused by run matter scope"
            );
            return ToolResult {
                tool_call_id: call.id.clone(),
                content: serde_json::json!({ "error": error.to_string() }),
                is_error: true,
            };
        }

        self.dispatch(call).await
    }

    async fn ensure_matter_scope(
        &self,
        call: &ToolCall,
        context: &ToolDispatchContext,
    ) -> Result<()> {
        if let Some(raw_matter_id) = call.arguments.get("matter_id") {
            let raw_matter_id = raw_matter_id.as_str().ok_or_else(|| {
                PacgateError::ValidationError(
                    "invalid matter_id: expected a UUID string".to_string(),
                )
            })?;
            let matter_id: MatterId = raw_matter_id
                .parse()
                .map_err(|e| PacgateError::ValidationError(format!("invalid matter_id: {e}")))?;

            if matter_id != context.matter_id {
                return Err(PacgateError::ValidationError(format!(
                    "matter scope violation: tool requested matter {matter_id}, but this run is bound to {}",
                    context.matter_id
                )));
            }
        }

        let mut document_ids = Vec::new();
        if let Some(raw_document_id) = call.arguments.get("document_id") {
            document_ids.push(Self::parse_document_id(raw_document_id, "document_id")?);
        }
        if let Some(raw_document_ids) = call.arguments.get("document_ids") {
            let raw_document_ids = raw_document_ids.as_array().ok_or_else(|| {
                PacgateError::ValidationError(
                    "invalid document_ids: expected an array of UUID strings".to_string(),
                )
            })?;
            for (index, raw_document_id) in raw_document_ids.iter().enumerate() {
                document_ids.push(Self::parse_document_id(
                    raw_document_id,
                    &format!("document_ids[{index}]"),
                )?);
            }
        }

        for document_id in document_ids {
            let persisted_matter_id = self
                .docs
                .matter_for_document(&document_id)
                .await?
                .ok_or_else(|| {
                    PacgateError::ValidationError(format!(
                        "matter scope violation: document {document_id} has no persisted matter scope"
                    ))
                })?;
            if persisted_matter_id != context.matter_id {
                return Err(PacgateError::ValidationError(format!(
                    "matter scope violation: document {document_id} belongs to matter {persisted_matter_id}, not {}",
                    context.matter_id
                )));
            }
        }

        Ok(())
    }

    fn parse_document_id(value: &serde_json::Value, field: &str) -> Result<DocumentId> {
        let raw_id = value.as_str().ok_or_else(|| {
            PacgateError::ValidationError(format!("invalid {field}: expected a UUID string"))
        })?;
        raw_id
            .parse()
            .map_err(|e| PacgateError::ValidationError(format!("invalid {field}: {e}")))
    }

    async fn read_document(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: ReadDocumentArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;
        let id: DocumentId = args
            .document_id
            .parse()
            .map_err(|e| PacgateError::ValidationError(format!("invalid document_id: {e}")))?;

        // Versioned reads keep the historical behaviour: a specific version is a
        // deliberate request for that artifact. The default read must be the
        // redaction - see `sanitised_or_refuse`.
        let text = match args.version {
            Some(v) => self.docs.read_version(&id, v).await?,
            None => self.sanitised_or_refuse(&id).await?,
        };
        Ok(serde_json::json!({ "document_id": args.document_id, "content": text }))
    }

    async fn find_in_document(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: FindInDocumentArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;
        let id: DocumentId = args
            .document_id
            .parse()
            .map_err(|e| PacgateError::ValidationError(format!("invalid document_id: {e}")))?;

        // Search the REDACTED text, not the stored original. `docs.find_in` reads
        // `storage_path`, which is the client document - the same leak as
        // `read_document`, and it would happily return a match on a raw identifier.
        //
        // Done here rather than via `docs.find_in` because that helper lives in
        // `pacgate-docx` and reads the original by construction.
        let Some(haystack) = self.kb.sanitised_text(&id).await? else {
            return Err(PacgateError::ValidationError(
                "this document has no sanitised text available; refusing to search \
                 the unredacted original."
                    .to_string(),
            ));
        };
        let results: Vec<serde_json::Value> = Self::find_matches(&haystack, &args.query)
            .into_iter()
            .map(|(line, snippet)| serde_json::json!({ "line": line, "context": snippet }))
            .collect();
        Ok(serde_json::json!({ "document_id": args.document_id, "results": results }))
    }

    async fn fetch_documents(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: FetchDocumentsArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;

        let mut docs = Vec::new();
        for raw_id in &args.document_ids {
            let id: DocumentId = raw_id
                .parse()
                .map_err(|e| PacgateError::ValidationError(format!("invalid document_id: {e}")))?;
            let content = self.sanitised_or_refuse(&id).await?;
            docs.push(serde_json::json!({ "document_id": raw_id, "content": content }));
        }
        Ok(serde_json::json!({ "documents": docs }))
    }

    async fn list_documents(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: ListDocumentsArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;
        let matter_id: MatterId = args
            .matter_id
            .parse()
            .map_err(|e| PacgateError::ValidationError(format!("invalid matter_id: {e}")))?;

        let docs = self.docs.list_for_matter(&matter_id).await?;
        Ok(serde_json::json!({ "documents": docs }))
    }

    async fn generate_docx(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: GenerateDocxArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;
        let matter_id: MatterId = args
            .matter_id
            .parse()
            .map_err(|e| PacgateError::ValidationError(format!("invalid matter_id: {e}")))?;

        let doc = self
            .docs
            .create_from_structure(&matter_id, &args.filename, &args.structure)
            .await?;
        Ok(serde_json::json!({
            "document_id": doc.id,
            "name": doc.name,
            "version": doc.version,
            "message": "Document generated. Run read_document to verify content."
        }))
    }

    async fn edit_document(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: EditDocumentArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;
        let id: DocumentId = args
            .document_id
            .parse()
            .map_err(|e| PacgateError::ValidationError(format!("invalid document_id: {e}")))?;

        let doc = self
            .docs
            .apply_edit(
                &id,
                &args.find,
                &args.replace,
                args.context_before.as_deref(),
                args.context_after.as_deref(),
            )
            .await?;

        Ok(serde_json::json!({
            "document_id": doc.id,
            "name":        doc.name,
            "new_version": doc.version,
            "message":     "Edit applied with tracked changes. Run read_document to verify."
        }))
    }

    async fn replicate_document(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: ReplicateDocumentArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;

        if args.count == 0 || args.count > 20 {
            return Err(PacgateError::ValidationError(
                "count must be between 1 and 20".into(),
            ));
        }

        let id: DocumentId = args
            .document_id
            .parse()
            .map_err(|e| PacgateError::ValidationError(format!("invalid document_id: {e}")))?;

        let copies = self.docs.replicate(&id, args.count).await?;
        Ok(serde_json::json!({ "copies": copies }))
    }

    async fn read_workflow(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: ReadWorkflowArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;
        let prompt = self.workflows.get_prompt(&args.workflow_id).await?;
        Ok(serde_json::json!({ "workflow_id": args.workflow_id, "prompt": prompt }))
    }

    async fn read_table_cells(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: ReadTableCellsArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;
        // Implementation will delegate to the tabular review engine
        Ok(serde_json::json!({
            "matter_id":    args.matter_id,
            "document_ids": args.document_ids,
            "columns":      args.columns,
            "status":       "pending"
        }))
    }

    async fn kb_search(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: KbSearchArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;
        let matter_id: MatterId = args
            .matter_id
            .parse()
            .map_err(|e| PacgateError::ValidationError(format!("invalid matter_id: {e}")))?;

        let chunks = self
            .kb
            .search(&matter_id, &args.query, args.top_k.unwrap_or(5))
            .await?;
        Ok(serde_json::json!({ "chunks": chunks }))
    }

    async fn legal_search(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let args: LegalSearchArgs = serde_json::from_value(call.arguments.clone())
            .map_err(PacgateError::SerializationError)?;

        let router = self
            .search_router
            .as_ref()
            .ok_or_else(|| PacgateError::ToolNotFound {
                name: "legal_search (no search router configured)".to_string(),
            })?;

        let mut query =
            pacgate_search::SearchQuery::new(&args.query).with_limit(args.limit.unwrap_or(10));

        if let Some(ref j) = args.jurisdiction {
            query = query.with_jurisdiction(j);
        }
        if let Some(ref dt) = args.doc_type {
            query = query.with_doc_type(dt);
        }

        let results = if let Some(ref connector) = args.connector {
            router.search_one(connector, &query).await
        } else {
            router.search_all(&query).await
        };

        Ok(serde_json::json!({ "results": results, "count": results.len() }))
    }

    fn skills_root(&self) -> Result<&PathBuf> {
        self.skills_dir.as_ref().ok_or_else(|| {
            PacgateError::ToolNotFound {
                name: "skills catalog is not configured (PACGATE_SKILLS_DIR unset)".to_string(),
            }
        })
    }

    async fn list_skills(&self) -> Result<serde_json::Value> {
        let root = self.skills_root()?;
        let skills = skills::list_skills_in(root);
        Ok(serde_json::json!({ "skills": skills, "count": skills.len() }))
    }

    async fn read_skill(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let root = self.skills_root()?;
        let name = call
            .arguments
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PacgateError::ValidationError("name is required".to_string()))?;
        let detail = skills::read_skill_in(root, name).map_err(skill_error)?;
        Ok(serde_json::to_value(detail)?)
    }

    async fn read_skill_file(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let root = self.skills_root()?;
        let name = call
            .arguments
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PacgateError::ValidationError("name is required".to_string()))?;
        let path = call
            .arguments
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PacgateError::ValidationError("path is required".to_string()))?;
        // An explicit "SKILL.md" request is served by the skill read itself.
        if path == "SKILL.md" {
            let detail = skills::read_skill_in(root, name).map_err(skill_error)?;
            return Ok(serde_json::json!({
                "name": detail.name,
                "path": "SKILL.md",
                "content": detail.skill_md,
                "truncated": false,
            }));
        }
        let file = skills::read_skill_file_in(root, name, path).map_err(skill_error)?;
        Ok(serde_json::to_value(file)?)
    }

    async fn ima_api(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let config = self.ima.as_ref().ok_or_else(|| PacgateError::ToolNotFound {
            name: "ima_api (IMA is not configured)".to_string(),
        })?;
        let api_path = call
            .arguments
            .get("api_path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PacgateError::ValidationError("缺少必需参数：apiPath。".to_string())
            })?;
        let body = match call.arguments.get("body") {
            None | Some(serde_json::Value::Null) => serde_json::json!({}),
            Some(value) => value.clone(),
        };
        let reply = ima::call(config, api_path, &body)
            .await
            .map_err(|e| PacgateError::ValidationError(e.to_string()))?;
        // IMA reports business errors as HTTP 200 with a non-zero `code`.
        // Surface them as tool errors so the loop counts the call as failed and
        // the model sees `{"error": ...}` instead of a silent "success".
        if let Some(code) = reply.get("code").and_then(|v| v.as_i64()) {
            if code != 0 {
                let msg = reply
                    .get("msg")
                    .and_then(|v| v.as_str())
                    .unwrap_or("IMA returned a non-zero code");
                return Err(PacgateError::ValidationError(format!(
                    "IMA {api_path} returned code {code}: {msg}"
                )));
            }
        }
        Ok(reply)
    }

    /// Upload one bundled skill asset (e.g. `pacgate-legal-quotation` +
    /// `assets/pacgate-logo.png`) to the user's IMA knowledge base.
    ///
    /// The bytes come ONLY from the read-only skill seeds: matter documents
    /// are egress-gated (`pacgate-api/src/egress.rs`) and must not leave
    /// through this tool. See `ima_upload.rs` for the wire contract.
    async fn ima_upload_to_kb(&self, call: &ToolCall) -> Result<serde_json::Value> {
        let config = self.ima.as_ref().ok_or_else(|| PacgateError::ToolNotFound {
            name: "ima_upload_to_kb (IMA is not configured)".to_string(),
        })?;
        let root = self.skills_root()?;
        let str_arg = |key: &str| -> Result<&str, PacgateError> {
            call.arguments
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| PacgateError::ValidationError(format!("{key} is required")))
        };
        let skill = str_arg("skill")?;
        let path = str_arg("path")?;
        let knowledge_base_id = str_arg("knowledge_base_id")?;
        let folder_id = call
            .arguments
            .get("folder_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let keep_both = call
            .arguments
            .get("keep_both")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let file_name = path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PacgateError::ValidationError("path must name a file".to_string()))?;

        let bytes = skills::read_skill_binary_in(root, skill, path, ima_upload::MAX_UPLOAD_BYTES)
            .map_err(skill_error)?;
        let reply = ima_upload::upload_bytes(
            config,
            &ima_upload::UploadRequest {
                knowledge_base_id,
                folder_id,
                file_name,
                bytes: &bytes,
                keep_both,
            },
        )
        .await
        .map_err(|e| PacgateError::ValidationError(e.to_string()))?;
        Ok(reply)
    }
}

fn skill_error(error: skills::SkillError) -> PacgateError {
    match error {
        skills::SkillError::Io(path, message) => {
            PacgateError::StorageError(format!("could not read {path}: {message}"))
        }
        other => PacgateError::ValidationError(other.to_string()),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tool definitions (OpenAI function-calling schema)
// ─────────────────────────────────────────────────────────────────────────────

pub fn tool_definitions() -> Vec<OaiTool> {
    vec![
        oai_tool(
            "read_document",
            "Read the full text content of a document. Always reads the latest accepted version unless a specific version is requested.",
            serde_json::json!({
                "type": "object",
                "required": ["document_id"],
                "properties": {
                    "document_id": { "type": "string", "description": "UUID of the document" },
                    "version":     { "type": "integer", "description": "Optional version number; defaults to latest" }
                }
            }),
        ),
        oai_tool(
            "find_in_document",
            "Search for text within a document. Case-insensitive. Returns matching context snippets with page numbers.",
            serde_json::json!({
                "type": "object",
                "required": ["document_id", "query"],
                "properties": {
                    "document_id": { "type": "string" },
                    "query":       { "type": "string", "description": "Text to search for" }
                }
            }),
        ),
        oai_tool(
            "fetch_documents",
            "Fetch multiple documents at once to avoid repeated read_document calls.",
            serde_json::json!({
                "type": "object",
                "required": ["document_ids"],
                "properties": {
                    "document_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "maxItems": 10
                    }
                }
            }),
        ),
        oai_tool(
            "list_documents",
            "List all documents in a matter so the agent can discover available resources.",
            serde_json::json!({
                "type": "object",
                "required": ["matter_id"],
                "properties": {
                    "matter_id": { "type": "string" }
                }
            }),
        ),
        oai_tool(
            "generate_docx",
            "Generate a new DOCX document from a structured JSON description. \
             The structure object must have: title (string), and sections (array). \
             Each section is an object with a 'type' field — one of: \
             'heading' {level: 1-3, text}, 'paragraph' {text}, \
             'numbered_list' {items: [string]}, 'bullet_list' {items: [string]}, \
             'table' {headers: [string], rows: [[string]]}, 'page_break' {}, \
             'recital' {text} (WHEREAS clauses), or \
             'signature_page' {parties: [{name, role, title?}]}. \
             Example: {\"title\": \"Memo\", \"sections\": [{\"type\": \"heading\", \"level\": 1, \"text\": \"Overview\"}, {\"type\": \"paragraph\", \"text\": \"Body text...\"}]}",
            serde_json::json!({
                "type": "object",
                "required": ["matter_id", "filename", "structure"],
                "properties": {
                    "matter_id": { "type": "string" },
                    "filename":  { "type": "string" },
                    "structure": { "type": "object", "description": "Document structure JSON with title + sections array; section types: heading/paragraph/numbered_list/bullet_list/table/page_break/recital/signature_page" }
                }
            }),
        ),
        oai_tool(
            "edit_document",
            "Apply a tracked-change edit to a DOCX document. Generates Accept/Reject cards. Automatically increments version.",
            serde_json::json!({
                "type": "object",
                "required": ["document_id", "find", "replace"],
                "properties": {
                    "document_id":    { "type": "string" },
                    "find":           { "type": "string", "description": "Exact text to find" },
                    "replace":        { "type": "string", "description": "Replacement text" },
                    "context_before": { "type": "string", "description": "Up to 50 chars before the match to disambiguate" },
                    "context_after":  { "type": "string", "description": "Up to 50 chars after the match to disambiguate" }
                }
            }),
        ),
        oai_tool(
            "replicate_document",
            "Create 1–20 copies of a document (e.g. to replicate a template for multiple parties).",
            serde_json::json!({
                "type": "object",
                "required": ["document_id", "count"],
                "properties": {
                    "document_id": { "type": "string" },
                    "count": { "type": "integer", "minimum": 1, "maximum": 20 }
                }
            }),
        ),
        oai_tool(
            "read_workflow",
            "Load and execute a workflow by ID. Returns the workflow prompt to be used as additional instructions.",
            serde_json::json!({
                "type": "object",
                "required": ["workflow_id"],
                "properties": {
                    "workflow_id": { "type": "string" }
                }
            }),
        ),
        oai_tool(
            "read_table_cells",
            "Read extracted cell values from a tabular review. Each cell represents an agent answer for a document-column pair.",
            serde_json::json!({
                "type": "object",
                "required": ["matter_id", "document_ids", "columns"],
                "properties": {
                    "matter_id":    { "type": "string" },
                    "document_ids": { "type": "array", "items": { "type": "string" } },
                    "columns":      { "type": "array", "items": { "type": "string" }, "description": "Questions / column headers" }
                }
            }),
        ),
        oai_tool(
            "kb_search",
            "Search the matter's knowledge base for relevant document chunks using semantic similarity.",
            serde_json::json!({
                "type": "object",
                "required": ["matter_id", "query"],
                "properties": {
                    "matter_id": { "type": "string" },
                    "query":     { "type": "string" },
                    "top_k":     { "type": "integer", "minimum": 1, "maximum": 20, "default": 5 }
                }
            }),
        ),
        oai_tool(
            "legal_search",
            "Search external legal databases (CourtListener, SEC EDGAR, GLEIF, and Chinese databases when configured). Returns results tagged with source_level and jurisdiction. Use this for legal research — finding case law, regulations, SEC filings, and corporate registry data. Never fabricate citations — if no results, state 'search returned no results'.",
            serde_json::json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query":       { "type": "string", "description": "Search keywords (e.g., 'breach of contract damages', 'company name')" },
                    "jurisdiction": { "type": "string", "description": "Optional: ChinaMainland, UnitedStates, EuropeanUnion, etc." },
                    "doc_type":    { "type": "string", "description": "Optional: law, case, regulation, filing, registry" },
                    "limit":       { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 },
                    "connector":   { "type": "string", "description": "Optional: search a specific connector (courtlistener, sec_edgar, gleif, yuandian, pkulaw, qcc)" }
                }
            }),
        ),
        oai_tool(
            "list_skills",
            "List the bundled default legal skills installed in this deployment (百宸 legal-docx, 百宸 quotation, ima-skill and the other read-only seeds). Returns each skill's name, description and file count. Call this first when the user names a skill in Chinese (百宸报价技能 -> pacgate-legal-quotation, 百宸文档格式 -> baichen-legal-docx, IMA/知识库/笔记 -> ima-skill).",
            serde_json::json!({
                "type": "object",
                "properties": {}
            }),
        ),
        oai_tool(
            "read_skill",
            "Read a bundled skill's SKILL.md (its instructions) and the list of support files. Use before acting on a request that matches a skill, instead of telling the user the skill is missing.",
            serde_json::json!({
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Skill directory name from list_skills, e.g. baichen-legal-docx, pacgate-legal-quotation, ima-skill" }
                }
            }),
        ),
        oai_tool(
            "read_skill_file",
            "Read one text support file from a bundled skill (references, guides, examples, templates in JSON). Binary files (DOCX, PNG) are refused with an error.",
            serde_json::json!({
                "type": "object",
                "required": ["name", "path"],
                "properties": {
                    "name": { "type": "string", "description": "Skill directory name" },
                    "path": { "type": "string", "description": "Relative path inside the skill, e.g. references/core.md or knowledge-base/GUIDE.md" }
                }
            }),
        ),
        oai_tool(
            "ima_api",
            "Call the user's IMA (ima.qq.com) OpenAPI: notes and knowledge bases in the user's IMA account. This is NOT the local matter corpus - use kb_search for matter documents. Pass api_path exactly as documented in ima-skill (e.g. openapi/wiki/v1/search_knowledge_base, openapi/note/v1/list_note) and body as a JSON object. Returns IMA's JSON reply; code 0 is success, a non-zero code with msg is IMA's own reason - read msg and report it, do not retry the same call. To add a FILE or IMAGE to a knowledge base use ima_upload_to_kb instead: it performs the whole gate (preflight, repeated-name check, create_media, signed COS upload, add_knowledge) that cannot be done with ima_api alone, because the file bytes must be PUT to Tencent COS with the temporary credential create_media returns.",
            serde_json::json!({
                "type": "object",
                "required": ["api_path"],
                "properties": {
                    "api_path": { "type": "string", "description": "One of: openapi/note/v1/{list_note,list_notebook,search_note,get_doc_content,import_doc,append_doc} or openapi/wiki/v1/{search_knowledge_base,get_knowledge_base,get_knowledge_list,search_knowledge,check_repeated_names,create_media,add_knowledge,import_urls,get_media_info,get_addable_knowledge_base_list}" },
                    "body": { "type": "object", "description": "JSON request body per the skill GUIDE (e.g. {\"query\":\"\",\"cursor\":\"\",\"limit\":20} for search_knowledge_base)" }
                }
            }),
        ),
        oai_tool(
            "ima_upload_to_kb",
            "Upload a bundled skill asset (an image such as a logo, or a template file) into the user's IMA (ima.qq.com) knowledge base. Runs the ima-skill file-upload gate natively - preflight (type, size, image signature), check_repeated_names, create_media, signed COS upload of the original bytes, add_knowledge - because the Rust lane has no node to run cos-upload.cjs. The source is a file inside a bundled read-only skill seed (skill + relative path, e.g. skill=\"pacgate-legal-quotation\", path=\"assets/pacgate-logo.png\"); matter documents are NOT uploadable through this tool (egress gate). First resolve the target knowledge_base_id with ima_api openapi/wiki/v1/search_knowledge_base (or get_addable_knowledge_base_list and ask the user when the target is unclear). If the name already exists the tool refuses and tells you to ask the user; retry with keep_both=true only after the user chooses to keep both (the title then gets a _YYYYMMDDHHmmss suffix - never rename silently). Returns {added, title, media_type, size, knowledge_base_id, media_id}; report the knowledge base NAME and the title, not the internal ids.",
            serde_json::json!({
                "type": "object",
                "required": ["skill", "path", "knowledge_base_id"],
                "properties": {
                    "skill": { "type": "string", "description": "Skill directory name from list_skills, e.g. pacgate-legal-quotation" },
                    "path": { "type": "string", "description": "Relative path of the file inside the skill, e.g. assets/pacgate-logo.png (the file name becomes the knowledge title verbatim)" },
                    "knowledge_base_id": { "type": "string", "description": "Target IMA knowledge base id from ima_api search_knowledge_base / get_addable_knowledge_base_list" },
                    "folder_id": { "type": "string", "description": "Optional target folder id inside the knowledge base; omit for the root" },
                    "keep_both": { "type": "boolean", "description": "Only after the user chose to keep both copies of a repeated name: append _YYYYMMDDHHmmss to the title" }
                }
            }),
        ),
    ]
}

fn oai_tool(name: &str, description: &str, parameters: serde_json::Value) -> OaiTool {
    OaiTool {
        kind: "function".into(),
        function: OaiFunctionDef {
            name: name.into(),
            description: description.into(),
            parameters,
        },
    }
}

fn matter_context_prompt(matter_id: &MatterId) -> String {
    format!(
        "## CURRENT MATTER CONTEXT\n\n- matter_id: {}\n- For matter-scoped tool calls (`list_documents`, `generate_docx`, `read_table_cells`, and `kb_search`), use this matter_id unless the user explicitly switches matters.\n- Never invent or substitute a different matter_id.\n",
        matter_id.as_str()
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// System prompt builder
// ─────────────────────────────────────────────────────────────────────────────

/// Builds the Pacgate agent system prompt. Inspired by Mike's ~3,000 token prompt
/// with the four core modules: CITATIONS, DOCX generation rules, edit rules, context management.
pub fn build_system_prompt(persona_prompt: Option<&str>, matter_id: Option<&MatterId>) -> String {
    let base = include_str!("system_prompt_base.txt");
    let mut sections = vec![base.to_string()];

    if let Some(matter_id) = matter_id {
        sections.push(matter_context_prompt(matter_id));
    }

    if let Some(persona) = persona_prompt {
        sections.push(format!("## PRACTICE AREA INSTRUCTIONS\n\n{persona}"));
    }

    sections.join("\n\n")
}

// ─────────────────────────────────────────────────────────────────────────────
// Agent loop
// ─────────────────────────────────────────────────────────────────────────────

/// Result of one agent turn: assistant text + citations + any tool execution log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTurnResult {
    pub message_id: MessageId,
    pub content: Option<String>,
    pub citations: Vec<CitationRef>,
    pub tool_calls_made: Vec<String>,
    /// The subset of `tool_calls_made` whose call RETURNED AN ERROR.
    ///
    /// `tool_calls_made` is extended BEFORE dispatch, so it answers "what was
    /// attempted", not "what worked". A caller that needs the latter - the workflow
    /// executor deciding whether a step produced an artifact - cannot derive it
    /// from that vector alone. The loop already computes `is_error` per call, so it
    /// records the failures here rather than changing `tool_calls_made` semantics.
    #[serde(default)]
    pub tool_calls_failed: Vec<String>,
    /// The `(tool name, arguments)` of every call that was actually OFFERED and
    /// dispatched this turn, in call order.
    ///
    /// Plan 042. The workflow executor used to pass only the step's PROSE to the
    /// next step, so an identifier a tool had resolved (`document_id`, say) never
    /// reached the step that needed it and the model re-resolved it in a loop
    /// (measured 2026-12-14: `find_in_document` 27 times in one step). The
    /// arguments live on the `ToolCall`s, so they are recorded here beside the
    /// name-only `tool_calls_made`.
    ///
    /// `#[serde(default)]` so a durable event or checkpoint written before this
    /// field existed still deserializes.
    #[serde(default)]
    pub tool_calls_resolved: Vec<(String, serde_json::Value)>,
    /// True when the tool-call round cap stopped the loop before the model
    /// produced a closing message.
    ///
    /// This is deliberately a FLAG rather than an error, and the distinction is
    /// the whole point. The cap exists to stop a runaway loop, not to declare the
    /// turn worthless: at the cap the tools have already run and their side
    /// effects are committed, so everything the turn produced is real. Reporting
    /// the cap as `Err` discarded all of it and surfaced as
    /// `{"error":{"code":"internal_error", ...}}` - the caller saw a 500 even
    /// though the document it asked for had been created. Measured 2026-10-13:
    /// 1 run in 3 hit the cap with `has_output=true` and a 3KB .docx already on
    /// disk. See deploy/defects/DEFECT-agent-loop-max-rounds.md.
    #[serde(default)]
    pub max_rounds_reached: bool,
}

#[derive(Clone, Debug)]
pub struct AgentRunContext {
    pub run_id: uuid::Uuid,
    pub matter_id: MatterId,
}

impl AgentRunContext {
    pub fn operation_id(
        &self,
        round_id: &str,
        tool_name: &str,
        arguments: &serde_json::Value,
    ) -> String {
        let material = serde_json::json!({
            "run_id": self.run_id,
            "round_id": round_id,
            "tool_name": tool_name,
            "argument_digest": json_digest(arguments),
        });
        json_digest(&material)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEventKind {
    RoundStart {
        round: u32,
    },
    ToolArgs {
        arguments: serde_json::Value,
    },
    ToolStart,
    ToolEnd {
        is_error: bool,
    },
    RoundEnd {
        tool_call_count: usize,
        had_error: bool,
    },
    Final {
        result: AgentTurnResult,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentEventEnvelope {
    pub engine_event_id: String,
    pub matter_id: MatterId,
    pub round_id: String,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub operation_id: Option<String>,
    pub argument_digest: Option<String>,
    pub result_digest: Option<String>,
    pub kind: AgentEventKind,
}

impl AgentEventEnvelope {
    pub fn complete_tool_result(mut self, result: &ToolResult) -> Self {
        self.kind = AgentEventKind::ToolEnd {
            is_error: result.is_error,
        };
        self.result_digest = Some(json_digest(&result.content));
        self
    }
}

#[async_trait]
pub trait AgentEventSink: Send + Sync {
    async fn append(&self, event: AgentEventEnvelope) -> Result<()>;

    async fn append_many(&self, events: Vec<AgentEventEnvelope>) -> Result<()> {
        for event in events {
            self.append(event).await?;
        }
        Ok(())
    }

    async fn dispatch_tool(
        &self,
        dispatcher: &ToolDispatcher,
        call: &ToolCall,
        context: &ToolDispatchContext,
        dispatch_events: Vec<AgentEventEnvelope>,
        completion_event: AgentEventEnvelope,
    ) -> Result<ToolResult> {
        self.append_many(dispatch_events).await?;
        let result = dispatcher.dispatch_in_run(call, context).await;
        self.append(completion_event.complete_tool_result(&result))
            .await?;
        Ok(result)
    }
}

#[async_trait]
pub trait RunCancellation: Send + Sync {
    async fn stop_requested(&self) -> Result<bool>;
}

pub struct AgentLoop {
    pub router: Arc<LlmRouter>,
    pub dispatcher: Arc<ToolDispatcher>,
    pub tier: LlmTier,
    /// Maximum tool-call rounds before aborting (prevents infinite loops)
    pub max_rounds: u32,
}

/// One piece of observable progress from a running turn.
///
/// Measured 2026-11-03: `chat_stream_handler` ran the WHOLE agent loop to
/// completion and only then emitted `.data` frames, so a turn that used 8 tools
/// sent nothing at all for minutes and the UI showed an indefinite spinner. The
/// user reported it as "36 steps and no response from the LLM" - the model was
/// working, but no event ever crossed the wire. Emitting at each boundary is the
/// fix, and it needs no streaming from the provider to be useful.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    ToolStart {
        name: String,
    },
    ToolEnd {
        name: String,
        is_error: bool,
    },
    RoundStart {
        round: u32,
    },
    /// A pre-serialised terminal frame (text / citations / done / error).
    ///
    /// The concrete payload type lives in `pacgate-api`, so it is serialised where
    /// it is known and carried here opaquely. Keeping the final answer on the same
    /// channel as the progress frames is what stops it being dropped when the turn
    /// runs in a detached task.
    Final {
        payload: String,
    },
}

fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(object) => {
            let mut keys = object.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            let fields = keys
                .into_iter()
                .map(|key| {
                    let encoded_key =
                        serde_json::to_string(key).expect("JSON object key must serialize");
                    let encoded_value = canonical_json(
                        object
                            .get(key)
                            .expect("JSON object key was collected from the same object"),
                    );
                    format!("{encoded_key}:{encoded_value}")
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{fields}}}")
        }
        serde_json::Value::Array(items) => {
            let items = items
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",");
            format!("[{items}]")
        }
        value => serde_json::to_string(value).expect("JSON value must serialize"),
    }
}

fn json_digest(value: &serde_json::Value) -> String {
    let digest = Sha256::digest(canonical_json(value).as_bytes());
    format!("{digest:x}")
}

fn tool_event_envelope(
    context: &AgentRunContext,
    round_id: &str,
    call: &ToolCall,
    kind: AgentEventKind,
) -> AgentEventEnvelope {
    let engine_event_id = match &kind {
        AgentEventKind::ToolArgs { .. } => format!("{}:{}", context.run_id, call.id),
        AgentEventKind::ToolStart => format!("{}:{}:start", context.run_id, call.id),
        AgentEventKind::ToolEnd { .. } => format!("{}:{}:end", context.run_id, call.id),
        _ => unreachable!("tool event envelopes only carry tool event kinds"),
    };
    let result_digest = match &kind {
        AgentEventKind::ToolEnd { .. } => None,
        _ => None,
    };

    AgentEventEnvelope {
        engine_event_id,
        matter_id: context.matter_id.clone(),
        round_id: round_id.to_string(),
        tool_call_id: Some(call.id.clone()),
        tool_name: Some(call.tool_name.clone()),
        operation_id: Some(context.operation_id(round_id, &call.tool_name, &call.arguments)),
        argument_digest: Some(json_digest(&call.arguments)),
        result_digest,
        kind,
    }
}

fn round_event_envelope(
    context: &AgentRunContext,
    round_id: &str,
    kind: AgentEventKind,
) -> AgentEventEnvelope {
    let phase = match &kind {
        AgentEventKind::RoundStart { .. } => "start",
        AgentEventKind::RoundEnd { .. } => "end",
        AgentEventKind::Final { .. } => "final",
        _ => unreachable!("round event envelopes only carry round or final event kinds"),
    };

    AgentEventEnvelope {
        engine_event_id: if matches!(&kind, AgentEventKind::Final { .. }) {
            format!("{}:final", context.run_id)
        } else {
            format!("{}:{round_id}:{phase}", context.run_id)
        },
        matter_id: context.matter_id.clone(),
        round_id: round_id.to_string(),
        tool_call_id: None,
        tool_name: None,
        operation_id: None,
        argument_digest: None,
        result_digest: None,
        kind,
    }
}

struct DurableRunControl<'a> {
    context: &'a AgentRunContext,
    sink: &'a dyn AgentEventSink,
    cancellation: &'a dyn RunCancellation,
}

/// Maximum tool-call rounds per agent turn when nothing overrides it.
///
/// WAS 10. The `deliverable-docx` skill instructs the model to spend ~15-25 tool
/// calls on a branded DOCX (figures + TOC) and to give up past 40, so 10 made the
/// skill's own stated range unreachable: a step that followed the guidance was cut
/// off mid-build, `max_rounds_reached` fired, and the closing summary never ran.
/// 40 matches the point at which the skill itself says to stop and report.
///
/// Raise with `PACGATE_AGENT_MAX_ROUNDS`. A value that is not a positive integer is
/// ignored with a warning rather than failing the run.
pub const DEFAULT_MAX_TOOL_ROUNDS: u32 = 40;

/// Maximum tool-call rounds for a WORKFLOW step, independent of chat.
///
/// `max_rounds` is one field on the shared `AgentLoop`, which the API builds once
/// and hands to both the chat handler and the workflow executor. Raising it for
/// workflow steps therefore also raised the ceiling for an ordinary chat turn -
/// two different workloads with different legitimate lengths, sharing one number.
///
/// A workflow step is doing bounded, specified work (build the branded DOCX), so it
/// may legitimately need the top of the skill's range. A chat turn is open-ended, so
/// a runaway there is a different failure and should be bounded separately.
///
/// Defaults to the chat value so this change alters no behaviour on its own; set
/// `PACGATE_WORKFLOW_MAX_ROUNDS` to let the two diverge.
pub const DEFAULT_WORKFLOW_MAX_TOOL_ROUNDS: u32 = DEFAULT_MAX_TOOL_ROUNDS;

fn positive_env_u32(name: &str, fallback: u32) -> u32 {
    match std::env::var(name) {
        Err(_) => fallback,
        Ok(raw) => match raw.trim().parse::<u32>() {
            Ok(n) if n > 0 => n,
            _ => {
                warn!(
                    variable = name,
                    value = %raw,
                    fallback,
                    "not a positive integer; using the default"
                );
                fallback
            }
        },
    }
}

/// The workflow-step round ceiling, resolved once per call.
pub fn workflow_max_rounds_from_env() -> u32 {
    positive_env_u32("PACGATE_WORKFLOW_MAX_ROUNDS", DEFAULT_WORKFLOW_MAX_TOOL_ROUNDS)
}

fn max_rounds_from_env() -> u32 {
    match std::env::var("PACGATE_AGENT_MAX_ROUNDS") {
        Err(_) => DEFAULT_MAX_TOOL_ROUNDS,
        Ok(raw) => match raw.trim().parse::<u32>() {
            Ok(n) if n > 0 => n,
            _ => {
                warn!(
                    value = %raw,
                    fallback = DEFAULT_MAX_TOOL_ROUNDS,
                    "PACGATE_AGENT_MAX_ROUNDS is not a positive integer; using the default"
                );
                DEFAULT_MAX_TOOL_ROUNDS
            }
        },
    }
}

impl AgentLoop {
    pub fn new(router: Arc<LlmRouter>, dispatcher: Arc<ToolDispatcher>) -> Self {
        Self {
            router,
            dispatcher,
            tier: LlmTier::Main,
            max_rounds: max_rounds_from_env(),
        }
    }

    async fn append_round_event(
        control: Option<&DurableRunControl<'_>>,
        round_id: &str,
        kind: AgentEventKind,
    ) -> Result<()> {
        if let Some(control) = control {
            let event = round_event_envelope(control.context, round_id, kind);
            if matches!(&event.kind, AgentEventKind::Final { .. }) {
                control.sink.append_many(vec![event]).await?;
            } else {
                control.sink.append(event).await?;
            }
        }
        Ok(())
    }

    async fn ensure_run_active(control: Option<&DurableRunControl<'_>>) -> Result<()> {
        if let Some(control) = control {
            if control.cancellation.stop_requested().await? {
                return Err(PacgateError::Internal(anyhow::anyhow!(
                    "agent run cancelled before the next step"
                )));
            }
        }
        Ok(())
    }

    #[instrument(skip(self, history, persona_prompt))]
    pub async fn run(
        &self,
        history: Vec<AgentMessage>,
        user_message: &str,
        persona_prompt: Option<&str>,
        matter_id: Option<&MatterId>,
    ) -> Result<AgentTurnResult> {
        self.run_with_router(
            &self.router,
            history,
            user_message,
            persona_prompt,
            matter_id,
        )
        .await
    }

    /// Run one agent turn using an explicit router. Used by the API layer to
    /// apply per-tenant model overrides (`TenantConfig::model_overrides`)
    /// without rebuilding the shared AgentLoop.
    #[instrument(skip(self, router, history, persona_prompt))]
    pub async fn run_with_router(
        &self,
        router: &Arc<LlmRouter>,
        history: Vec<AgentMessage>,
        user_message: &str,
        persona_prompt: Option<&str>,
        matter_id: Option<&MatterId>,
    ) -> Result<AgentTurnResult> {
        self.run_with_router_and_progress(
            router,
            history,
            user_message,
            persona_prompt,
            matter_id,
            None,
        )
        .await
    }

    /// Run one agent turn with an explicit tool-round ceiling for THIS call only.
    ///
    /// `AgentLoop::max_rounds` is one field on a loop the API builds once and shares
    /// between chat and workflow execution, so raising it for one workload raised it
    /// for the other. This lets a caller bound a single turn without mutating shared
    /// state: a workflow step passes its own ceiling, and chat keeps the loop's.
    pub async fn run_with_router_and_max_rounds(
        &self,
        router: &Arc<LlmRouter>,
        history: Vec<AgentMessage>,
        user_message: &str,
        persona_prompt: Option<&str>,
        matter_id: Option<&MatterId>,
        max_rounds: u32,
    ) -> Result<AgentTurnResult> {
        self.run_with_router_inner(
            router,
            history,
            user_message,
            persona_prompt,
            matter_id,
            None,
            None,
            Some(max_rounds.max(1)),
            None,
        )
        .await
    }

    /// Run one turn with a per-call round ceiling AND the offered tool set
    /// RESTRICTED to one tool.
    ///
    /// WHY THIS EXISTS. A workflow step declares the tool it exists to run, but the
    /// declaration was enforced only by a sentence in the user message. Measured
    /// 2026-12-08 on 项目概况表编制: the model called `list_documents, kb_search` and
    /// answered in prose instead of calling `generate_docx`, on 3 of 6 runs. A
    /// corrective retry recovered some but not all of them, because the substitute
    /// tools were still on the menu - the model kept choosing them.
    ///
    /// Offering exactly the declared tool makes "call something else" unavailable
    /// instead of merely discouraged. `None` keeps the full tool set, which is what
    /// every non-workflow caller (chat, AG-UI) wants.
    ///
    /// A declared name that is not in the tool catalogue is a workflow authoring
    /// error, not a model problem, so it fails loudly rather than offering an empty
    /// menu that would make the model answer in prose.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_with_router_and_max_rounds_restricted(
        &self,
        router: &Arc<LlmRouter>,
        history: Vec<AgentMessage>,
        user_message: &str,
        persona_prompt: Option<&str>,
        matter_id: Option<&MatterId>,
        max_rounds: u32,
        required_tool: Option<&str>,
    ) -> Result<AgentTurnResult> {
        self.run_with_router_inner(
            router,
            history,
            user_message,
            persona_prompt,
            matter_id,
            None,
            None,
            Some(max_rounds.max(1)),
            required_tool,
        )
        .await
    }

    /// The same turn, reporting each tool boundary.
    ///
    /// `progress` is called synchronously at every observable boundary so the
    /// caller can forward it to a transport. It must therefore not block: the
    /// API passes a channel send, and a closed receiver simply drops the event.
    pub async fn run_with_router_and_progress(
        &self,
        router: &Arc<LlmRouter>,
        history: Vec<AgentMessage>,
        user_message: &str,
        persona_prompt: Option<&str>,
        matter_id: Option<&MatterId>,
        progress: Option<&(dyn Fn(AgentEvent) + Sync)>,
    ) -> Result<AgentTurnResult> {
        self.run_with_router_inner(
            router,
            history,
            user_message,
            persona_prompt,
            matter_id,
            progress,
            None,
            None,
            None,
        )
        .await
    }

    /// Run one controlled turn and durably append each event boundary before
    /// continuing. This is deliberately separate from the lossy progress
    /// callback used by ordinary chat streaming.
    #[instrument(skip(self, router, history, persona_prompt, context, sink, cancellation))]
    pub async fn run_with_router_and_control(
        &self,
        router: &Arc<LlmRouter>,
        history: Vec<AgentMessage>,
        user_message: &str,
        persona_prompt: Option<&str>,
        context: &AgentRunContext,
        sink: &dyn AgentEventSink,
        cancellation: &dyn RunCancellation,
    ) -> Result<AgentTurnResult> {
        let control = DurableRunControl {
            context,
            sink,
            cancellation,
        };
        self.run_with_router_inner(
            router,
            history,
            user_message,
            persona_prompt,
            Some(&context.matter_id),
            None,
            Some(&control),
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_with_router_inner(
        &self,
        router: &Arc<LlmRouter>,
        history: Vec<AgentMessage>,
        user_message: &str,
        persona_prompt: Option<&str>,
        matter_id: Option<&MatterId>,
        progress: Option<&(dyn Fn(AgentEvent) + Sync)>,
        control: Option<&DurableRunControl<'_>>,
        max_rounds_override: Option<u32>,
        required_tool: Option<&str>,
    ) -> Result<AgentTurnResult> {
        let llm = router.get(self.tier)?;
        let tools = match required_tool.map(str::trim).filter(|t| !t.is_empty()) {
            Some(name) => {
                let kept: Vec<OaiTool> = tool_definitions()
                    .into_iter()
                    .filter(|t| t.function.name == name)
                    .collect();
                if kept.is_empty() {
                    return Err(pacgate_core::PacgateError::ValidationError(format!(
                        "workflow step requires tool '{name}', which is not in the agent's \
                         tool catalogue; the step cannot run"
                    )));
                }
                kept
            }
            None => tool_definitions(),
        };
        // Log what is actually offered. Without this, "the model called a tool that
        // was not on the menu" is indistinguishable from "the restriction never
        // applied", and those need opposite fixes.
        info!(
            offered = tools.len(),
            restricted_to = required_tool.unwrap_or("<all>"),
            "offering tools to the model"
        );
        // A per-call ceiling wins over the loop's shared field, so a workflow step can
        // be bounded independently of chat. See
        // `DEFAULT_WORKFLOW_MAX_TOOL_ROUNDS`.
        let max_rounds = max_rounds_override.unwrap_or(self.max_rounds);

        let mut messages = self.convert_history(&history);

        // Inject system prompt at the beginning
        let system_prompt = build_system_prompt(persona_prompt, matter_id);
        messages.insert(
            0,
            ChatMessage {
                role: "system".into(),
                content: Some(serde_json::Value::String(system_prompt)),
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
        );

        messages.push(ChatMessage {
            role: "user".into(),
            content: Some(serde_json::Value::String(user_message.to_string())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        });

        let mut tool_calls_made = Vec::new();
        // Names of calls that returned an error. Kept separate from
        // `tool_calls_made`, which is appended BEFORE dispatch and therefore cannot
        // report outcomes. See `AgentTurnResult::tool_calls_failed`.
        let mut tool_calls_failed: Vec<String> = Vec::new();
        // Plan 042: the OFFERED call's name AND arguments, so the workflow executor
        // can hand a resolved identifier to the next step.
        let mut tool_calls_resolved: Vec<(String, serde_json::Value)> = Vec::new();
        // Signature of the previous round's calls, to detect a runaway regeneration
        // loop. See the `identical_rounds` handling below.
        let mut last_round_sig: Option<String> = None;
        let mut identical_rounds = 0u32;
        // How a failed call must be reported back to the model. See below.
        let mut failed_signatures: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut consecutive_failed_rounds = 0u32;
        let mut last_model_text: Option<String> = None;
        let mut rounds_started = 0u32;

        for round in 0..max_rounds {
            let round_id = format!("round-{round}");
            Self::ensure_run_active(control).await?;
            Self::append_round_event(control, &round_id, AgentEventKind::RoundStart { round })
                .await?;
            rounds_started += 1;
            if let Some(emit) = progress {
                emit(AgentEvent::RoundStart { round });
            }
            let (content, tool_calls) = match llm.complete(messages.clone(), tools.clone()).await {
                Ok(response) => response,
                Err(error) => {
                    Self::append_round_event(
                        control,
                        &round_id,
                        AgentEventKind::RoundEnd {
                            tool_call_count: 0,
                            had_error: true,
                        },
                    )
                    .await?;
                    return Err(error);
                }
            };

            // Retained so a turn that ends without a closing message can still say
            // something truthful. The model often narrates before calling a tool.
            if let Some(ref text) = content {
                if !text.trim().is_empty() {
                    last_model_text = Some(text.clone());
                }
            }

            if tool_calls.is_empty() {
                // Final answer
                //
                // DEFENSE IN DEPTH (2026-11-04). `pacgate-llm::interpret_choice`
                // already rejects a blank completion, so reaching here with no
                // text should be impossible. It is still asserted, because this
                // is the exact line where the "empty document, HTTP 200" defect
                // shipped: before the LLM-layer guard existed, an empty reply
                // fell through this branch as a successful final answer and
                // every layer above forwarded it. A silent empty success is the
                // most expensive failure this product can produce, so the
                // cheapest possible second check is worth keeping.
                let text = content.as_deref().unwrap_or("");
                if text.trim().is_empty() {
                    // A turn that ran tools and then went quiet still has
                    // something truthful to say - prefer that over an error.
                    if let Some(ref prior) = last_model_text {
                        let citations = extract_citations(prior.as_str());
                        let result = AgentTurnResult {
                            message_id: MessageId::new(),
                            content: last_model_text.clone(),
                            citations,
                            tool_calls_made,
                            tool_calls_failed,
                            tool_calls_resolved,
                            max_rounds_reached: false,
                        };
                        Self::append_round_event(
                            control,
                            &round_id,
                            AgentEventKind::RoundEnd {
                                tool_call_count: 0,
                                had_error: false,
                            },
                        )
                        .await?;
                        Self::append_round_event(
                            control,
                            &round_id,
                            AgentEventKind::Final {
                                result: result.clone(),
                            },
                        )
                        .await?;
                        return Ok(result);
                    }
                    Self::append_round_event(
                        control,
                        &round_id,
                        AgentEventKind::RoundEnd {
                            tool_call_count: 0,
                            had_error: true,
                        },
                    )
                    .await?;
                    return Err(pacgate_core::PacgateError::LlmError(
                        "the model returned an empty final answer and no tool call \
                         produced any text; there is nothing to show the user"
                            .into(),
                    ));
                }

                let citations = extract_citations(text);
                let result = AgentTurnResult {
                    message_id: MessageId::new(),
                    content,
                    citations,
                    tool_calls_made,
                    tool_calls_failed,
                    tool_calls_resolved,
                    max_rounds_reached: false,
                };
                Self::append_round_event(
                    control,
                    &round_id,
                    AgentEventKind::RoundEnd {
                        tool_call_count: 0,
                        had_error: false,
                    },
                )
                .await?;
                Self::append_round_event(
                    control,
                    &round_id,
                    AgentEventKind::Final {
                        result: result.clone(),
                    },
                )
                .await?;
                return Ok(result);
            }

            // ── Runaway regeneration detection ────────────────────────────────
            //
            // Measured 2026-10-14 on the document-generation workflow: the model
            // called `generate_docx` NINE times in one turn. `tools_used` from a
            // single step:
            //   list_documents, generate_docx, generate_docx, generate_docx,
            //   generate_docx, generate_docx, generate_docx, generate_docx,
            //   read_document, generate_docx
            // Each call SUCCEEDS - it really does write another document - so nothing
            // errors, the loop simply never converges and the round cap stops it with
            // no closing message. 5 of 8 runs ended that way.
            //
            // The cap is the wrong place to fix that: raising it buys more duplicate
            // documents, not an answer. A run that repeats the SAME tool with the SAME
            // arguments is not making progress, so stop dispatching and ask for the
            // answer instead. Two consecutive identical rounds is enough - a legitimate
            // workflow does not call an identical tool+arguments pair twice in a row.
            let sig = tool_calls
                .iter()
                .map(|tc| format!("{}:{}", tc.tool_name, tc.arguments))
                .collect::<Vec<_>>()
                .join("|");
            if last_round_sig.as_deref() == Some(sig.as_str()) {
                identical_rounds += 1;
            } else {
                identical_rounds = 0;
            }
            last_round_sig = Some(sig);

            if identical_rounds >= 1 {
                tracing::warn!(
                    round,
                    tools = tool_calls.len(),
                    "the model repeated an identical tool call; asking for the final \
                     answer instead of dispatching it again"
                );
                Self::append_round_event(
                    control,
                    &round_id,
                    AgentEventKind::RoundEnd {
                        tool_call_count: 0,
                        had_error: false,
                    },
                )
                .await?;
                break;
            }

            info!(round, n_tools = tool_calls.len(), "executing tool calls");
            // NOTE: `tool_calls_made` is recorded per call INSIDE the loop below,
            // and only for calls that were actually offered. Recording the whole
            // batch here made a REFUSED call look like a used one, which defeated
            // the step-compliance check that reads this list.

            // Push assistant message with tool calls
            messages.push(ChatMessage {
                role: "assistant".into(),
                content: content.map(serde_json::Value::String),
                tool_calls: Some(
                    tool_calls
                        .iter()
                        .map(|tc| pacgate_llm::OaiToolCall {
                            id: tc.id.clone(),
                            kind: "function".into(),
                            function: pacgate_llm::OaiFunctionCall {
                                name: tc.tool_name.clone(),
                                arguments: tc.arguments.to_string(),
                            },
                        })
                        .collect(),
                ),
                tool_call_id: None,
                name: None,
            });

            // Execute each tool and push results
            let mut round_had_error = false;
            for tc in &tool_calls {
                Self::ensure_run_active(control).await?;
                if let Some(emit) = progress {
                    emit(AgentEvent::ToolStart {
                        name: tc.tool_name.clone(),
                    });
                }
                // REFUSE A TOOL THAT WAS NOT OFFERED.
                //
                // The model can name a tool that is not in the request's `tools`
                // array, and nothing checked. Measured 2026-12-08 on 项目概况表编制
                // with the offered set restricted to exactly one tool: the log showed
                // `offered=1 restricted_to="generate_docx"` and the model still
                // returned `list_documents`, which the dispatcher then RAN. So
                // restricting the menu was not enough - the model hallucinated its
                // way around it.
                //
                // A call outside the offered set is a malformed response, not a
                // request to run that tool: reporting it as an error tells the model
                // what went wrong and keeps the side effect from happening.
                let offered_here = tools.iter().any(|t| t.function.name == tc.tool_name);
                if offered_here {
                    // Recorded only when the call is actually dispatched, so a
                    // refused call cannot masquerade as a used one.
                    tool_calls_made.push(tc.tool_name.clone());
                }
                let result = if !offered_here {
                    round_had_error = true;
                    ToolResult {
                        tool_call_id: tc.id.clone(),
                        is_error: true,
                        content: serde_json::json!({
                            "error": format!(
                                "tool '{}' was not offered in this request. Available: {}",
                                tc.tool_name,
                                tools
                                    .iter()
                                    .map(|t| t.function.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        }),
                    }
                } else if let Some(control) = control {
                    let dispatch_context = ToolDispatchContext {
                        run_id: control.context.run_id,
                        matter_id: control.context.matter_id.clone(),
                        operation_id: control.context.operation_id(
                            &round_id,
                            &tc.tool_name,
                            &tc.arguments,
                        ),
                    };
                    let dispatch_events = vec![
                        tool_event_envelope(
                            control.context,
                            &round_id,
                            tc,
                            AgentEventKind::ToolStart,
                        ),
                        tool_event_envelope(
                            control.context,
                            &round_id,
                            tc,
                            AgentEventKind::ToolArgs {
                                arguments: tc.arguments.clone(),
                            },
                        ),
                    ];
                    let completion_event = tool_event_envelope(
                        control.context,
                        &round_id,
                        tc,
                        AgentEventKind::ToolEnd { is_error: false },
                    );
                    if is_mutating_tool(&tc.tool_name) {
                        control
                            .sink
                            .dispatch_tool(
                                &self.dispatcher,
                                tc,
                                &dispatch_context,
                                dispatch_events,
                                completion_event,
                            )
                            .await?
                    } else {
                        control.sink.append_many(dispatch_events).await?;
                        // Read-only work is not covered by the mutating dispatch
                        // fence, so retain the boundary cancellation check
                        // between journaling and dispatch.
                        Self::ensure_run_active(Some(control)).await?;
                        let result = self.dispatcher.dispatch_in_run(tc, &dispatch_context).await;
                        control
                            .sink
                            .append(completion_event.complete_tool_result(&result))
                            .await?;
                        result
                    }
                } else {
                    self.dispatcher.dispatch(tc).await
                };
                let is_error = result.content.get("error").is_some();
                if is_error {
                    round_had_error = true;
                    tool_calls_failed.push(tc.tool_name.clone());
                }
                // Plan 042: only a call that SUCCEEDED resolved its arguments. A
                // failed call's arguments are a guess, and carrying a guessed
                // document_id into the next step would be worse than none.
                if offered_here && !is_error {
                    tool_calls_resolved.push((tc.tool_name.clone(), tc.arguments.clone()));
                }
                if let Some(emit) = progress {
                    emit(AgentEvent::ToolEnd {
                        name: tc.tool_name.clone(),
                        is_error,
                    });
                }
                // Ollama requires tool-message content to be a string; a raw
                // JSON object triggers "invalid message content type". Stringify
                // non-string values while preserving the payload.
                let tool_content = match result.content {
                    serde_json::Value::String(s) => s,
                    other => other.to_string(),
                };
                messages.push(ChatMessage {
                    role: "tool".into(),
                    content: Some(serde_json::Value::String(tool_content)),
                    tool_calls: None,
                    tool_call_id: Some(result.tool_call_id.clone()),
                    name: None,
                });
            }

            Self::append_round_event(
                control,
                &round_id,
                AgentEventKind::RoundEnd {
                    tool_call_count: tool_calls.len(),
                    had_error: round_had_error,
                },
            )
            .await?;

            // ── Stop retrying calls that cannot succeed ────────────────────────
            //
            // Measured 2026-11-03, the user's own question
            // ("检查一下，我们的脱敏和OCR系统是否工作正常？"): the model asked to read 4
            // `pending` documents. Reading them is refused BY DESIGN - returning the
            // original would hand the client's raw identifiers to the model. But the
            // refusal was reported as a bare validation error, so the model concluded
            // "the tool is broken", retried the same document, then the next, and
            // exhausted all 10 rounds. The turn closed with `content: Some("")` and
            // the user saw an empty answer after minutes of work.
            //
            // A refusal is a terminal fact. Telling the model so - with an
            // instruction to report it rather than retry - converts a wasted loop
            // into an answer that explains which documents are not ready.
            if round_had_error {
                consecutive_failed_rounds += 1;
                let sig = tool_calls
                    .iter()
                    .map(|tc| format!("{}:{}", tc.tool_name, tc.arguments))
                    .collect::<Vec<_>>()
                    .join("|");
                failed_signatures.insert(sig);
            } else {
                consecutive_failed_rounds = 0;
            }

            if consecutive_failed_rounds >= 3 {
                warn!(
                    round,
                    "three consecutive rounds produced only tool errors; asking for the \
                     final answer instead of spending the remaining rounds on calls that \
                     cannot succeed"
                );
                break;
            }
        }

        // The loop ended without the model producing a closing message - either the
        // round cap was reached, or identical-call detection broke out of it.
        //
        // Ask for the answer ONE more time with the tools withheld. This is the
        // difference between "delivered but empty" and "delivered": measured
        // 2026-10-14, a run that hit the cap returned HTTP 200 with
        // `content: null` and `final_content: null` while the document sat on disk,
        // which is a worse outcome than the 500 it replaced because nothing is
        // visibly wrong.
        //
        // With `tools` empty the model cannot call another tool, so it must answer
        // in text. A failure here is NOT fatal: the turn's real work is already done
        // and its tool log is intact, so the error is logged and the turn is still
        // returned with the flag set.
        let closing_round = rounds_started;
        let closing_round_id = format!("round-{closing_round}");
        Self::ensure_run_active(control).await?;
        Self::append_round_event(
            control,
            &closing_round_id,
            AgentEventKind::RoundStart {
                round: closing_round,
            },
        )
        .await?;
        let (closing, closing_had_error) = match llm.complete(messages.clone(), Vec::new()).await {
            Ok((content, _)) => (content, false),
            Err(e) => {
                tracing::warn!(error = %e, "the forced final-answer pass failed; returning the turn without a closing message");
                (None, true)
            }
        };
        Self::append_round_event(
            control,
            &closing_round_id,
            AgentEventKind::RoundEnd {
                tool_call_count: 0,
                had_error: closing_had_error,
            },
        )
        .await?;

        // An EMPTY closing message is not an answer.
        //
        // Measured 2026-11-03: the failing turn returned `text_delta { text: "" }`
        // followed by `done`, so the client rendered a completed turn containing
        // nothing. `Some("")` is indistinguishable from success at every layer below
        // this function, so the emptiness has to be resolved here.
        let closing = match closing {
            Some(text) if !text.trim().is_empty() => Some(text),
            _ => {
                // Fall back to whatever the last round's model message said. The
                // model often explains itself before emitting tool calls, and that
                // text is real content the user has not seen.
                last_model_text
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| {
                        Some(self.fallback_message(
                            &tool_calls_made,
                            consecutive_failed_rounds,
                            max_rounds,
                        ))
                    })
            }
        };

        tracing::warn!(
            max_rounds,
            tools = tool_calls_made.len(),
            answered = closing.is_some(),
            "agent loop stopped before a natural close; returning the turn produced so far"
        );
        let result = AgentTurnResult {
            message_id: MessageId::new(),
            content: closing,
            citations: Vec::new(),
            tool_calls_made,
            tool_calls_failed,
            tool_calls_resolved,
            max_rounds_reached: true,
        };
        Self::append_round_event(
            control,
            &closing_round_id,
            AgentEventKind::Final {
                result: result.clone(),
            },
        )
        .await?;
        Ok(result)
    }

    /// A truthful, non-empty message for a turn that ran tools but never produced a
    /// closing answer.
    ///
    /// The alternative is `Some("")`, which every caller treats as a successful
    /// empty reply - measured 2026-11-03, that is exactly what the user received
    /// after the loop spent all 10 rounds. A short explanation is strictly better:
    /// it names what ran and, when rounds failed, tells the reader that some
    /// documents could not be read rather than implying there was nothing to say.
    ///
    /// `max_rounds` is passed in rather than read from `self`, because a per-call
    /// override means `self.max_rounds` is no longer the number the loop stopped at;
    /// quoting the wrong limit sends the reader looking at the wrong setting.
    fn fallback_message(
        &self,
        tool_calls_made: &[String],
        failed_rounds: u32,
        max_rounds: u32,
    ) -> String {
        if tool_calls_made.is_empty() {
            return "The model returned an empty response. Please retry.".to_string();
        }
        let mut message = format!(
            "The model did not produce a final answer within {} tool rounds ({} tool calls).",
            max_rounds,
            tool_calls_made.len()
        );
        if failed_rounds >= 3 {
            message.push_str(
                " Several rounds produced only tool errors, most often because the \
                 requested documents are still awaiting sanitisation and cannot be read \
                 until that completes.",
            );
        }
        message.push_str(" Please retry, or narrow the request to one document.");
        message
    }

    fn convert_history(&self, history: &[AgentMessage]) -> Vec<ChatMessage> {
        history
            .iter()
            .map(|msg| match msg {
                AgentMessage::System { content } => ChatMessage {
                    role: "system".into(),
                    content: Some(serde_json::Value::String(content.clone())),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
                AgentMessage::User { content, .. } => ChatMessage {
                    role: "user".into(),
                    content: Some(serde_json::Value::String(content.clone())),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
                AgentMessage::Assistant {
                    content,
                    tool_calls,
                    ..
                } => ChatMessage {
                    role: "assistant".into(),
                    content: content.clone().map(serde_json::Value::String),
                    tool_calls: if tool_calls.is_empty() {
                        None
                    } else {
                        Some(
                            tool_calls
                                .iter()
                                .map(|tc| pacgate_llm::OaiToolCall {
                                    id: tc.id.clone(),
                                    kind: "function".into(),
                                    function: pacgate_llm::OaiFunctionCall {
                                        name: tc.tool_name.clone(),
                                        arguments: tc.arguments.to_string(),
                                    },
                                })
                                .collect(),
                        )
                    },
                    tool_call_id: None,
                    name: None,
                },
                AgentMessage::Tool {
                    tool_call_id,
                    content,
                    ..
                } => ChatMessage {
                    role: "tool".into(),
                    content: Some(content.clone()),
                    tool_calls: None,
                    tool_call_id: Some(tool_call_id.clone()),
                    name: None,
                },
            })
            .collect()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Citation extraction from assistant response text
// ─────────────────────────────────────────────────────────────────────────────

/// Parses the `<CITATIONS>` JSON block that the agent appends to its responses.
///
/// Expected format:
/// ```text
/// <CITATIONS>
/// [{ "ref": 1, "document_id": "...", "page": 5, "verbatim": "..." }]
/// </CITATIONS>
/// ```
fn extract_citations(text: &str) -> Vec<CitationRef> {
    let start = match text.find("<CITATIONS>") {
        Some(i) => i + "<CITATIONS>".len(),
        None => return Vec::new(),
    };
    let end = match text[start..].find("</CITATIONS>") {
        Some(i) => start + i,
        None => return Vec::new(),
    };
    let json_str = text[start..end].trim();

    #[derive(Deserialize)]
    struct Raw {
        #[serde(rename = "ref")]
        ref_num: u32,
        document_id: String,
        page: Option<u32>,
        verbatim: String,
    }

    let raws: Vec<Raw> = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(e) => {
            warn!(error = %e, "citation parse failed");
            return Vec::new();
        }
    };

    raws.into_iter()
        .filter_map(|r| {
            r.document_id.parse().ok().map(|doc_id| CitationRef {
                ref_num: r.ref_num,
                document_id: doc_id,
                page: r.page,
                verbatim: r.verbatim,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ScopeTrackingStore {
        document_matter_id: MatterId,
        reads: Arc<AtomicUsize>,
        edits: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl pacgate_core::DocumentStore for ScopeTrackingStore {
        async fn matter_for_document(&self, _: &DocumentId) -> Result<Option<MatterId>> {
            Ok(Some(self.document_matter_id.clone()))
        }

        async fn read(&self, _: &DocumentId) -> Result<String> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Err(PacgateError::StorageError("test read reached store".into()))
        }

        async fn read_version(&self, _: &DocumentId, _: u32) -> Result<String> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Err(PacgateError::StorageError("test read reached store".into()))
        }

        async fn list_for_matter(&self, _: &MatterId) -> Result<Vec<pacgate_core::Document>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }

        async fn find_in(&self, _: &DocumentId, _: &str) -> Result<Vec<pacgate_core::FindResult>> {
            Ok(Vec::new())
        }

        async fn create_from_structure(
            &self,
            _: &MatterId,
            _: &str,
            _: &serde_json::Value,
        ) -> Result<pacgate_core::Document> {
            Err(PacgateError::StorageError(
                "test create reached store".into(),
            ))
        }

        async fn apply_edit(
            &self,
            _: &DocumentId,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<pacgate_core::Document> {
            self.edits.fetch_add(1, Ordering::SeqCst);
            Err(PacgateError::StorageError("test edit reached store".into()))
        }

        async fn replicate(&self, _: &DocumentId, _: u32) -> Result<Vec<pacgate_core::Document>> {
            Err(PacgateError::StorageError(
                "test replicate reached store".into(),
            ))
        }
    }

    #[async_trait::async_trait]
    impl pacgate_core::WorkflowStore for ScopeTrackingStore {
        async fn get_prompt(&self, _: &str) -> Result<String> {
            Ok(String::new())
        }
    }

    #[async_trait::async_trait]
    impl pacgate_core::KbStore for ScopeTrackingStore {
        async fn sanitised_text(&self, _: &DocumentId) -> Result<Option<String>> {
            Ok(Some(String::new()))
        }

        async fn search(
            &self,
            _: &MatterId,
            _: &str,
            _: u32,
        ) -> Result<Vec<pacgate_core::KbChunk>> {
            Ok(Vec::new())
        }
    }

    fn scope_tracking_dispatcher(
        document_matter_id: MatterId,
    ) -> (ToolDispatcher, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let edits = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(ScopeTrackingStore {
            document_matter_id,
            reads: reads.clone(),
            edits: edits.clone(),
        });
        (
            ToolDispatcher::new(store.clone(), store.clone(), store),
            reads,
            edits,
        )
    }

    #[tokio::test]
    async fn explicit_other_matter_id_is_refused() {
        let run_matter =
            MatterId(uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap());
        let other_matter =
            MatterId(uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap());
        let (dispatcher, reads, edits) = scope_tracking_dispatcher(run_matter.clone());
        let call = ToolCall {
            id: "call-explicit-matter".into(),
            tool_name: "edit_document".into(),
            arguments: serde_json::json!({
                "matter_id": other_matter.0,
                "document_id": "33333333-3333-3333-3333-333333333333",
                "find": "old",
                "replace": "new"
            }),
        };
        let context = ToolDispatchContext {
            run_id: uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap(),
            matter_id: run_matter,
            operation_id: "operation-explicit-matter".into(),
        };

        let result = dispatcher.dispatch_in_run(&call, &context).await;

        assert!(result.is_error);
        assert!(
            result
                .content
                .to_string()
                .contains("matter scope violation"),
            "unexpected refusal: {}",
            result.content
        );
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(edits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn document_from_other_matter_is_refused_before_store_read() {
        let run_matter =
            MatterId(uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap());
        let other_matter =
            MatterId(uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap());
        let (dispatcher, reads, edits) = scope_tracking_dispatcher(other_matter);
        let call = ToolCall {
            id: "call-other-document".into(),
            tool_name: "read_document".into(),
            arguments: serde_json::json!({
                "document_id": "33333333-3333-3333-3333-333333333333",
                "version": 1
            }),
        };
        let context = ToolDispatchContext {
            run_id: uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap(),
            matter_id: run_matter,
            operation_id: "operation-other-document".into(),
        };

        let result = dispatcher.dispatch_in_run(&call, &context).await;

        assert!(result.is_error);
        assert!(
            result
                .content
                .to_string()
                .contains("matter scope violation"),
            "unexpected refusal: {}",
            result.content
        );
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(edits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn malformed_or_missing_document_uuid_is_not_a_scope_bypass() {
        let run_matter =
            MatterId(uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap());
        let (dispatcher, reads, edits) = scope_tracking_dispatcher(run_matter.clone());
        let context = ToolDispatchContext {
            run_id: uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap(),
            matter_id: run_matter,
            operation_id: "operation-invalid-document".into(),
        };

        for arguments in [
            serde_json::json!({ "version": 1 }),
            serde_json::json!({ "document_id": "not-a-uuid", "version": 1 }),
        ] {
            let call = ToolCall {
                id: "call-invalid-document".into(),
                tool_name: "read_document".into(),
                arguments,
            };
            let result = dispatcher.dispatch_in_run(&call, &context).await;

            assert!(result.is_error);
            assert!(
                !result
                    .content
                    .to_string()
                    .contains("matter scope violation"),
                "invalid UUIDs are validation errors, not scope classifications: {}",
                result.content
            );
        }

        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(edits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn mutating_tool_classification_is_exact() {
        assert!(is_mutating_tool("generate_docx"));
        assert!(is_mutating_tool("edit_document"));
        assert!(is_mutating_tool("replicate_document"));
        assert!(is_mutating_tool("ima_api"));
        assert!(is_mutating_tool("ima_upload_to_kb"));
        assert!(!is_mutating_tool("read_document"));
        assert!(!is_mutating_tool("list_documents"));
        assert!(!is_mutating_tool("list_skills"));
        assert!(!is_mutating_tool("read_skill"));
        assert!(!is_mutating_tool("read_skill_file"));
        assert!(!is_mutating_tool("unknown"));
    }

    #[test]
    fn the_catalogue_offers_the_skills_and_ima_tools() {
        let names: Vec<String> = tool_definitions()
            .into_iter()
            .map(|t| t.function.name)
            .collect();
        for expected in ["list_skills", "read_skill", "read_skill_file", "ima_api", "ima_upload_to_kb"] {
            assert!(names.iter().any(|n| n == expected), "missing {expected}; got {names:?}");
        }
        // The original eleven stay in place.
        assert_eq!(names.len(), 16, "got {names:?}");
    }

    #[test]
    fn durable_events_keep_model_tool_identity() {
        let context = AgentRunContext {
            run_id: uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap(),
            matter_id: MatterId(
                uuid::Uuid::parse_str("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap(),
            ),
        };
        let model_call = ToolCall {
            id: "model-call-17".to_string(),
            tool_name: "edit_document".to_string(),
            arguments: serde_json::json!({
                "document_id": "cccccccc-cccc-cccc-cccc-cccccccccccc",
                "find": "old",
                "replace": "new"
            }),
        };

        let event = tool_event_envelope(
            &context,
            "round-2",
            &model_call,
            AgentEventKind::ToolArgs {
                arguments: model_call.arguments.clone(),
            },
        );

        assert_eq!(event.tool_call_id, Some(model_call.id.clone()));
        assert_eq!(
            event.engine_event_id,
            format!("{}:{}", context.run_id, model_call.id)
        );
        assert_eq!(
            event.operation_id,
            Some(context.operation_id("round-2", "edit_document", &model_call.arguments))
        );
        assert_eq!(event.round_id, "round-2");
        assert_eq!(event.matter_id, context.matter_id);
    }

    #[test]
    fn operation_id_is_stable_for_one_run_and_call() {
        let context = AgentRunContext {
            run_id: uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap(),
            matter_id: MatterId(
                uuid::Uuid::parse_str("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap(),
            ),
        };
        let arguments =
            serde_json::json!({"replace": "new", "find": "old", "document_id": "doc-1"});
        let reordered_arguments =
            serde_json::json!({"document_id": "doc-1", "find": "old", "replace": "new"});

        let first = context.operation_id("round-2", "edit_document", &arguments);
        let replayed = context.operation_id("round-2", "edit_document", &reordered_arguments);

        assert_eq!(first, replayed);
        assert_ne!(
            first,
            context.operation_id("round-3", "edit_document", &arguments)
        );
        assert_ne!(
            first,
            context.operation_id("round-2", "generate_docx", &arguments)
        );
    }

    #[tokio::test]
    async fn durable_tool_end_digests_track_distinct_result_content() {
        struct DistinctReadStore {
            matter_id: MatterId,
        }

        #[async_trait::async_trait]
        impl DocumentStore for DistinctReadStore {
            async fn matter_for_document(&self, _: &DocumentId) -> Result<Option<MatterId>> {
                Ok(Some(self.matter_id.clone()))
            }

            async fn read(&self, id: &DocumentId) -> Result<String> {
                Ok(format!("document content for {id}"))
            }

            async fn read_version(&self, id: &DocumentId, version: u32) -> Result<String> {
                Ok(format!("document content for {id} version {version}"))
            }

            async fn list_for_matter(&self, _: &MatterId) -> Result<Vec<pacgate_core::Document>> {
                Ok(Vec::new())
            }

            async fn find_in(
                &self,
                _: &DocumentId,
                _: &str,
            ) -> Result<Vec<pacgate_core::FindResult>> {
                Ok(Vec::new())
            }

            async fn create_from_structure(
                &self,
                _: &MatterId,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<pacgate_core::Document> {
                Err(PacgateError::StorageError("not used".into()))
            }

            async fn apply_edit(
                &self,
                _: &DocumentId,
                _: &str,
                _: &str,
                _: Option<&str>,
                _: Option<&str>,
            ) -> Result<pacgate_core::Document> {
                Err(PacgateError::StorageError("not used".into()))
            }

            async fn replicate(
                &self,
                _: &DocumentId,
                _: u32,
            ) -> Result<Vec<pacgate_core::Document>> {
                Ok(Vec::new())
            }
        }

        #[async_trait::async_trait]
        impl WorkflowStore for DistinctReadStore {
            async fn get_prompt(&self, _: &str) -> Result<String> {
                Ok(String::new())
            }
        }

        #[async_trait::async_trait]
        impl KbStore for DistinctReadStore {
            async fn sanitised_text(&self, _: &DocumentId) -> Result<Option<String>> {
                Ok(None)
            }

            async fn search(
                &self,
                _: &MatterId,
                _: &str,
                _: u32,
            ) -> Result<Vec<pacgate_core::KbChunk>> {
                Ok(Vec::new())
            }
        }

        struct RecordingSink {
            events: std::sync::Mutex<Vec<AgentEventEnvelope>>,
        }

        #[async_trait::async_trait]
        impl AgentEventSink for RecordingSink {
            async fn append(&self, event: AgentEventEnvelope) -> Result<()> {
                self.events.lock().unwrap().push(event);
                Ok(())
            }
        }

        struct ActiveRun;

        #[async_trait::async_trait]
        impl RunCancellation for ActiveRun {
            async fn stop_requested(&self) -> Result<bool> {
                Ok(false)
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind digest model server");
        let port = listener.local_addr().unwrap().port();
        let first_document =
            DocumentId(uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap());
        let second_document =
            DocumentId(uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap());
        std::thread::spawn(move || {
            for request_index in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept digest model request");
                let mut request = [0u8; 65536];
                let _ = stream.read(&mut request);
                let body = if request_index == 0 {
                    serde_json::json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": null,
                                "tool_calls": [
                                    {
                                        "id": "digest-call-1",
                                        "type": "function",
                                        "function": {
                                            "name": "read_document",
                                            "arguments": serde_json::json!({
                                                "document_id": first_document,
                                                "version": 1
                                            }).to_string()
                                        }
                                    },
                                    {
                                        "id": "digest-call-2",
                                        "type": "function",
                                        "function": {
                                            "name": "read_document",
                                            "arguments": serde_json::json!({
                                                "document_id": second_document,
                                                "version": 1
                                            }).to_string()
                                        }
                                    }
                                ]
                            }
                        }]
                    })
                    .to_string()
                } else {
                    serde_json::json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": "The distinct document results were compared."
                            }
                        }]
                    })
                    .to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream
                    .write_all(response.as_bytes())
                    .expect("write digest model response");
                stream.flush().expect("flush digest model response");
            }
        });

        let matter_id =
            MatterId(uuid::Uuid::parse_str("33333333-3333-3333-3333-333333333333").unwrap());
        let store = Arc::new(DistinctReadStore {
            matter_id: matter_id.clone(),
        });
        let dispatcher = Arc::new(ToolDispatcher::new(store.clone(), store.clone(), store));
        let router = Arc::new(test_router(&format!("http://127.0.0.1:{port}")));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher,
            tier: LlmTier::Main,
            max_rounds: 3,
        };
        let context = AgentRunContext {
            run_id: uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap(),
            matter_id,
        };
        let sink = RecordingSink {
            events: std::sync::Mutex::new(Vec::new()),
        };

        agent
            .run_with_router_and_control(
                &router,
                Vec::new(),
                "compare the two documents",
                None,
                &context,
                &sink,
                &ActiveRun,
            )
            .await
            .expect("complete distinct-result digest run");

        let events = sink.events.lock().unwrap();
        let digests = events
            .iter()
            .filter(|event| matches!(event.kind, AgentEventKind::ToolEnd { .. }))
            .map(|event| {
                event
                    .result_digest
                    .clone()
                    .expect("ToolEnd must carry a result digest")
            })
            .collect::<Vec<_>>();
        assert_eq!(digests.len(), 2);
        assert_ne!(
            digests[0], digests[1],
            "successful results with distinct content must not share a digest"
        );
    }

    #[test]
    fn system_prompt_includes_matter_context() {
        let matter_id =
            MatterId(uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap());

        let prompt = build_system_prompt(None, Some(&matter_id));

        assert!(prompt.contains("CURRENT MATTER CONTEXT"));
        assert!(prompt.contains(&matter_id.as_str()));
    }

    // ── The max_rounds defect ────────────────────────────────────────────────
    //
    // The regression this pins is NOT "the loop stops at the cap" - stopping is
    // the cap's job. It is that hitting the cap used to return
    // `Err(LlmError("agent loop exceeded max_rounds=10"))`, which threw away a turn
    // whose tools had already run and whose side effects were committed. Measured
    // 2026-10-13: 1 run in 3 answered
    //   {"error":{"code":"internal_error","message":"LLM error: agent loop
    //   exceeded max_rounds=10"}}
    // while the log for the same request said `has_output=true`, and the requested
    // .docx was already on disk. See deploy/defects/DEFECT-agent-loop-max-rounds.md.
    //
    // The test drives a REAL AgentLoop against a REAL local HTTP server that always
    // asks for one more tool call, so it exercises the actual loop, the actual
    // OpenAI-compatible parse, and the actual cap. A unit test over a hand-built
    // struct would have passed while the product still returned 500.

    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    /// Accept exactly one connection and answer with a tool call, forever.
    /// Returns (base_url, request_counter).
    fn spawn_tool_calling_server() -> (String, Arc<AtomicUsize>) {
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
                // Read the request headers + body so reqwest is not left hanging.
                let mut buf = vec![0u8; 65536];
                let _ = stream.read(&mut buf);

                counter.fetch_add(1, Ordering::SeqCst);

                // A well-formed OpenAI-compatible reply whose ONLY content is a
                // tool call. The model never produces a closing message, which is
                // exactly the state that used to be reported as an error.
                //
                // The arguments are made DISTINCT per request on purpose. The loop
                // now detects a repeated identical tool call and stops early, so a
                // mock that answered identically every time would exercise that path
                // instead of the round cap this test is about - and would silently
                // start asserting a different thing.
                let n = counter_inner.load(Ordering::SeqCst);
                let body = format!(
                    r#"{{"choices":[{{"message":{{"role":"assistant","content":null,"tool_calls":[{{"id":"call_{n}","type":"function","function":{{"name":"list_documents","arguments":"{{\"matter_id\":\"bfb3f4fd-7ee6-4c7e-9ea2-11a4b0c1d1aa\",\"nonce\":{n}}}"}}}}]}}}}]}}"#
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        (format!("http://127.0.0.1:{port}"), hits)
    }

    pub(crate) fn test_router(base_url: &str) -> LlmRouter {
        use pacgate_core::{LlmProvider, LlmTier, ModelConfig};
        let cfg = |tier| ModelConfig {
            tier,
            provider: LlmProvider::Ollama {
                base_url: base_url.to_string(),
            },
            model_name: "mock".to_string(),
            max_tokens: 128,
            temperature: 0.1,
        };
        LlmRouter::new(
            vec![cfg(LlmTier::Main), cfg(LlmTier::Mid), cfg(LlmTier::Low)],
            std::collections::HashMap::new(),
        )
    }

    #[tokio::test]
    async fn append_failure_stops_before_tool_dispatch() {
        struct RejectToolStartSink {
            batches: std::sync::Mutex<Vec<Vec<&'static str>>>,
        }

        #[async_trait::async_trait]
        impl AgentEventSink for RejectToolStartSink {
            async fn append(&self, event: AgentEventEnvelope) -> Result<()> {
                if matches!(event.kind, AgentEventKind::ToolStart) {
                    return Err(PacgateError::StorageError(
                        "durable TOOL_CALL_START append failed".into(),
                    ));
                }
                Ok(())
            }

            async fn append_many(&self, events: Vec<AgentEventEnvelope>) -> Result<()> {
                let labels = events
                    .iter()
                    .map(|event| match event.kind {
                        AgentEventKind::ToolStart => "tool_start",
                        AgentEventKind::ToolArgs { .. } => "tool_args",
                        _ => "other",
                    })
                    .collect();
                self.batches.lock().unwrap().push(labels);
                Err(PacgateError::StorageError(
                    "durable TOOL_CALL_START batch append failed".into(),
                ))
            }
        }

        struct ActiveRun;

        #[async_trait::async_trait]
        impl RunCancellation for ActiveRun {
            async fn stop_requested(&self) -> Result<bool> {
                Ok(false)
            }
        }

        let matter_id =
            MatterId(uuid::Uuid::parse_str("bfb3f4fd-7ee6-4c7e-9ea2-11a4b0c1d1aa").unwrap());
        let (dispatcher, dispatches, _) = scope_tracking_dispatcher(matter_id.clone());
        let (base, _hits) = spawn_tool_calling_server();
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: Arc::new(dispatcher),
            tier: LlmTier::Main,
            max_rounds: 3,
        };
        let context = AgentRunContext {
            run_id: uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap(),
            matter_id,
        };
        let sink = RejectToolStartSink {
            batches: std::sync::Mutex::new(Vec::new()),
        };

        let result = agent
            .run_with_router_and_control(
                &router,
                Vec::new(),
                "list the matter documents",
                None,
                &context,
                &sink,
                &ActiveRun,
            )
            .await;

        assert!(result.is_err(), "the durable append error must propagate");
        assert_eq!(
            dispatches.load(Ordering::SeqCst),
            0,
            "tool dispatch must not occur after TOOL_CALL_START persistence fails"
        );
        assert_eq!(
            *sink.batches.lock().unwrap(),
            vec![vec!["tool_start", "tool_args"]],
            "controlled dispatch must append START and ARGS in one ordered batch"
        );
    }

    pub(crate) fn dispatcher() -> Arc<ToolDispatcher> {
        // The loop must actually dispatch, because the whole point is that the
        // tools RAN. A dispatcher that refused would test a different path.
        //
        // The stores are deliberately trivial, UNREACHABLE doubles: every call
        // returns an error, so if a test ever depends on real document behaviour
        // it fails loudly rather than silently passing against a fake. The tool
        // call itself is a `list_documents`, and the assertion is on the loop's
        // bookkeeping (`tool_calls_made`), which is recorded BEFORE the tool runs.
        struct NoStore;
        #[async_trait::async_trait]
        impl pacgate_core::DocumentStore for NoStore {
            async fn read(&self, _: &DocumentId) -> Result<String> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }
            async fn read_version(&self, _: &DocumentId, _: u32) -> Result<String> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }
            async fn list_for_matter(&self, _: &MatterId) -> Result<Vec<pacgate_core::Document>> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }
            async fn find_in(
                &self,
                _: &DocumentId,
                _: &str,
            ) -> Result<Vec<pacgate_core::FindResult>> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }
            async fn create_from_structure(
                &self,
                _: &MatterId,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<pacgate_core::Document> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }
            async fn apply_edit(
                &self,
                _: &DocumentId,
                _: &str,
                _: &str,
                _: Option<&str>,
                _: Option<&str>,
            ) -> Result<pacgate_core::Document> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }
            async fn replicate(
                &self,
                _: &DocumentId,
                _: u32,
            ) -> Result<Vec<pacgate_core::Document>> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }
        }
        #[async_trait::async_trait]
        impl pacgate_core::WorkflowStore for NoStore {
            async fn get_prompt(&self, _: &str) -> Result<String> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }
        }
        #[async_trait::async_trait]
        impl pacgate_core::KbStore for NoStore {
            async fn sanitised_text(&self, _: &pacgate_core::DocumentId) -> Result<Option<String>> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }

            async fn search(
                &self,
                _: &MatterId,
                _: &str,
                _: u32,
            ) -> Result<Vec<pacgate_core::KbChunk>> {
                Err(PacgateError::StorageError(
                    "test double: unreachable by design".into(),
                ))
            }
        }
        Arc::new(ToolDispatcher::new(
            Arc::new(NoStore),
            Arc::new(NoStore),
            Arc::new(NoStore),
        ))
    }

    /// Tools that SUCCEED. Needed by the loop-detector tests: their dispatcher used
    /// to fail by design ("unreachable double"), but tool errors are now meaningful
    /// to the loop - three failing rounds legitimately end the turn - so a failing
    /// double would test the error path instead of the signature detector.
    pub(crate) fn succeeding_dispatcher() -> Arc<ToolDispatcher> {
        struct EmptyStore;
        #[async_trait::async_trait]
        impl pacgate_core::DocumentStore for EmptyStore {
            async fn read(&self, _: &DocumentId) -> Result<String> {
                Ok(String::new())
            }
            async fn read_version(&self, _: &DocumentId, _: u32) -> Result<String> {
                Ok(String::new())
            }
            async fn list_for_matter(&self, _: &MatterId) -> Result<Vec<pacgate_core::Document>> {
                Ok(Vec::new())
            }
            async fn find_in(
                &self,
                _: &DocumentId,
                _: &str,
            ) -> Result<Vec<pacgate_core::FindResult>> {
                Ok(Vec::new())
            }
            async fn create_from_structure(
                &self,
                _: &MatterId,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<pacgate_core::Document> {
                Err(PacgateError::StorageError("test double".into()))
            }
            async fn apply_edit(
                &self,
                _: &DocumentId,
                _: &str,
                _: &str,
                _: Option<&str>,
                _: Option<&str>,
            ) -> Result<pacgate_core::Document> {
                Err(PacgateError::StorageError("test double".into()))
            }
            async fn replicate(
                &self,
                _: &DocumentId,
                _: u32,
            ) -> Result<Vec<pacgate_core::Document>> {
                Ok(Vec::new())
            }
        }
        #[async_trait::async_trait]
        impl pacgate_core::WorkflowStore for EmptyStore {
            async fn get_prompt(&self, _: &str) -> Result<String> {
                Ok(String::new())
            }
        }
        #[async_trait::async_trait]
        impl pacgate_core::KbStore for EmptyStore {
            async fn sanitised_text(&self, _: &DocumentId) -> Result<Option<String>> {
                Ok(Some(String::new()))
            }
            async fn search(
                &self,
                _: &MatterId,
                _: &str,
                _: u32,
            ) -> Result<Vec<pacgate_core::KbChunk>> {
                Ok(Vec::new())
            }
        }
        Arc::new(ToolDispatcher::new(
            Arc::new(EmptyStore),
            Arc::new(EmptyStore),
            Arc::new(EmptyStore),
        ))
    }

    /// Every tool call fails, which is what a `pending` document produces.
    const REFUSAL: &str = "validation error: this document has no sanitised text available; \
                           it is either still pending or its format cannot be rebuilt from \
                           chunks. Refusing to return the unredacted original.";
    fn failing_dispatcher() -> Arc<ToolDispatcher> {
        struct AlwayFails;
        #[async_trait::async_trait]
        impl pacgate_core::DocumentStore for AlwayFails {
            async fn read(&self, _: &DocumentId) -> Result<String> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
            async fn read_version(&self, _: &DocumentId, _: u32) -> Result<String> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
            async fn list_for_matter(&self, _: &MatterId) -> Result<Vec<pacgate_core::Document>> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
            async fn find_in(
                &self,
                _: &DocumentId,
                _: &str,
            ) -> Result<Vec<pacgate_core::FindResult>> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
            async fn create_from_structure(
                &self,
                _: &MatterId,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<pacgate_core::Document> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
            async fn apply_edit(
                &self,
                _: &DocumentId,
                _: &str,
                _: &str,
                _: Option<&str>,
                _: Option<&str>,
            ) -> Result<pacgate_core::Document> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
            async fn replicate(
                &self,
                _: &DocumentId,
                _: u32,
            ) -> Result<Vec<pacgate_core::Document>> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
        }
        #[async_trait::async_trait]
        impl pacgate_core::WorkflowStore for AlwayFails {
            async fn get_prompt(&self, _: &str) -> Result<String> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
        }
        #[async_trait::async_trait]
        impl pacgate_core::KbStore for AlwayFails {
            async fn sanitised_text(&self, _: &DocumentId) -> Result<Option<String>> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
            async fn search(
                &self,
                _: &MatterId,
                _: &str,
                _: u32,
            ) -> Result<Vec<pacgate_core::KbChunk>> {
                Err(PacgateError::StorageError(REFUSAL.into()))
            }
        }
        Arc::new(ToolDispatcher::new(
            Arc::new(AlwayFails),
            Arc::new(AlwayFails),
            Arc::new(AlwayFails),
        ))
    }

    /// The user-visible defect: a turn that uses tools must report progress WHILE it
    /// runs. Measured 2026-11-03, `chat_stream_handler` emitted every SSE frame only
    /// after the whole loop finished, so an 8-tool turn sent zero bytes for minutes.
    /// This asserts the ordering property directly: the first event arrives before
    /// the turn completes, and the round/tool boundaries are all reported.
    #[tokio::test]
    async fn progress_is_reported_at_every_boundary_during_the_turn() {
        let (base, _hits) = spawn_tool_calling_server();
        let router = Arc::new(test_router(&base));

        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 3,
        };

        let seen: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let emit = |event: AgentEvent| {
            let label = match &event {
                AgentEvent::ToolStart { name } => format!("start:{name}"),
                AgentEvent::ToolEnd { name, .. } => format!("end:{name}"),
                AgentEvent::RoundStart { round } => format!("round:{round}"),
                AgentEvent::Final { .. } => "final".into(),
            };
            seen.lock().unwrap().push(label);
        };

        let _ = agent
            .run_with_router_and_progress(&router, vec![], "do the thing", None, None, Some(&emit))
            .await;

        let log = seen.lock().unwrap().clone();
        assert!(
            !log.is_empty(),
            "a turn that ran tools reported NO progress at all - this is exactly the \
             indefinite-spinner defect the user reported"
        );
        assert_eq!(
            log.first().map(|s| s.as_str()),
            Some("round:0"),
            "the first round must be announced before any tool runs, else the client has \
             nothing to show during the first (slowest) model call: {log:?}"
        );
        // Every tool start must be matched by its end, so the UI can clear its spinner.
        let starts = log.iter().filter(|s| s.starts_with("start:")).count();
        let ends = log.iter().filter(|s| s.starts_with("end:")).count();
        assert!(starts > 0, "the test server returns tool calls: {log:?}");
        assert_eq!(
            starts, ends,
            "an unbalanced tool event leaves the UI spinning: {log:?}"
        );
    }

    /// Measured 2026-11-03, the user's own question. Reading a `pending` document is
    /// refused by design, the model retried the refusal until `max_rounds`, and the
    /// turn closed with `content: Some("")` - a completed turn containing nothing.
    ///
    /// Three invariants, all of them user-visible:
    ///   1. consecutive failing rounds must NOT consume the whole budget;
    ///   2. the turn must still carry a message;
    ///   3. that message must not be empty.
    #[tokio::test]
    async fn a_turn_of_failing_tools_ends_with_a_message_not_an_empty_answer() {
        let (base, _hits) = spawn_tool_calling_server();
        let router = Arc::new(test_router(&base));

        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: failing_dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 10,
        };

        let turn = agent
            .run_with_router(&router, vec![], "read the pending documents", None, None)
            .await
            .expect("a refused tool call is not a request-level error");

        let text = turn.content.unwrap_or_default();
        assert!(
            !text.trim().is_empty(),
            "the turn completed with an empty answer - this is the exact defect the \
             user reported after watching the steps count up with no response"
        );
        assert!(
            text.contains("sanitis") || text.contains("did not produce a final answer"),
            "the answer must explain itself instead of being blank: {text:?}"
        );
    }

    #[tokio::test]
    async fn hitting_max_rounds_returns_the_turn_instead_of_discarding_it() {
        let (base, _hits) = spawn_tool_calling_server();
        let router = Arc::new(test_router(&base));

        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: dispatcher(),
            tier: LlmTier::Main,
            // Small so the test is fast; the behaviour under test is the same at 10.
            max_rounds: 3,
        };

        let result = agent
            .run_with_router(&router, vec![], "do the thing", None, None)
            .await;

        let turn = result.expect(
            "hitting the round cap must NOT be an error - the turn's tools already ran \
             and its side effects are committed; discarding them is the reported defect",
        );
        assert!(
            turn.max_rounds_reached,
            "the caller must be able to tell the cap was hit"
        );
        assert_eq!(
            turn.tool_calls_made.len(),
            3,
            "every dispatched tool call must still be reported"
        );
        assert!(
            turn.tool_calls_made.iter().all(|t| t == "list_documents"),
            "the tool log must name the tools that actually ran"
        );
    }

    #[tokio::test]
    async fn a_per_call_round_ceiling_does_not_change_the_loops_own_limit() {
        // `max_rounds` is one field on a loop the API builds ONCE and shares between
        // chat and workflow execution, so raising it for a workflow step raised the
        // ceiling for chat. The fix is a per-call ceiling; this pins that it is
        // genuinely per call and leaves the shared field untouched.
        //
        // The mock's tool calls all fail (the dispatcher is an unreachable double by
        // design), so the loop ALSO breaks after 3 consecutive failed rounds. The
        // override here is 2 - BELOW that threshold - so a stop at 2 can only be the
        // cap. An override of 5 would prove nothing: 3 error rounds would stop the
        // loop first and the assertion would pass on a loop that ignored the
        // override entirely.
        let (base, _hits) = spawn_tool_calling_server();
        let router = Arc::new(test_router(&base));

        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 10,
        };

        let turn = agent
            .run_with_router_and_max_rounds(&router, vec![], "do the thing", None, None, 2)
            .await
            .expect("a capped turn is still a turn, not an error");

        assert!(
            turn.max_rounds_reached,
            "the per-call ceiling must actually bound the loop"
        );
        assert_eq!(
            turn.tool_calls_made.len(),
            2,
            "the loop must stop at the ceiling passed for THIS call; the loop's own 10 \
             and the 3-failed-round break are both above it, so 2 isolates the override"
        );
        assert_eq!(
            agent.max_rounds, 10,
            "the shared field must be untouched - mutating it would raise chat's limit too"
        );
    }

    // ── Runaway regeneration detection ────────────────────────────────────────
    //
    // The round cap fix (above) turned a 500 into a delivered turn, but measurement
    // then showed the model looping: NINE `generate_docx` calls in one turn, each of
    // which really writes another document, until the cap stopped it with no closing
    // message. 5 of 8 runs returned HTTP 200 with `content: null`.
    //
    // These two tests pin the two halves of the answer: a repeated identical call
    // stops the loop, and a distinct call does not - so the detector cannot be
    // satisfied by something that just counts rounds.
    fn spawn_server_bodies(bodies: Vec<String>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut served = 0usize;
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let mut buf = vec![0u8; 65536];
                let _ = stream.read(&mut buf);
                // Past the last scripted reply, keep answering with the last one.
                let body = bodies
                    .get(served)
                    .or_else(|| bodies.last())
                    .cloned()
                    .unwrap_or_else(|| {
                        r#"{"choices":[{"message":{"role":"assistant","content":"done"}}]}"#
                            .to_string()
                    });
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
        format!("http://127.0.0.1:{port}")
    }

    fn tool_call_body(nonce: &str) -> String {
        format!(
            r#"{{"choices":[{{"message":{{"role":"assistant","content":null,"tool_calls":[{{"id":"c","type":"function","function":{{"name":"list_documents","arguments":"{{\"matter_id\":\"bfb3f4fd-7ee6-4c7e-9ea2-11a4b0c1d1aa\",\"nonce\":\"{nonce}\"}}"}}}}]}}}}]}}"#
        )
    }

    #[tokio::test]
    async fn a_repeated_identical_tool_call_stops_the_loop_instead_of_burning_the_cap() {
        // The model asks for the SAME call every round. The loop must stop well
        // before max_rounds, and must still return the turn.
        let base = spawn_server_bodies(vec![tool_call_body("same"), tool_call_body("same")]);
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 50,
        };

        let turn = agent
            .run_with_router(&router, vec![], "loop please", None, None)
            .await
            .expect("a looping model must not become an error");

        assert!(
            turn.max_rounds_reached,
            "the caller must know the loop was cut short"
        );
        assert!(
            turn.tool_calls_made.len() < 5,
            "identical calls must stop the loop early, not consume the whole cap; made {} calls",
            turn.tool_calls_made.len()
        );
    }

    #[tokio::test]
    async fn distinct_tool_calls_are_not_mistaken_for_a_loop() {
        // A model making genuine progress must NOT be cut off. If this fails, the
        // detector is counting rounds rather than detecting repetition.
        let base = spawn_server_bodies(vec![
            tool_call_body("a"),
            tool_call_body("b"),
            tool_call_body("c"),
            r#"{"choices":[{"message":{"role":"assistant","content":"finished"}}]}"#.to_string(),
        ]);
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 50,
        };

        let turn = agent
            .run_with_router(&router, vec![], "make progress", None, None)
            .await
            .expect("a progressing model must succeed");

        assert!(!turn.max_rounds_reached, "distinct calls are not a loop");
        assert_eq!(turn.content.as_deref(), Some("finished"));
        assert_eq!(
            turn.tool_calls_made.len(),
            3,
            "all three calls should have run"
        );
    }

    #[tokio::test]
    async fn a_normal_turn_reports_that_the_cap_was_not_hit() {
        // The converse must hold, or the flag is useless: a run that closes
        // normally has to say so, otherwise every caller would have to assume the
        // worst and the flag would carry no information.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let mut buf = vec![0u8; 65536];
                let _ = stream.read(&mut buf);
                let body = r#"{"choices":[{"message":{"role":"assistant","content":"PONG"}}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let base = format!("http://127.0.0.1:{port}");
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 3,
        };

        let turn = agent
            .run_with_router(&router, vec![], "say PONG", None, None)
            .await
            .expect("a normal turn must succeed");

        assert!(!turn.max_rounds_reached, "the cap was not hit");
        assert_eq!(turn.content.as_deref(), Some("PONG"));
        assert!(turn.tool_calls_made.is_empty());
    }

    // ── The round cap must be configurable and must not sit below the skill ──
    //
    // The defect these tests pin: `DEFAULT_MAX_TOOL_ROUNDS` was 10 while
    // `deliverable-docx/SKILL.md` tells the model to spend ~15-25 tool calls on a
    // branded DOCX and to give up past 40. A step that followed the guidance was
    // cut off mid-build, `max_rounds_reached` fired, and the closing summary never
    // ran. The default is a product decision, so it gets a test rather than a
    // comment.

    use std::sync::Mutex;

    /// Tests in one crate share the process environment. Every test that touches
    /// `PACGATE_AGENT_MAX_ROUNDS` holds this lock; without it they interleave and
    /// see each other's values.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Sets the env var for the duration of a test and restores the previous value
    /// on drop, including when an assertion panics, so one failure cannot leak a
    /// value into the rest of the run.
    ///
    /// Bind it to a named variable (`let _guard = ...`): `let _ = ...` drops it
    /// immediately and the restore happens before the test body runs.
    struct EnvGuard(Option<String>);

    impl EnvGuard {
        fn set(value: Option<&str>) -> Self {
            let previous = std::env::var("PACGATE_AGENT_MAX_ROUNDS").ok();
            match value {
                Some(v) => std::env::set_var("PACGATE_AGENT_MAX_ROUNDS", v),
                None => std::env::remove_var("PACGATE_AGENT_MAX_ROUNDS"),
            }
            Self(previous)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(previous) => std::env::set_var("PACGATE_AGENT_MAX_ROUNDS", previous),
                None => std::env::remove_var("PACGATE_AGENT_MAX_ROUNDS"),
            }
        }
    }

    /// A poisoned lock must not turn one flaky failure into four.
    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    #[allow(clippy::assertions_on_constants)] // The whole point is that the constant is checkable.
    fn the_default_round_cap_matches_what_the_skill_asks_for() {
        // 25 is the TOP of the range the skill states for a branded DOCX build
        // ("aim for ~15-25 tool calls"), so a default under it cannot complete a
        // step that follows the guidance. 40 is the point the skill says to give
        // up and report instead of building further.
        assert!(
            DEFAULT_MAX_TOOL_ROUNDS >= 25,
            "the default must reach the top of the skill's stated range, was {DEFAULT_MAX_TOOL_ROUNDS}"
        );
        assert_eq!(DEFAULT_MAX_TOOL_ROUNDS, 40);
    }

    #[test]
    fn a_junk_round_cap_falls_back_to_the_default() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(Some("banana"));

        assert_eq!(max_rounds_from_env(), DEFAULT_MAX_TOOL_ROUNDS);
    }

    #[test]
    fn zero_falls_back_to_the_default() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(Some("0"));

        // 0 is a valid u32 but not a usable cap: the loop would never run a round.
        assert_eq!(max_rounds_from_env(), DEFAULT_MAX_TOOL_ROUNDS);
    }

    #[test]
    fn a_valid_round_cap_is_honoured() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(Some("80"));

        assert_eq!(max_rounds_from_env(), 80);
    }

    // ── Restricted tool offering and unoffered-tool refusal ─────────────────
    //
    // Ported from fork PR #11. `step.tool` was enforced only by a sentence in the
    // user message; measured 2026-12-08, the model called the substitute tools and
    // answered in prose on 3 of 6 runs. Offering exactly the declared tool makes
    // "call something else" unavailable, and a call outside the offered set is
    // refused without being recorded as used.

    /// Answer every request with prose and record the request body.
    pub(crate) fn spawn_capturing_server() -> (String, Arc<std::sync::Mutex<String>>) {
        use std::sync::Mutex;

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

    /// Answer the first request with prose and no tool call, then answer with a
    /// tool call named `tool`. Returns (base_url, request_counter).
    pub(crate) fn spawn_prose_then_tool_server(tool: &'static str) -> (String, Arc<AtomicUsize>) {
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
                let body = if n == 0 {
                    r#"{"choices":[{"message":{"role":"assistant","content":"Here is the project overview table you asked for."}}]}"#.to_string()
                } else {
                    format!(
                        r#"{{"choices":[{{"message":{{"role":"assistant","content":null,"tool_calls":[{{"id":"call_{n}","type":"function","function":{{"name":"{tool}","arguments":"{{\"matter_id\":\"bfb3f4fd-7ee6-4c7e-9ea2-11a4b0c1d1aa\",\"filename\":\"项目概况表\",\"structure\":{{}},\"nonce\":{n}}}"}}}}]}}}}]}}"#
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

    #[tokio::test]
    async fn the_offered_tool_list_is_restricted_to_the_declared_tool() {
        let (base, seen) = spawn_capturing_server();
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 2,
        };

        let _ = agent
            .run_with_router_and_max_rounds_restricted(
                &router,
                vec![],
                "generate the overview",
                None,
                None,
                2,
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

    #[tokio::test]
    async fn a_tool_that_was_not_offered_is_refused_not_dispatched() {
        // The mock answers with `list_documents`, which is NOT offered when the
        // turn is restricted to `generate_docx`.
        let (base, _hits) = spawn_tool_calling_server();
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 2,
        };

        let result = agent
            .run_with_router_and_max_rounds_restricted(
                &router,
                vec![],
                "generate the overview",
                None,
                None,
                2,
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
    async fn successful_calls_carry_their_arguments_and_failed_calls_do_not() {
        // Plan 042: the workflow executor needs the resolved ARGUMENTS, and only a
        // call that succeeded actually resolved anything. `spawn_tool_calling_server`
        // always asks for `list_documents`, which SUCCEEDS against
        // `succeeding_dispatcher` and FAILS against the all-error `dispatcher`, so
        // the two dispatchers give both arms of the rule.
        let (base, _hits) = spawn_tool_calling_server();
        let router = Arc::new(test_router(&base));
        let ok_agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 2,
        };
        let turn = ok_agent
            .run_with_router(&router, vec![], "list the documents", None, None)
            .await
            .expect("turn completes");
        let resolved = turn
            .tool_calls_resolved
            .iter()
            .find(|(name, _)| name == "list_documents")
            .map(|(_, args)| args.clone())
            .expect("the successful list_documents call must carry its arguments");
        assert_eq!(
            resolved.get("matter_id").and_then(|v| v.as_str()),
            Some("bfb3f4fd-7ee6-4c7e-9ea2-11a4b0c1d1aa")
        );

        // The same turn against a dispatcher that FAILS every tool: nothing was
        // resolved, so nothing may be carried to the next step.
        let bad_agent = AgentLoop {
            router: router.clone(),
            dispatcher: dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 2,
        };
        let failed_turn = bad_agent
            .run_with_router(&router, vec![], "list the documents", None, None)
            .await
            .expect("a failed tool is still a completed turn");
        assert!(
            failed_turn.tool_calls_resolved.is_empty(),
            "a failed call must not report resolved arguments; got {:?}",
            failed_turn.tool_calls_resolved
        );
    }

    // ── Bundled legal skills + IMA in the Rust legal-journey lane ────────────
    //
    // Before 2026-12-29 the in-process agent loop offered only document/KB tools:
    // the 百宸 skills and IMA existed in deer-flow's sandbox lane only, so a call
    // through /api/chat or /api/workflows/:id/execute could not see or reach them.

    fn bundled_skills_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../deploy/client-bundle/deer-flow-skills")
    }

    fn skills_and_ima_dispatcher(skills_dir: PathBuf, ima: ima::ImaConfig) -> ToolDispatcher {
        let (d, _, _) = scope_tracking_dispatcher(MatterId(uuid::Uuid::nil()));
        d.with_skills_dir(skills_dir).with_ima(ima)
    }

    #[tokio::test]
    async fn the_agent_can_list_and_open_the_bundled_legal_skills() {
        if !bundled_skills_dir().is_dir() {
            return;
        }
        let dispatcher = skills_and_ima_dispatcher(
            bundled_skills_dir(),
            ima::ImaConfig::new(std::env::temp_dir().join("pacgate-test-unused-ima")),
        );

        let listed = dispatcher
            .dispatch(&ToolCall {
                id: "c-list".into(),
                tool_name: "list_skills".into(),
                arguments: serde_json::json!({}),
            })
            .await;
        assert!(!listed.is_error, "list_skills failed: {}", listed.content);
        let names: Vec<&str> = listed.content["skills"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["name"].as_str())
            .collect();
        for expected in ["baichen-legal-docx", "pacgate-legal-quotation", "ima-skill"] {
            assert!(names.contains(&expected), "missing {expected}; got {names:?}");
        }

        let skill = dispatcher
            .dispatch(&ToolCall {
                id: "c-read".into(),
                tool_name: "read_skill".into(),
                arguments: serde_json::json!({ "name": "pacgate-legal-quotation" }),
            })
            .await;
        assert!(!skill.is_error, "read_skill failed: {}", skill.content);
        assert!(skill.content["skill_md"].as_str().unwrap().contains("pacgate-legal-quotation"));
        let files: Vec<&str> = skill.content["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f.as_str())
            .collect();
        assert!(files.iter().any(|f| *f == "assets/pacgate-logo.png"), "files: {files:?}");

        let guide = dispatcher
            .dispatch(&ToolCall {
                id: "c-file".into(),
                tool_name: "read_skill_file".into(),
                arguments: serde_json::json!({ "name": "ima-skill", "path": "knowledge-base/GUIDE.md" }),
            })
            .await;
        assert!(!guide.is_error, "read_skill_file failed: {}", guide.content);
        assert!(guide.content["content"].as_str().unwrap().contains("search_knowledge_base"));

        let bad = dispatcher
            .dispatch(&ToolCall {
                id: "c-bad".into(),
                tool_name: "read_skill".into(),
                arguments: serde_json::json!({ "name": "../etc" }),
            })
            .await;
        assert!(bad.is_error, "traversal must be refused: {}", bad.content);
    }

    #[tokio::test]
    async fn skills_and_ima_report_unconfigured_instead_of_pretending() {
        let (d, _, _) = scope_tracking_dispatcher(MatterId(uuid::Uuid::nil()));
        let skills = d
            .dispatch(&ToolCall {
                id: "c1".into(),
                tool_name: "list_skills".into(),
                arguments: serde_json::json!({}),
            })
            .await;
        assert!(skills.is_error);
        assert!(skills.content.to_string().contains("PACGATE_SKILLS_DIR"));

        let ima = d
            .dispatch(&ToolCall {
                id: "c2".into(),
                tool_name: "ima_api".into(),
                arguments: serde_json::json!({ "api_path": "openapi/wiki/v1/search_knowledge_base" }),
            })
            .await;
        assert!(ima.is_error);
        assert!(ima.content.to_string().contains("IMA is not configured"));
    }

    #[tokio::test]
    async fn ima_api_reports_missing_credentials_and_non_zero_codes_as_tool_errors() {
        let cred_dir = std::env::temp_dir().join(format!("pacgate-ima-nocred-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&cred_dir).unwrap();
        for k in ["IMA_CLIENT_ID", "IMA_OPENAPI_CLIENTID", "IMA_API_KEY", "IMA_OPENAPI_APIKEY"] {
            std::env::remove_var(k);
        }
        let dispatcher = skills_and_ima_dispatcher(
            bundled_skills_dir(),
            ima::ImaConfig::new(&cred_dir),
        );

        let missing_path = dispatcher
            .dispatch(&ToolCall {
                id: "c-nopath".into(),
                tool_name: "ima_api".into(),
                arguments: serde_json::json!({}),
            })
            .await;
        assert!(missing_path.is_error);
        assert!(
            missing_path.content.to_string().contains("缺少必需参数：apiPath。"),
            "missing apiPath must name the argument: {}",
            missing_path.content
        );

        let no_creds = dispatcher
            .dispatch(&ToolCall {
                id: "c-nocred".into(),
                tool_name: "ima_api".into(),
                arguments: serde_json::json!({
                    "api_path": "openapi/wiki/v1/search_knowledge_base",
                    "body": { "query": "", "cursor": "", "limit": 1 }
                }),
            })
            .await;
        assert!(no_creds.is_error);
        assert!(
            no_creds.content.to_string().contains("未找到 IMA 凭证"),
            "missing credentials must report the skill's remedy: {}",
            no_creds.content
        );
        std::fs::remove_dir_all(&cred_dir).ok();
    }

    #[tokio::test]
    async fn ima_api_succeeds_through_a_mock_endpoint_and_surfaces_business_errors() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let cred_dir = std::env::temp_dir().join(format!("pacgate-ima-ok-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&cred_dir).unwrap();
        std::fs::write(cred_dir.join("client_id"), "cid").unwrap();
        std::fs::write(cred_dir.join("api_key"), "key").unwrap();

        // Two replies: the first call succeeds (code 0), the second is IMA's
        // "missing parameter" business error (code -100, HTTP 200).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_inner = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = vec![0u8; 65536];
                let _ = stream.read(&mut buf);
                let n = hits_inner.fetch_add(1, Ordering::SeqCst);
                let body = if n == 0 {
                    r#"{"code":0,"msg":"ok","data":{"knowledge_base_list":[]}}"#
                } else {
                    r#"{"code":-100,"msg":"缺少必需参数：apiPath。"}"#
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

        let dispatcher = skills_and_ima_dispatcher(
            bundled_skills_dir(),
            ima::ImaConfig::new(&cred_dir).with_base_url(format!("http://127.0.0.1:{port}")),
        );

        let ok = dispatcher
            .dispatch(&ToolCall {
                id: "c-ok".into(),
                tool_name: "ima_api".into(),
                arguments: serde_json::json!({
                    "api_path": "openapi/wiki/v1/search_knowledge_base",
                    "body": { "query": "", "cursor": "", "limit": 1 }
                }),
            })
            .await;
        assert!(!ok.is_error, "IMA code 0 must be a successful tool result: {}", ok.content);
        assert_eq!(ok.content["code"], serde_json::json!(0));

        let biz = dispatcher
            .dispatch(&ToolCall {
                id: "c-biz".into(),
                tool_name: "ima_api".into(),
                arguments: serde_json::json!({ "api_path": "openapi/note/v1/list_note", "body": {} }),
            })
            .await;
        assert!(biz.is_error, "a non-zero IMA code must be a tool error: {}", biz.content);
        let text = biz.content.to_string();
        assert!(text.contains("-100"), "{text}");
        assert!(text.contains("缺少必需参数：apiPath。"), "{text}");

        let refused = dispatcher
            .dispatch(&ToolCall {
                id: "c-refused".into(),
                tool_name: "ima_api".into(),
                arguments: serde_json::json!({ "api_path": "openapi/check_skill_update", "body": {} }),
            })
            .await;
        assert!(refused.is_error, "non-allowlisted path must be refused: {}", refused.content);
        assert_eq!(hits.load(Ordering::SeqCst), 2, "refused paths must not reach the network");

        std::fs::remove_dir_all(&cred_dir).ok();
    }

    #[tokio::test]
    async fn ima_upload_to_kb_reads_a_bundled_asset_and_reports_unconfigured_or_refused_sources() {
        // Unconfigured IMA: a named error, like every other optional tool.
        let (base, _, _) = scope_tracking_dispatcher(MatterId(uuid::Uuid::nil()));
        let unconfigured = base
            .dispatch(&ToolCall {
                id: "u0".into(),
                tool_name: "ima_upload_to_kb".into(),
                arguments: serde_json::json!({
                    "skill": "pacgate-legal-quotation",
                    "path": "assets/pacgate-logo.png",
                    "knowledge_base_id": "kb_1"
                }),
            })
            .await;
        assert!(unconfigured.is_error);
        assert!(unconfigured.content.to_string().contains("IMA is not configured"), "{}", unconfigured.content);

        if !bundled_skills_dir().is_dir() {
            return;
        }

        // Source guard: only files inside a skill seed, never a matter document
        // or a traversal, and only preflight-valid images. These refusals all
        // happen BEFORE any network call, so a dead base URL is enough here.
        let dispatcher = skills_and_ima_dispatcher(
            bundled_skills_dir(),
            ima::ImaConfig::new(std::env::temp_dir().join("pacgate-test-unused-ima-upload"))
                .with_base_url("http://127.0.0.1:1"),
        );
        let traversal = dispatcher
            .dispatch(&ToolCall {
                id: "u1".into(),
                tool_name: "ima_upload_to_kb".into(),
                arguments: serde_json::json!({
                    "skill": "pacgate-legal-quotation",
                    "path": "../ima-skill/assets/x.png",
                    "knowledge_base_id": "kb_1"
                }),
            })
            .await;
        assert!(traversal.is_error, "traversal must be refused: {}", traversal.content);
        assert!(traversal.content.to_string().contains("invalid skill file path"), "{}", traversal.content);

        let not_an_image = dispatcher
            .dispatch(&ToolCall {
                id: "u2".into(),
                tool_name: "ima_upload_to_kb".into(),
                arguments: serde_json::json!({
                    "skill": "pacgate-legal-quotation",
                    "path": "references/core.md",
                    "knowledge_base_id": "kb_1"
                }),
            })
            .await;
        // A markdown reference is uploadable in principle (media_type 7), so it
        // reaches the network and fails there. What must NOT happen is a panic or
        // a false success.
        assert!(not_an_image.is_error, "unreachable IMA must be a tool error: {}", not_an_image.content);

        let missing_arg = dispatcher
            .dispatch(&ToolCall {
                id: "u3".into(),
                tool_name: "ima_upload_to_kb".into(),
                arguments: serde_json::json!({ "skill": "pacgate-legal-quotation", "path": "assets/pacgate-logo.png" }),
            })
            .await;
        assert!(missing_arg.is_error);
        assert!(missing_arg.content.to_string().contains("knowledge_base_id is required"), "{}", missing_arg.content);
    }

    #[tokio::test]
    async fn ima_upload_to_kb_performs_the_full_upload_gate_against_mock_ima_and_cos() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        if !bundled_skills_dir().is_dir() {
            return;
        }
        let cred_dir = std::env::temp_dir().join(format!("pacgate-ima-upload-dispatch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&cred_dir).unwrap();
        std::fs::write(cred_dir.join("client_id"), "cid-upload-dispatch").unwrap();
        std::fs::write(cred_dir.join("api_key"), "key-upload-dispatch").unwrap();

        fn read_req(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let header_end;
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    return (String::from_utf8_lossy(&buf).to_string(), Vec::new());
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            while buf.len() < header_end + len {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            (head, buf[header_end..buf.len().min(header_end + len)].to_vec())
        }

        // Mock IMA
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ima_port = listener.local_addr().unwrap().port();
        let ima_paths: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let paths_seen = ima_paths.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (head, _) = read_req(&mut stream);
                let path = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").trim_start_matches('/').to_string();
                let reply = match path.as_str() {
                    "openapi/wiki/v1/check_repeated_names" => r#"{"code":0,"msg":"success","data":{"results":[{"name":"pacgate-logo.png","is_repeated":false}]}}"#.to_string(),
                    "openapi/wiki/v1/create_media" => r#"{"code":0,"msg":"success","data":{"media_id":"img_dispatch_1","cos_credential":{"token":"tmp-token","secret_id":"AKIDmock","secret_key":"mock-secret","start_time":"1000","expired_time":"2000","appid":"1","bucket_name":"b","region":"accelerate","custom_domain":"","cos_key":"5/p/logo.png"}}}"#.to_string(),
                    "openapi/wiki/v1/add_knowledge" => r#"{"code":0,"msg":"success","data":{"media_id":"img_dispatch_1"}}"#.to_string(),
                    _ => r#"{"code":-100,"msg":"unexpected"}"#.to_string(),
                };
                paths_seen.lock().unwrap().push(path);
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply);
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        // Mock COS
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let cos_port = listener.local_addr().unwrap().port();
        let cos_puts: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let puts_seen = cos_puts.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (_head, body) = read_req(&mut stream);
                puts_seen.lock().unwrap().push(body);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });

        let dispatcher = skills_and_ima_dispatcher(
            bundled_skills_dir(),
            ima::ImaConfig::new(&cred_dir)
                .with_base_url(format!("http://127.0.0.1:{ima_port}"))
                .with_cos_endpoint(format!("http://127.0.0.1:{cos_port}")),
        );
        let result = dispatcher
            .dispatch(&ToolCall {
                id: "u-ok".into(),
                tool_name: "ima_upload_to_kb".into(),
                arguments: serde_json::json!({
                    "skill": "pacgate-legal-quotation",
                    "path": "assets/pacgate-logo.png",
                    "knowledge_base_id": "kb_1"
                }),
            })
            .await;
        assert!(!result.is_error, "upload failed: {}", result.content);
        assert_eq!(result.content["added"], serde_json::json!(true));
        assert_eq!(result.content["title"], serde_json::json!("pacgate-logo.png"));
        assert_eq!(result.content["media_type"], serde_json::json!(9));
        assert_eq!(result.content["size"], serde_json::json!(7233));
        assert_eq!(*ima_paths.lock().unwrap(), vec![
            "openapi/wiki/v1/check_repeated_names".to_string(),
            "openapi/wiki/v1/create_media".to_string(),
            "openapi/wiki/v1/add_knowledge".to_string(),
        ]);
        let puts = cos_puts.lock().unwrap();
        assert_eq!(puts.len(), 1);
        assert_eq!(puts[0].len(), 7233, "COS received the whole bundled logo");
        assert_eq!(&puts[0][..8], &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);

        std::fs::remove_dir_all(&cred_dir).ok();
    }

    #[tokio::test]
    async fn a_required_tool_that_is_not_in_the_catalogue_fails_loudly() {
        // A declared tool that does not exist is a workflow authoring error. Offering
        // an empty menu would make the model answer in prose and look like the old
        // silent-success defect all over again.
        let (base, seen) = spawn_capturing_server();
        let router = Arc::new(test_router(&base));
        let agent = AgentLoop {
            router: router.clone(),
            dispatcher: succeeding_dispatcher(),
            tier: LlmTier::Main,
            max_rounds: 2,
        };

        let err = agent
            .run_with_router_and_max_rounds_restricted(
                &router,
                vec![],
                "do the thing",
                None,
                None,
                2,
                Some("not_a_real_tool"),
            )
            .await
            .expect_err("a tool outside the catalogue must be a validation error, not a prose turn");
        assert!(
            err.to_string().contains("not_a_real_tool"),
            "the error must name the tool; got: {err}"
        );
        assert!(
            seen.lock().unwrap().is_empty(),
            "no request may be sent when the declared tool does not exist"
        );
    }
}
