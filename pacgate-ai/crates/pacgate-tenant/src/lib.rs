//! pacgate-tenant — Tenant and matter storage backed by Postgres.
//!
//! Provides `TenantStore` and `MatterStore` for CRUD operations on tenants
//! and matters. All queries are scoped by `tenant_id` to enforce isolation.
//!
//! File layout convention (managed by the caller, typically `FsDocumentStore`):
//!   {DATA_DIR}/tenants/{tenant_id}/matters/{matter_id}/docs/{name}_v{n}.docx

use std::path::{Path, PathBuf};

use pacgate_core::{Matter, MatterId, TenantId, UserId};
use sqlx::{PgPool, Row};
use tracing::instrument;
use uuid::Uuid;

pub mod error;
pub mod tenant_store;

pub use error::TenantError;
pub use tenant_store::{MatterStore, TenantStore};

/// Helper: compute the on-disk directory for a tenant.
pub fn tenant_dir(data_dir: &Path, tenant_id: &TenantId) -> PathBuf {
    data_dir.join("tenants").join(tenant_id.as_str())
}

/// Helper: compute the on-disk directory for a matter within a tenant.
pub fn matter_dir(data_dir: &Path, tenant_id: &TenantId, matter_id: &MatterId) -> PathBuf {
    tenant_dir(data_dir, tenant_id)
        .join("matters")
        .join(matter_id.as_str())
}

/// Helper: compute the docs directory for a matter.
pub fn docs_dir(data_dir: &Path, tenant_id: &TenantId, matter_id: &MatterId) -> PathBuf {
    matter_dir(data_dir, tenant_id, matter_id).join("docs")
}

/// Helper: compute the full path for a versioned document file.
pub fn doc_path(
    data_dir: &Path,
    tenant_id: &TenantId,
    matter_id: &MatterId,
    name: &str,
    version: u32,
    format: &str,
) -> PathBuf {
    let ext = match format {
        "docx" => "docx",
        "pdf" => "pdf",
        "txt" => "txt",
        "markdown" => "md",
        _ => "bin",
    };
    docs_dir(data_dir, tenant_id, matter_id).join(format!("{}_v{}.{}", name, version, ext))
}

/// Run the initial SQL migration on the given pool.
/// In production, use `sqlx-cli` or `refinery` for migration management.
/// This is a convenience for dev/test setups.
#[instrument(skip(pool))]
pub async fn run_migrations(pool: &PgPool) -> Result<(), TenantError> {
    const MIGRATION_LOCK_KEY: i64 = 4_243_001;

    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| TenantError::Migration(e.to_string()))?;

    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_LOCK_KEY)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| TenantError::Migration(e.to_string()))?;

    let result = async {
        let initial_schema = include_str!("../../../migrations/001_initial_schema.sql");
        sqlx::raw_sql(initial_schema)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        let matter_external_keys = include_str!("../../../migrations/004_matter_external_keys.sql");
        sqlx::raw_sql(matter_external_keys)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        // `documents.sanitization_state` belongs to the CORE schema, not the RAG
        // lane. It gates every document egress path (`download_document` reads it
        // and refuses anything that is not 'sanitized' or 'never'), so a database
        // without it cannot serve a download at all.
        //
        // It was only ever created by `005_sanitization_state.sql`, which the RAG
        // migrator applies - and that migrator aborts on its FIRST step when the
        // pgvector extension is unavailable, so on such a box 005 never ran and
        // the column never appeared. Measured consequence 2026-10-19: the
        // integration test's egress-gate assertion got a 500 instead of the
        // expected 409, because the handler's SELECT referenced a missing column.
        //
        // Only the `documents` half is applied here. The same migration also adds
        // the column to `kb_chunks`, a RAG table that does not exist without
        // pgvector; applying the whole file would fail on exactly the machines
        // this fix is for. Both statements are `IF NOT EXISTS`, so whichever
        // migrator runs first wins and the other is a no-op.
        let documents_sanitization_state = "ALTER TABLE documents ADD COLUMN
            IF NOT EXISTS sanitization_state TEXT DEFAULT 'pending'";
        sqlx::raw_sql(documents_sanitization_state)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        // 006/007/008 are CORE schema that was filed under the RAG migrator for
        // no reason: every table they create references only tenants, matters,
        // users and documents. Nothing here needs pgvector.
        //
        // Because they sat behind the RAG migrator, a box without the pgvector
        // extension - which is legitimate; `main.rs` logs "RAG search will be
        // unavailable" and continues - never created them. `/api/matters/:id/workspace`
        // then answered 500 instead of a 200 with empty sections, and any sanitizer
        // job or extraction record had nowhere to go. Measured 2026-10-19 by
        // `matter_workspace_rollup`, which failed on exactly that.
        //
        // Order matters: 006 (document_spans) then 007 (sanitizer_jobs +
        // redaction_ledger_rows) then 008 (document_extractions). Each is
        // `IF NOT EXISTS` / `CREATE TABLE IF NOT EXISTS`, so the RAG migrator
        // applying them again is a no-op rather than a conflict.
        let document_spans = include_str!("../../../migrations/006_document_spans.sql");
        sqlx::raw_sql(document_spans)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        let sanitizer_jobs = include_str!("../../../migrations/007_sanitizer_jobs.sql");
        sqlx::raw_sql(sanitizer_jobs)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        let document_extractions = include_str!("../../../migrations/008_document_extractions.sql");
        sqlx::raw_sql(document_extractions)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        let agent_run_plane = include_str!("../../../migrations/011_agent_run_plane.sql");
        sqlx::raw_sql(agent_run_plane)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        let deerflow_run_plane = include_str!("../../../migrations/012_deerflow_run_plane.sql");
        sqlx::raw_sql(deerflow_run_plane)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        let deerflow_engine_receipt =
            include_str!("../../../migrations/013_deerflow_engine_receipt.sql");
        sqlx::raw_sql(deerflow_engine_receipt)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        let engine_artifact_source_ref =
            include_str!("../../../migrations/014_engine_artifact_source_ref.sql");
        sqlx::raw_sql(engine_artifact_source_ref)
            .execute(&mut *conn)
            .await
            .map_err(|e| TenantError::Migration(e.to_string()))?;

        Ok::<(), TenantError>(())
    }
    .await;

    let unlock_result = sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATION_LOCK_KEY)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| TenantError::Migration(e.to_string()));

    result?;
    unlock_result?;

    tracing::info!("database migrations applied");
    Ok(())
}

/// Ensure the on-disk directory structure exists for a tenant + matter.
pub fn ensure_dirs(
    data_dir: &Path,
    tenant_id: &TenantId,
    matter_id: &MatterId,
) -> Result<(), TenantError> {
    let docs = docs_dir(data_dir, tenant_id, matter_id);
    std::fs::create_dir_all(&docs).map_err(|e| TenantError::Io(e.to_string()))?;
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Row → Domain type conversions
// ─────────────────────────────────────────────────────────────────────────────

fn row_to_matter(row: &sqlx::postgres::PgRow) -> Matter {
    Matter {
        id: MatterId(row.get::<Uuid, _>("id")),
        tenant_id: TenantId(row.get::<Uuid, _>("tenant_id")),
        name: row.get("name"),
        description: row.get("description"),
        external_key: row.get("external_key"),
        persona_id: row
            .get::<Option<Uuid>, _>("persona_id")
            .map(pacgate_core::PersonaId),
        created_by: UserId(row.get::<Uuid, _>("created_by")),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}
