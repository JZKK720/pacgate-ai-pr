use axum::{
    extract::{Multipart, Path, Query, State},
    http::{header, StatusCode},
    response::Response,
    Json,
};
use pacgate_core::{Document, DocumentFormat, DocumentId, MatterId, TenantId, UserId};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::{error::ApiError, state::AppState};

pub(crate) fn claims_to_ids(
    principal: &crate::principal::MatterPrincipal,
) -> Result<(TenantId, UserId), ApiError> {
    // Derived from the PRINCIPAL, not from a synthesized `Claims`. A service
    // token has no role and a mandatory matter list, so projecting it into the
    // human claims struct would be the escalation this split exists to prevent.
    Ok((principal.tenant()?, principal.actor()?))
}

fn row_to_document(row: &sqlx::postgres::PgRow) -> Document {
    Document {
        id: DocumentId(row.get::<uuid::Uuid, _>("id")),
        matter_id: pacgate_core::MatterId(row.get::<uuid::Uuid, _>("matter_id")),
        tenant_id: pacgate_core::TenantId(row.get::<uuid::Uuid, _>("tenant_id")),
        name: row.get("name"),
        format: pacgate_core::DocumentFormat::from_storage_key(&row.get::<String, _>("format")),
        version: row.get::<i32, _>("version") as u32,
        storage_path: row.get("storage_path"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
        owner_id: pacgate_core::UserId(row.get::<uuid::Uuid, _>("owner_id")),
    }
}

pub(crate) async fn fetch_document_for_tenant(
    state: &AppState,
    tenant_id: &TenantId,
    doc_id: &DocumentId,
) -> Result<Document, ApiError> {
    fetch_document_for_principal(state, None, tenant_id, doc_id).await
}

/// Fetch a document, enforcing the caller's matter scope when one is supplied.
///
/// THE CHOKEPOINT FOR SCOPE. Every document route already resolves through this
/// lookup, so enforcing here means a route added later inherits the check instead
/// of silently omitting it - the same argument that produced `egress`.
///
/// `None` is for internal callers (ingest, sanitize jobs, seed) that have already
/// resolved the tenant from a verified principal or from the job itself and never
/// had a service token to honour.
pub(crate) async fn fetch_document_for_principal(
    state: &AppState,
    principal: Option<&crate::principal::MatterPrincipal>,
    tenant_id: &TenantId,
    doc_id: &DocumentId,
) -> Result<Document, ApiError> {
    let row = sqlx::query(
        "SELECT id, matter_id, tenant_id, name, format, version, storage_path, owner_id, created_at, updated_at
         FROM documents WHERE id = $1 AND tenant_id = $2 LIMIT 1",
    )
    .bind(doc_id.0)
    .bind(tenant_id.0)
    .fetch_one(&state.db)
    .await
    .map_err(|e| match e {
        sqlx::Error::RowNotFound => ApiError::not_found("document not found"),
        other => ApiError::internal(other.to_string()),
    })?;

    let document = row_to_document(&row);

    if let Some(principal) = principal {
        principal.ensure_matter(&document.matter_id)?;
    }

    Ok(document)
}

// ─────────────────────────────────────────────────────────────────────────────
// Upload
// ─────────────────────────────────────────────────────────────────────────────

pub async fn upload_document(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    mut multipart: Multipart,
) -> Result<Json<Document>, ApiError> {
    let (tenant_id, user_id) = claims_to_ids(&principal)?;
    let mut matter_id: Option<MatterId> = None;
    let mut upload: Option<(String, Vec<u8>)> = None;

    while let Some(field) = multipart.next_field().await.map_err(|e| ApiError::bad_request(e.to_string()))? {
        let name = field.name().unwrap_or("").to_string();
        if name == "matter_id" {
            let value = field.text().await.map_err(|e| ApiError::bad_request(e.to_string()))?;
            matter_id = Some(
                value
                    .parse()
                    .map_err(|e| ApiError::bad_request(format!("invalid matter id: {e}")))?,
            );
            continue;
        }

        if name == "file" {
            let filename = field.file_name().unwrap_or("upload").to_string();
            let bytes = field.bytes().await.map_err(|e| ApiError::bad_request(e.to_string()))?;

            let max_bytes = state.config.max_upload_mb * 1024 * 1024;
            if bytes.len() as u64 > max_bytes {
                return Err(ApiError::bad_request(format!(
                    "file exceeds {} MB limit", state.config.max_upload_mb
                )));
            }

            upload = Some((filename, bytes.to_vec()));
        }
    }

    let matter_id = matter_id.ok_or_else(|| ApiError::bad_request("matter_id is required"))?;
    let (filename, bytes) = upload.ok_or_else(|| ApiError::bad_request("no file field in multipart upload"))?;

    // SCOPE BEFORE THE TENANT LOOKUP. The tenant check alone let a scoped worker
    // upload into any matter of its tenant - reads went through
    // `fetch_document_for_principal`, but this write path resolved the matter
    // directly, so the scope was never consulted. Checked first so a refused
    // upload has not even confirmed the matter exists.
    principal.ensure_matter(&matter_id)?;

    state
        .matter_store
        .get(&tenant_id, &matter_id)
        .await
        .map_err(|_| ApiError::not_found("matter not found"))?;

    let document = state
        .doc_store
        .upload_bytes(&matter_id, &filename, &bytes, &user_id)
        .await
        .map_err(ApiError::from)?;

    Ok(Json(document))
}

// ─────────────────────────────────────────────────────────────────────────────
// Get / list
// ─────────────────────────────────────────────────────────────────────────────

pub async fn get_document(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Path(id):     Path<String>,
) -> Result<Json<Document>, ApiError> {
    let (tenant_id, _) = claims_to_ids(&principal)?;
    let doc_id: DocumentId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid document id: {e}")))?;
    Ok(Json(fetch_document_for_principal(&state, Some(&principal), &tenant_id, &doc_id).await?))
}

pub async fn extract_document_handler(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Path(id): Path<String>,
) -> Result<Json<crate::extract::ExtractedDocument>, ApiError> {
    let (tenant_id, user_id) = claims_to_ids(&principal)?;
    let document_id: DocumentId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid document id: {e}")))?;

    // The document's matter scopes the call; fetch it to enforce the tenant
    // boundary before extracting.
    let doc = fetch_document_for_principal(&state, Some(&principal), &tenant_id, &document_id).await?;

    // THE EGRESS CHOKEPOINT. This handler used to check the tenant and nothing
    // else, so it returned the body text of a `pending` or `blocked` document -
    // content nobody had redacted and which `/download` refuses by design. The
    // decision now comes from `egress::assert_readable`, which also writes the
    // audit row for both outcomes.
    let admission = crate::egress::assert_readable(
        &state,
        &doc,
        &crate::egress::ReadContext {
            tenant_id: &tenant_id,
            user_id: &user_id,
            matter_id: &doc.matter_id,
            document_id: &document_id,
            purpose: crate::egress::ReadPurpose::Extract,
            role: principal.audit_role(),
        },
    )
    .await?;

    // The extraction lane still needs to RUN for a document that has never been
    // extracted - that is what /extract is for, and refusing to extract would
    // make sanitization impossible. What the admission decided is what gets
    // RETURNED. `extract_document` is `pub(crate)` and unreachable over HTTP, so
    // reading an unredacted body here does not disclose it.
    let extracted = crate::extract::extract_document(
        &state,
        &tenant_id,
        &doc.matter_id,
        &document_id,
    )
    .await?;

    Ok(Json(match admission.body {
        crate::egress::BodySource::RedactedChunks => redacted_extraction(&state, &tenant_id, &doc.matter_id, &document_id, extracted).await?,
        // `never` - the original is the artifact and this is the one state that
        // authorises it. Spans are included because, for this state, nothing was
        // ever promised to be redacted.
        crate::egress::BodySource::Original => extracted,
    }))
}

/// Serve the extraction view of a document whose body may only leave redacted.
///
/// ## The `spans` half of this is the 2026-11-09 finding
///
/// `document_spans.text` holds the ORIGINAL text as the extractor read it, and a
/// sanitize job never rewrites it - redaction produces `kb_chunks`, and
/// `document_spans` keeps the coordinates of text that was never replaced. So
/// returning the cached spans alongside redacted `text` would have handed back
/// the unredacted document in `spans[].text` while the `text` field looked
/// clean. Gating `text` alone would have been a partial fix that a reviewer
/// reasonably reads as a complete one.
///
/// Redacted text has no coordinates to report: the chunks carry offsets in a
/// different coordinate space than the OCR page boxes. So for a `sanitized`
/// document the spans are dropped rather than fabricated. That is a real
/// capability reduction, it is what the redaction actually permits, and it is
/// stated here rather than left for someone to discover.
async fn redacted_extraction(
    state: &AppState,
    tenant_id: &TenantId,
    matter_id: &MatterId,
    document_id: &DocumentId,
    extracted: crate::extract::ExtractedDocument,
) -> Result<crate::extract::ExtractedDocument, ApiError> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT content FROM kb_chunks \
         WHERE tenant_id = $1 AND matter_id = $2 AND document_id = $3 \
         AND sanitization_state = 'sanitized' \
         ORDER BY chunk_index",
    )
    .bind(tenant_id.0)
    .bind(matter_id.0)
    .bind(document_id.0)
    .fetch_all(&state.db)
    .await
    .map_err(|e| ApiError::internal(format!("redacted extraction lookup failed: {e}")))?;

    if rows.is_empty() {
        // The label says sanitized but there is no redacted rendering to serve.
        // Serving `extracted.text` here would be the 2026-11-03 download leak
        // re-committed in a different handler.
        return Err(ApiError::conflict(
            "document is labelled 'sanitized' but has no sanitized chunks to serve; \
             re-run the sanitize job"
                .to_string(),
        ));
    }

    Ok(crate::extract::ExtractedDocument {
        text: rows.join("\n"),
        // Page count is a property of the file, not of the text, so it survives
        // redaction unchanged.
        pages: extracted.pages,
        spans: Vec::new(),
        incomplete: extracted.incomplete,
    })
}

pub async fn delete_document(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Path(id):     Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (tenant_id, _) = claims_to_ids(&principal)?;
    let doc_id: DocumentId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid document id: {e}")))?;

    fetch_document_for_principal(&state, Some(&principal), &tenant_id, &doc_id).await?;

    state
        .doc_store
        .delete_document_family(&doc_id)
        .await
        .map_err(ApiError::from)?;

    Ok(Json(serde_json::json!({ "deleted": true, "id": id })))
}

pub async fn list_versions(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Path(id):     Path<String>,
) -> Result<Json<Vec<Document>>, ApiError> {
    let (tenant_id, _) = claims_to_ids(&principal)?;
    let doc_id: DocumentId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid document id: {e}")))?;

    fetch_document_for_principal(&state, Some(&principal), &tenant_id, &doc_id).await?;

    let documents = state
        .doc_store
        .list_versions_for_document(&doc_id)
        .await
        .map_err(ApiError::from)?;

    Ok(Json(documents))
}

#[derive(Debug, Deserialize)]
pub struct DownloadQuery {
    version: Option<u32>,
}

/// Which body the download endpoint may serve, decided without touching the DB.
///
/// Extracted so it can be tested at all: `documents.rs` had no test module, which is
/// why the 2026-11-03 download leak survived every gate. The decision is the whole
/// bug - before it, "sanitized" meant "allowed" and the bytes were passed through
/// unchanged.
#[derive(Debug, PartialEq)]
enum DownloadBody {
    /// The redacted rendering, rebuilt from `kb_chunks`.
    SanitisedText,
    /// The stored original, only for a document explicitly marked `never`.
    OriginalBinary,
    /// Refused: the label says sanitised but the artifact is binary, and a redacted
    /// binary cannot be rebuilt from text chunks. Serving the original here would be
    /// exactly the leak this fixes.
    RefusedBinary,
}

fn download_body_for(state: &str, format: &DocumentFormat) -> DownloadBody {
    let text_like = matches!(
        format,
        DocumentFormat::Txt | DocumentFormat::Markdown | DocumentFormat::Html
    );
    match (state, text_like) {
        ("sanitized", true) => DownloadBody::SanitisedText,
        ("sanitized", false) => DownloadBody::RefusedBinary,
        ("never", _) => DownloadBody::OriginalBinary,
        _ => DownloadBody::RefusedBinary,
    }
}

/// Render a redline between two stored documents as a tracked-change `.docx`.
///
/// WHY THIS LIVES HERE rather than in pacgate-mcp. The MCP tool can only produce
/// a TEXT redline, because building a Word one needs both original packages and
/// `assert_readable` refuses a sanitized document's package by design - no route
/// sets the `never` decision that would release it. Rather than weaken that gate,
/// the redline is built from the REDACTED text both documents are already allowed
/// to expose. The result is a plain document carrying `w:ins`/`w:del`: everything
/// in it was already readable, so this route cannot become a second exit.
///
/// BOTH documents pass through `assert_readable` first. A `pending` or `blocked`
/// document is refused before any text is read, which is what keeps this from
/// being the 2026-11-03 leak in a new shape.
///
/// Accepting every revision yields the other document's text; rejecting every
/// revision yields this one's.
async fn readable_document_text(
    state: &AppState,
    principal: &crate::principal::MatterPrincipal,
    tenant_id: &TenantId,
    user_id: &UserId,
    document_id: &DocumentId,
) -> Result<(Document, String), ApiError> {
    let doc = fetch_document_for_principal(state, Some(principal), tenant_id, document_id).await?;

    let admission = crate::egress::assert_readable(
        state,
        &doc,
        &crate::egress::ReadContext {
            tenant_id,
            user_id,
            matter_id: &doc.matter_id,
            document_id,
            // Download, not Extract: this is a whole-body read, and the gate is
            // deliberately state-identical across purposes so either would do -
            // naming the honest one keeps the audit row meaningful.
            purpose: crate::egress::ReadPurpose::Download,
            role: principal.audit_role(),
        },
    )
    .await?;

    // The admission decides HOW the body is served. `Original` is only ever
    // returned for a `never` document; anything else must be rebuilt from the
    // sanitized chunks, exactly as the download path does.
    let text = match admission.body {
        crate::egress::BodySource::Original => {
            let extracted =
                crate::extract::extract_document(state, tenant_id, &doc.matter_id, document_id)
                    .await?;
            extracted.text
        }
        crate::egress::BodySource::RedactedChunks => {
            let extracted =
                crate::extract::extract_document(state, tenant_id, &doc.matter_id, document_id)
                    .await?;
            redacted_extraction(
                state,
                tenant_id,
                &doc.matter_id,
                document_id,
                extracted,
            )
            .await?
            .text
        }
    };

    Ok((doc, text))
}

pub async fn redline_documents(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Path((id, other_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let (tenant_id, user_id) = claims_to_ids(&principal)?;
    let base_id: DocumentId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid document id: {e}")))?;
    let revised_id: DocumentId = other_id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid other document id: {e}")))?;

    // Read both sides through the same two steps every body-returning path uses:
    // tenant-scoped fetch, then the egress chokepoint.
    let (base_doc, base_text) =
        readable_document_text(&state, &principal, &tenant_id, &user_id, &base_id).await?;
    let (_, revised_text) =
        readable_document_text(&state, &principal, &tenant_id, &user_id, &revised_id).await?;

    let bytes = pacgate_docx::diff_documents_with(
        &base_text,
        &revised_text,
        &pacgate_docx::RedlineOptions {
            // The acting principal, not a fixed string: an unattributed tracked
            // change is not a legal deliverable.
            author: principal.actor()?.as_str(),
            ..Default::default()
        },
    )
    .map_err(|e| ApiError::internal(format!("redline build failed: {e}")))?;

    let size = bytes.len();
    tracing::info!(
        base = %base_id, revised = %revised_id, bytes = size,
        "redline rendered"
    );

    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        )
        .header(
            header::CONTENT_DISPOSITION,
            format!(
                "attachment; filename=\"redline-{}-{}.docx\"",
                base_doc.name, revised_id.0
            ),
        )
        .body(axum::body::Body::from(bytes))
        .map_err(|e| ApiError::internal(e.to_string()))
}

/// How a redline is resolved. Both accepted and rejected output is TEXT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    Accept,
    Reject,
}

impl ResolveMode {
    /// Parse the path segment. `None` for anything else, so a typo is a 400 and
    /// never a silent default: in a legal deliverable "accept" and "reject" are
    /// opposite outcomes, and guessing one is a coin flip on the client's text.
    pub fn from_path(s: &str) -> Option<Self> {
        match s {
            "accept" => Some(ResolveMode::Accept),
            "reject" => Some(ResolveMode::Reject),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct LinkLineageRequest {
    pub base_document_id: String,
    pub revised_document_id: String,
    pub matter_id: String,
}

#[derive(Debug, Serialize)]
pub struct LinkLineageResponse {
    pub base_document_id: String,
    pub revised_document_id: String,
    pub relation_type: &'static str,
}

pub async fn link_document_lineage(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Json(req): Json<LinkLineageRequest>,
) -> Result<Json<LinkLineageResponse>, ApiError> {
    let tenant_id = principal.tenant()?;
    let matter_id: MatterId = req
        .matter_id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid matter_id: {e}")))?;
    principal.ensure_matter(&matter_id)?;
    let base_id: DocumentId = req
        .base_document_id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid base_document_id: {e}")))?;
    let revised_id: DocumentId = req
        .revised_document_id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid revised_document_id: {e}")))?;

    if base_id == revised_id {
        return Err(ApiError::bad_request(
            "base_document_id and revised_document_id must be distinct",
        ));
    }

    // A supersession edge is a DAG, and every edge must join two live documents
    // of one matter. The PK and the distinct-documents CHECK cannot express
    // either rule, so both are decided here, before the write.
    //
    // The reverse check is the one that matters for retrieval: if `revised`
    // already supersedes `base`, adding the opposite edge makes BOTH documents
    // stale and the matter loses the clause entirely.
    let reverse: Option<(uuid::Uuid,)> = sqlx::query_as(
        "SELECT base_document_id FROM document_lineage
         WHERE tenant_id = $1 AND matter_id = $2
           AND base_document_id = $3 AND revised_document_id = $4
         LIMIT 1",
    )
    .bind(tenant_id.0)
    .bind(matter_id.0)
    .bind(revised_id.0)
    .bind(base_id.0)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| ApiError::internal(format!("lineage reverse lookup failed: {e}")))?;

    if reverse.is_some() {
        return Err(ApiError::conflict(format!(
            "{} already supersedes {}; the opposite edge would make both stale",
            revised_id.as_str(),
            base_id.as_str()
        )));
    }

    // Cycle check: refuse the edge when `base` is already reachable FROM
    // `revised` through existing supersession edges.
    let creates_cycle: Option<(uuid::Uuid,)> = sqlx::query_as(
        "WITH RECURSIVE reachable(id) AS (
             SELECT revised_document_id FROM document_lineage
              WHERE tenant_id = $1 AND matter_id = $2 AND base_document_id = $3
             UNION
             SELECT dl.revised_document_id FROM document_lineage dl
               JOIN reachable r ON dl.base_document_id = r.id
              WHERE dl.tenant_id = $1 AND dl.matter_id = $2
         )
         SELECT id FROM reachable WHERE id = $4 LIMIT 1",
    )
    .bind(tenant_id.0)
    .bind(matter_id.0)
    .bind(revised_id.0)
    .bind(base_id.0)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| ApiError::internal(format!("lineage cycle check failed: {e}")))?;

    if creates_cycle.is_some() {
        return Err(ApiError::conflict(format!(
            "{} is already downstream of {}; this edge would create a supersession cycle",
            base_id.as_str(),
            revised_id.as_str()
        )));
    }

    let scope_row: Option<(uuid::Uuid,)> = sqlx::query_as(
        "SELECT b.id FROM documents b
         JOIN documents r ON r.matter_id = b.matter_id
                        AND r.tenant_id = b.tenant_id
         WHERE b.id = $1 AND r.id = $2
           AND b.tenant_id = $3 AND b.matter_id = $4
           AND r.tenant_id = $3 AND r.matter_id = $4",
    )
    .bind(base_id.0)
    .bind(revised_id.0)
    .bind(tenant_id.0)
    .bind(matter_id.0)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| ApiError::internal(format!("lineage scope lookup failed: {e}")))?;

    if scope_row.is_none() {
        return Err(ApiError::not_found(
            "one or both documents are not in this tenant/matter",
        ));
    }

    sqlx::query(
        "INSERT INTO document_lineage
             (tenant_id, matter_id, base_document_id, revised_document_id, relation_type)
         VALUES ($1, $2, $3, $4, 'supersedes')
         ON CONFLICT DO NOTHING",
    )
    .bind(tenant_id.0)
    .bind(matter_id.0)
    .bind(base_id.0)
    .bind(revised_id.0)
    .execute(&state.db)
    .await
    .map_err(|e| ApiError::internal(format!("lineage insert failed: {e}")))?;

    Ok(Json(LinkLineageResponse {
        base_document_id: base_id.as_str(),
        revised_document_id: revised_id.as_str(),
        relation_type: "supersedes",
    }))
}

/// `POST /api/documents/:id/redline/:other_id/resolve/:mode` -> the resolved text.
///
/// WHY A SERVER-SIDE RESOLVE (measured 2026-11-30, live stack)
///
/// The redline route returns a tracked-change `.docx`, but nothing could READ it
/// back: `GET /api/documents/:id/download` serves the REDACTED TEXT for a
/// `docx`-format document by design (`download_body_for("sanitized", "docx")`,
/// the 2026-11-03 P0 fix). Measured, the redline download returned
/// `text/markdown`, 161 bytes, and Docxodus reported "File contains corrupted
/// data" - correctly, because it was handed markdown where a zip belonged.
///
/// This route resolves on the STORED package in-process and returns the resulting
/// TEXT. Text, not a package, and that is deliberate: it means the route cannot
/// become the binary exit the egress gate exists to prevent. The redline was
/// built from redacted text in the first place, so nothing here was ever
/// unreadable.
///
/// Both sides are read through `readable_document_text` first, exactly as the
/// render route does, so a `pending` or `blocked` document is refused before
/// anything is generated.
pub async fn resolve_redline_documents(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Path((id, other_id, mode)): Path<(String, String, String)>,
) -> Result<Response, ApiError> {
    let (tenant_id, user_id) = claims_to_ids(&principal)?;
    let Some(mode) = ResolveMode::from_path(&mode) else {
        return Err(ApiError::bad_request(format!(
            "resolve mode must be 'accept' or 'reject', got '{mode}'"
        )));
    };
    let base_id: DocumentId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid document id: {e}")))?;
    let revised_id: DocumentId = other_id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid other document id: {e}")))?;

    let (base_doc, base_text) =
        readable_document_text(&state, &principal, &tenant_id, &user_id, &base_id).await?;
    let (_, revised_text) =
        readable_document_text(&state, &principal, &tenant_id, &user_id, &revised_id).await?;

    // Build the redline, then resolve it. Building is not wasted work: it is the
    // only way to guarantee the resolved text matches the document a reviewer was
    // actually shown.
    let redline = pacgate_docx::diff_documents_with(
        &base_text,
        &revised_text,
        &pacgate_docx::RedlineOptions {
            author: principal.actor()?.as_str(),
            ..Default::default()
        },
    )
    .map_err(|e| ApiError::internal(format!("redline build failed: {e}")))?;

    let resolved = match mode {
        ResolveMode::Accept => pacgate_docx::accept_tracked_changes(&redline),
        ResolveMode::Reject => pacgate_docx::reject_tracked_changes(&redline),
    }
    .map_err(|e| ApiError::internal(format!("resolving the redline failed: {e}")))?;

    let text = pacgate_docx::read_text(&resolved)
        .map_err(|e| ApiError::internal(format!("reading the resolved redline failed: {e}")))?;

    tracing::info!(
        base = %base_id, revised = %revised_id, mode = ?mode, chars = text.chars().count(),
        "redline resolved"
    );

    let body = serde_json::json!({
        "mode": match mode { ResolveMode::Accept => "accept", ResolveMode::Reject => "reject" },
        "base_document_id": base_id.0,
        "revised_document_id": revised_id.0,
        "base_document_name": base_doc.name,
        "text": text,
        "chars": text.chars().count(),
    });
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .map_err(|e| ApiError::internal(e.to_string()))?)
}

/// Fetch a document's body under the egress gate and return it with the document.
///
/// One helper so the redline route cannot accidentally check one side and skip
/// the other: the caller gets text only if BOTH calls succeed.
pub async fn download_document(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Path(id):     Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Result<Response, ApiError> {
    let (tenant_id, user_id) = claims_to_ids(&principal)?;
    let doc_id: DocumentId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid document id: {e}")))?;

    let doc = fetch_document_for_principal(&state, Some(&principal), &tenant_id, &doc_id).await?;

    // Egress gate (design 5.1): export/download refuses anything that is not
    // 'sanitized' or explicitly 'never'. 'pending' is the default state, so a
    // document nobody sanitized cannot leave through the download path.
    //
    // 2026-11-09: the admission decision moved into `egress::assert_readable`
    // so that extract and download cannot disagree. This handler previously
    // carried its own copy of the rule, which is how `/extract` came to have no
    // rule at all: two hand-written checks drifted, and the third endpoint added
    // later had no check to drift from.
    let admission = crate::egress::assert_readable(
        &state,
        &doc,
        &crate::egress::ReadContext {
            tenant_id: &tenant_id,
            user_id: &user_id,
            matter_id: &doc.matter_id,
            document_id: &doc_id,
            purpose: crate::egress::ReadPurpose::Download,
            role: principal.audit_role(),
        },
    )
    .await?;

    let (doc, raw_bytes) = state
        .doc_store
        .download_bytes(&doc_id, query.version)
        .await
        .map_err(ApiError::from)?;

    // The download MUST serve the SANITISED rendering, not the stored original.
    //
    // MEASURED 2026-11-03, and this was a live P0 that every existing gate missed:
    // 36 of 37 documents labelled `sanitized` returned their FULL ORIGINAL TEXT
    // through this endpoint, including `OCR-VERIFY-扫描件样张` (80 KB, raw 身份证号)
    // and `probe-0217-regression` (raw HK1234567 / M1234567). The egress gate above
    // only refused `pending`; it never replaced the bytes, so the label said
    // "sanitised" while the payload said otherwise.
    //
    // Worse, `pacgate_read_document` in the MCP server is a thin wrapper over this
    // path, so the agent read the original and correctly reported that sanitisation
    // had done nothing - while the database and every gate said it was clean.
    //
    // `kb_chunks.content` holds the redacted rendering for every sanitised document
    // (verified: `纳税人识别号 [CN_TAX_ID_...]`), so the sanitised body is recovered
    // from there rather than re-running the pipeline. Binary formats (docx/pdf/...)
    // cannot be rebuilt byte-for-byte from chunks, so they are served as the redacted
    // TEXT rather than as the original file - which is what the conversion surface
    // consumes anyway.
    let body_plan = match admission.body {
        crate::egress::BodySource::RedactedChunks => download_body_for("sanitized", &doc.format),
        crate::egress::BodySource::Original => DownloadBody::OriginalBinary,
    };

    let bytes = match body_plan {
        DownloadBody::SanitisedText => {
            let rows: Vec<String> = sqlx::query_scalar(
                "SELECT content FROM kb_chunks \
                 WHERE document_id = $1 ORDER BY chunk_index",
            )
            .bind(doc_id.0)
            .fetch_all(&state.db)
            .await
            .map_err(|e| ApiError::internal(format!("download chunk lookup failed: {e}")))?;

            if rows.is_empty() {
                return Err(ApiError::conflict(
                    "document is labelled 'sanitized' but has no sanitised chunks to serve; \
                     re-run the sanitize job (its download would otherwise return the original)"
                        .to_string(),
                ));
            }
            rows.join("").into_bytes()
        }
        DownloadBody::RefusedBinary => {
            // A redacted BINARY cannot be rebuilt byte-for-byte from text chunks, so
            // the ORIGINAL is never served from here.
            //
            // Returning 409 was my regression, not a requirement: `pacgate_convert_document`
            // fetches this endpoint and converts locally, so refusing the body broke
            // PDF/DOCX/XLSX/PPTX entirely (measured 2026-11-03, test-format-coverage-e2e).
            // The redaction already exists as text; serving it keeps every format usable
            // and still discloses nothing.
            let rows: Vec<String> = sqlx::query_scalar(
                "SELECT content FROM kb_chunks \
                 WHERE document_id = $1 ORDER BY chunk_index",
            )
            .bind(doc_id.0)
            .fetch_all(&state.db)
            .await
            .map_err(|e| ApiError::internal(format!("download chunk lookup failed: {e}")))?;

            if rows.is_empty() {
                return Err(ApiError::conflict(
                    "download refused: this document is labelled 'sanitized' but has no \
                     sanitised text chunks, so its original cannot be released. Re-run \
                     the sanitize job.",
                ));
            }

            let text = rows.join("");
            let mut resp = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/markdown; charset=utf-8")
                .header(
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{}.md\"", doc.name),
                )
                // The caller cannot infer the original container from Markdown, and the
                // converter needs to say what it actually received.
                .header("x-pacgate-source-format", "redacted-text")
                .body(axum::body::Body::from(text))
                .map_err(|e| ApiError::internal(e.to_string()))?;
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
            return Ok(resp);
        }
        // `never` - explicitly never-sanitised, so the original IS the artifact.
        DownloadBody::OriginalBinary => raw_bytes,
    };

    let content_type = match doc.format {
        DocumentFormat::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        DocumentFormat::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        DocumentFormat::Pptx => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        DocumentFormat::Pdf => "application/pdf",
        DocumentFormat::Txt => "text/plain; charset=utf-8",
        DocumentFormat::Markdown => "text/markdown; charset=utf-8",
        DocumentFormat::Html => "text/html; charset=utf-8",
        DocumentFormat::ImagePng => "image/png",
        DocumentFormat::ImageJpeg => "image/jpeg",
        DocumentFormat::ImageTiff => "image/tiff",
        DocumentFormat::ImageBmp => "image/bmp",
        DocumentFormat::ImageWebp => "image/webp",
    };

    let extension = match doc.format {
        DocumentFormat::Docx => "docx",
        DocumentFormat::Xlsx => "xlsx",
        DocumentFormat::Pptx => "pptx",
        DocumentFormat::Pdf => "pdf",
        DocumentFormat::Txt => "txt",
        DocumentFormat::Markdown => "md",
        DocumentFormat::Html => "html",
        DocumentFormat::ImagePng => "png",
        DocumentFormat::ImageJpeg => "jpg",
        DocumentFormat::ImageTiff => "tif",
        DocumentFormat::ImageBmp => "bmp",
        DocumentFormat::ImageWebp => "webp",
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}.{}\"", doc.name, extension),
        )
        .body(axum::body::Body::from(bytes))
        .map_err(|e| ApiError::internal(e.to_string()))
}

// ─────────────────────────────────────────────────────────────────────────────
// Edit + accept
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct EditDocumentRequest {
    pub find:           String,
    pub replace:        String,
    pub context_before: Option<String>,
    pub context_after:  Option<String>,
}

pub async fn edit_document(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Path(id):      Path<String>,
    Json(req):     Json<EditDocumentRequest>,
) -> Result<Json<Document>, ApiError> {
    let (tenant_id, _) = claims_to_ids(&principal)?;
    let doc_id: DocumentId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid document id: {e}")))?;

    fetch_document_for_principal(&state, Some(&principal), &tenant_id, &doc_id).await?;

    let document = state
        .doc_store
        .apply_edit_to_family(
            &doc_id,
            &req.find,
            &req.replace,
            req.context_before.as_deref(),
            req.context_after.as_deref(),
        )
        .await
        .map_err(ApiError::from)?;

    Ok(Json(document))
}

pub async fn accept_changes(
    State(state): State<AppState>,
    principal: crate::principal::MatterPrincipal,
    Path(id):     Path<String>,
) -> Result<Json<Document>, ApiError> {
    let (tenant_id, _) = claims_to_ids(&principal)?;
    let doc_id: DocumentId = id
        .parse()
        .map_err(|e| ApiError::bad_request(format!("invalid document id: {e}")))?;

    fetch_document_for_principal(&state, Some(&principal), &tenant_id, &doc_id).await?;

    let document = state
        .doc_store
        .accept_latest_changes(&doc_id)
        .await
        .map_err(ApiError::from)?;

    Ok(Json(document))
}

// ─────────────────────────────────────────────────────────────────────────────
// Tabular review
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct TabularReviewRequest {
    /// Matter scope for the review — part of the request contract;
    /// consumed once the tabular review engine is wired.
    #[allow(dead_code)]
    pub matter_id:    String,
    pub document_ids: Vec<String>,
    pub columns:      Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct TabularReviewResponse {
    pub review_id: String,
    pub status:    String,
}

pub async fn start_tabular_review(
    State(_state): State<AppState>,
    Json(req):     Json<TabularReviewRequest>,
) -> Result<Json<TabularReviewResponse>, ApiError> {
    if req.columns.is_empty() {
        return Err(ApiError::bad_request("columns must not be empty"));
    }
    if req.document_ids.is_empty() {
        return Err(ApiError::bad_request("document_ids must not be empty"));
    }
    Err(ApiError::internal("tabular review engine not yet wired"))
}

pub async fn get_tabular_results(
    State(_state): State<AppState>,
    Path(_id):    Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Err(ApiError::internal("tabular review engine not yet wired"))
}

#[cfg(test)]
mod resolve_tests {
    //! `POST /api/documents/:id/redline/:other_id/resolve`.
    //!
    //! WHY THIS ROUTE EXISTS (measured 2026-11-30, live stack).
    //!
    //! The review loop could produce a tracked-change `.docx` but not resolve it.
    //! `pacgate_redline_accept` reads the document back through
    //! `GET /api/documents/:id/download`, and for a `docx`-format document that
    //! route serves the REDACTED TEXT by design (`download_body_for("sanitized",
    //! "docx")`, the 2026-11-03 P0 fix: a `sanitized` label must never serve
    //! original bytes). Measured:
    //!
    //!     GET /api/documents/<redline>/download
    //!       -> 200, text/markdown, 161 bytes, "The Supplier may terminate..."
    //!
    //! Docxodus then reported `File contains corrupted data` - correctly, because
    //! it was handed markdown where a zip was expected.
    //!
    //! The fix is server-side: resolve the tracked changes on the STORED package and
    //! return the RESULTING TEXT. Text, not a package, so this route does not become
    //! the binary exit the egress gate exists to prevent.

    use super::{LinkLineageRequest, ResolveMode};

    #[test]
    fn resolve_mode_accepts_and_rejects_from_the_path_spelling() {
        assert!(matches!(ResolveMode::from_path("accept"), Some(ResolveMode::Accept)));
        assert!(matches!(ResolveMode::from_path("reject"), Some(ResolveMode::Reject)));
    }

    #[test]
    fn an_unknown_resolve_mode_is_refused_not_guessed() {
        // A typo must not silently accept revisions: in a legal deliverable,
        // "accept" and "reject" are opposite outcomes and a default is a coin flip.
        assert!(ResolveMode::from_path("accepted").is_none());
        assert!(ResolveMode::from_path("").is_none());
        assert!(ResolveMode::from_path("ACCEPT").is_none());
    }

    #[test]
    fn lineage_request_round_trips_all_scope_fields() {
        let req: LinkLineageRequest = serde_json::from_value(serde_json::json!({
            "base_document_id": "550e8400-e29b-41d4-a716-446655440000",
            "revised_document_id": "550e8400-e29b-41d4-a716-446655440001",
            "matter_id": "550e8400-e29b-41d4-a716-446655440002"
        }))
        .expect("valid lineage payload");
        assert_ne!(req.base_document_id, req.revised_document_id);
        assert!(!req.matter_id.is_empty());
    }
}

#[cfg(test)]
mod download_tests {
    use super::*;

    /// The 2026-11-03 regression, stated as an invariant.
    ///
    /// `documents.rs` had NO test module at all, which is why the leak survived:
    /// the endpoint refused `pending` but passed the stored bytes through unchanged,
    /// so a document labelled `sanitized` served its full original text. 36 of 37
    /// documents did. The MCP tool `pacgate_read_document` wraps this endpoint, so
    /// the agent read raw client identifiers and - correctly - reported that
    /// sanitisation had not worked, while every gate said clean.
    ///
    /// A status-code assertion cannot catch this: the original and the redacted
    /// artifact are both HTTP 200.
    #[test]
    fn a_sanitized_text_document_never_serves_its_original() {
        for fmt in [DocumentFormat::Txt, DocumentFormat::Markdown, DocumentFormat::Html] {
            assert_eq!(
                download_body_for("sanitized", &fmt),
                DownloadBody::SanitisedText,
                "{fmt:?} is text-like, so its body must come from the redacted chunks"
            );
            assert_ne!(
                download_body_for("sanitized", &fmt),
                DownloadBody::OriginalBinary,
                "{fmt:?} must never fall back to the stored original"
            );
        }
    }

    /// A sanitised BINARY is served as REDACTED TEXT, never as its original bytes.
    ///
    /// The first version of this fix returned 409 here. That was wrong, and the
    /// format-coverage gate caught it: `pacgate_convert_document` fetches
    /// `/download` and converts the bytes locally, so refusing the body broke
    /// PDF/DOCX/XLSX/PPTX conversion outright. The requirement was never "refuse
    /// binaries" - it was "never release the ORIGINAL". The redaction already
    /// exists as text in `kb_chunks`; serving that keeps every format usable and
    /// still discloses nothing.
    #[test]
    fn a_sanitized_binary_document_is_served_as_redacted_text() {
        for fmt in [
            DocumentFormat::Docx,
            DocumentFormat::Xlsx,
            DocumentFormat::Pptx,
            DocumentFormat::Pdf,
            DocumentFormat::ImagePng,
            DocumentFormat::ImageJpeg,
            DocumentFormat::ImageTiff,
            DocumentFormat::ImageBmp,
            DocumentFormat::ImageWebp,
        ] {
            assert_eq!(
                download_body_for("sanitized", &fmt),
                DownloadBody::RefusedBinary,
                "{fmt:?} has no faithful binary rebuild, so the body must come from chunks"
            );
            assert_ne!(
                download_body_for("sanitized", &fmt),
                DownloadBody::OriginalBinary,
                "{fmt:?} must never fall back to the stored original"
            );
        }
    }

    /// An explicitly `never` document keeps serving its original - that is what the
    /// state means, and it is the one path where the raw bytes are the artifact.
    #[test]
    fn a_never_document_still_serves_its_original() {
        for fmt in [DocumentFormat::Txt, DocumentFormat::Docx, DocumentFormat::Pdf] {
            assert_eq!(
                download_body_for("never", &fmt),
                DownloadBody::OriginalBinary,
                "{fmt:?} marked 'never' is unredacted by definition"
            );
        }
    }

    /// Every other state is refused. The HTTP handler rejects these earlier, but the
    /// decision function must not have a "default allow" branch either.
    #[test]
    fn any_other_state_is_refused() {
        for state in ["pending", "blocked", "", "SANITIZED"] {
            assert_eq!(
                download_body_for(state, &DocumentFormat::Txt),
                DownloadBody::RefusedBinary,
                "state {state:?} must not authorise a download"
            );
        }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Chokepoint coverage (2026-11-09)
    // ─────────────────────────────────────────────────────────────────────────

    /// The handler names that return document BODY CONTENT to a caller.
    ///
    /// This list is the whole point of the test below: the 2026-11-09 finding
    /// was not that `/extract` had a wrong check, it was that `/extract` had NO
    /// check while `/download` next to it had one. Both were written by hand,
    /// months apart. A list plus a guard means the next body-returning handler
    /// fails CI unless it calls the shared decision.
    ///
    /// Adding a name here is a deliberate act with a cost: the new handler must
    /// route through `egress::assert_readable`.
    const BODY_RETURNING_HANDLERS: &[&str] = &[
        "extract_document_handler",
        "download_document",
        // Added 2026-11-30 with the redline route. It returns document BODY
        // content (the text of two documents, rendered), so it belongs here for
        // exactly the reason this list exists: a body-returning handler written
        // later must not inherit nothing from the ones beside it.
        "redline_documents",
    ];

    fn handler_body<'a>(src: &'a str, name: &str) -> &'a str {
        let marker = format!("pub async fn {name}(");
        let start = src
            .find(&marker)
            .unwrap_or_else(|| panic!("{name} must exist in documents.rs"));
        let rest = &src[start..];
        // A handler ends at the next `pub async fn`. Doc comments before it belong
        // to the next item, which is fine: they cannot contain a call.
        let end = rest.find("\npub async fn ").unwrap_or(rest.len());
        &rest[..end]
    }

    #[test]
    fn every_body_returning_handler_goes_through_the_egress_chokepoint() {
        let src = include_str!("documents.rs");
        for name in BODY_RETURNING_HANDLERS {
            let body = handler_body(src, name);
            // A handler may gate DIRECTLY, or delegate to a helper that gates -
            // `readable_document_text` exists so a two-document route cannot check
            // one side and skip the other. What must not happen is a third shape:
            // reading a body with no gate anywhere in the call it makes.
            let gates_directly = body.contains("crate::egress::assert_readable(");
            let gates_via_helper = body.contains("readable_document_text(");
            assert!(
                gates_directly || gates_via_helper,
                "{name} returns document content but neither calls the egress \
                 chokepoint nor delegates to `readable_document_text`. Add one of \
                 them (and honour the returned BodySource) rather than writing \
                 another hand-made state check."
            );
            if gates_via_helper {
                // Delegation is only acceptable if the helper really gates. Without
                // this the check could be satisfied by a helper that does nothing.
                let at = src
                    .find("async fn readable_document_text(")
                    .expect("the delegated helper must exist");
                let after = &src[at..];
                let end = after.find("\npub async fn ").unwrap_or(after.len());
                assert!(
                    after[..end].contains("crate::egress::assert_readable("),
                    "{name} delegates to readable_document_text, but that helper \
                     does not call the chokepoint"
                );
            }
        }
    }

    /// Order matters. A chokepoint consulted AFTER the body is read is a log
    /// line, not a gate, and it would let a refused read still be performed.
    #[test]
    fn the_chokepoint_runs_before_the_document_is_read() {
        let src = include_str!("documents.rs");

        let extract = handler_body(src, "extract_document_handler");
        let gate_at = extract
            .find("crate::egress::assert_readable(")
            .expect("extract must consult the chokepoint");
        let read_at = extract
            .find("crate::extract::extract_document(")
            .expect("extract must extract");
        assert!(
            gate_at < read_at,
            "extract_document_handler must admit BEFORE extracting"
        );

        let download = handler_body(src, "download_document");
        let gate_at = download
            .find("crate::egress::assert_readable(")
            .expect("download must consult the chokepoint");
        let read_at = download
            .find(".download_bytes(")
            .expect("download must read bytes");
        assert!(
            gate_at < read_at,
            "download_document must admit BEFORE reading bytes"
        );

        // The redline route reads TWO documents, so it must clear both before it
        // renders anything. A single gate on one side would be the same shape as the
        // 2026-11-09 defect, but with a second document instead of a second handler.
        //
        // Counting call sites proved fragile here: a doc comment that names the
        // helper, or the helper's own definition, inflates the count. What actually
        // matters is narrower and stable - the handler must not touch a body except
        // through the gate, the gate must run before the read, and rendering must
        // come after.
        let redline = handler_body(src, "redline_documents");

        // 1. No direct read in the handler. This is the property that stops the
        //    second document being read blind, and it cannot be satisfied by
        //    accident: any direct call to the extractor skips the admission.
        assert!(
            !redline.contains("crate::extract::extract_document("),
            "redline_documents must not read a body directly; that would bypass the gate"
        );
        assert!(
            !redline.contains(".download_bytes("),
            "redline_documents must not read bytes directly; that would bypass the gate"
        );

        // 2. The helper gates exactly once, and gates BEFORE it reads.
        let helper_at = src
            .find("async fn readable_document_text(")
            .expect("the shared body reader must exist");
        let after = &src[helper_at..];
        let helper_end = after.find("\npub async fn ").unwrap_or(after.len());
        let helper = &after[..helper_end];
        let gate_at = helper
            .find("crate::egress::assert_readable(")
            .expect("the shared body reader must consult the chokepoint");
        let read_at = helper
            .find("crate::extract::extract_document(")
            .expect("the helper must read the body");
        assert!(
            gate_at < read_at,
            "the gate must run BEFORE the body is read"
        );

        // 3. Both sides are admitted before anything is rendered.
        let build_at = redline
            .find("pacgate_docx::diff_documents_with(")
            .expect("redline must build a document");
        let last_read_helper = redline
            .rfind("readable_document_text(&state")
            .expect("both documents are read through the helper");
        assert!(
            last_read_helper < build_at,
            "redline_documents must admit BOTH sides before rendering"
        );
        // Two distinct document ids are passed, or one side was never read.
        assert!(
            redline.contains("&base_id") && redline.contains("&revised_id"),
            "redline_documents must read both the base and the revised document"
        );
    }

    /// A `sanitized` document must be served from `kb_chunks`, never from the
    /// extraction cache.
    ///
    /// `document_spans.text` holds the ORIGINAL text as the extractor read it.
    /// A sanitize job does not rewrite that table - redaction produces
    /// `kb_chunks` - so returning cached spans for a `sanitized` document
    /// discloses the unredacted body inside `spans[].text` while the top-level
    /// `text` field looks clean. Returning `extracted` unchanged, which the
    /// first draft of this fix did, was that leak.
    #[test]
    fn the_redacted_extraction_reads_only_sanitized_chunks_and_clears_spans() {
        let src = include_str!("documents.rs");
        let start = src
            .find("async fn redacted_extraction(")
            .expect("redacted_extraction must exist");
        // Slice to the next handler, not to `\n}\n`: this file has CRLF line
        // endings, so a closing brace is `\r\n}\r\n` and `\n}\n` never matches.
        // The first version of this test therefore ran its own assertions as
        // part of the "function body" and failed on its own text.
        let rest = &src[start..];
        let end = rest
            .find("\npub async fn ")
            .expect("a handler must follow redacted_extraction");
        let body = &rest[..end];

        assert!(
            body.contains("sanitization_state = 'sanitized'"),
            "the redacted rendering must come from sanitized chunks only"
        );
        assert!(
            body.contains("spans: Vec::new()"),
            "spans hold the pre-redaction text, so they must not be returned"
        );
        assert!(
            !body.contains("spans: extracted.spans"),
            "returning the cached spans would disclose the original text"
        );
        assert!(
            body.contains("has no sanitized chunks to serve"),
            "a sanitized document with no redacted chunks must refuse, not \
             fall back to the original"
        );
    }
}
