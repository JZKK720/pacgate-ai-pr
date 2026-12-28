#![cfg(test)]

use std::{
    ffi::OsString,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use tokio::sync::{oneshot, watch, Notify};

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use tower::ServiceExt;
use uuid::Uuid;

const DEFAULT_TEST_DB_URL: &str = "postgres://hermes:changeme@localhost:5435/pacgate_test";

fn test_db_url() -> String {
    std::env::var("PACGATE_TEST_DATABASE_URL").unwrap_or_else(|_| DEFAULT_TEST_DB_URL.to_string())
}

async fn migrated_pool() -> sqlx::PgPool {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&test_db_url())
        .await
        .expect("failed to connect to test Postgres");

    pacgate_tenant::run_migrations(&pool)
        .await
        .expect("failed to run tenant migrations");

    pool
}

async fn migrated_pool_with_connections(max_connections: u32) -> sqlx::PgPool {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_connections)
        .connect(&test_db_url())
        .await
        .expect("failed to connect to bounded test Postgres pool");
    pacgate_tenant::run_migrations(&pool)
        .await
        .expect("failed to run tenant migrations on bounded pool");
    pool
}

async fn delayed_fence_pool(application_name: String) -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(move |connection, _| {
            let application_name = application_name.clone();
            Box::pin(async move {
                sqlx::query("SET search_path = public, pg_catalog")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("SELECT set_config('application_name', $1, false)")
                    .bind(application_name)
                    .execute(&mut *connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&test_db_url())
        .await
        .expect("connect for delayed dispatch-fence acquisition")
}

fn quoted_values(constraint: &str) -> Vec<&str> {
    let mut values = Vec::new();
    let mut rest = constraint;

    while let Some(start) = rest.find('\'') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('\'') else {
            break;
        };
        values.push(&rest[..end]);
        rest = &rest[end + 1..];
    }

    values
}

fn database_error_has_code(error: &sqlx::Error, expected: &str) -> bool {
    matches!(
        error,
        sqlx::Error::Database(database) if database.code().as_deref() == Some(expected)
    )
}

async fn rollback_after_result(
    transaction: &mut Transaction<'_, Postgres>,
    savepoint: &str,
    result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>,
) -> sqlx::Error {
    let error = result.expect_err("insert unexpectedly succeeded");
    sqlx::query(&format!("ROLLBACK TO SAVEPOINT {savepoint}"))
        .execute(&mut **transaction)
        .await
        .expect("failed to roll back savepoint");
    error
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn migration_creates_run_plane_tables() {
    let pool = migrated_pool().await;

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name
           FROM information_schema.tables
          WHERE table_schema = 'public'
            AND table_name IN (
                'agent_runs',
                'agent_run_events',
                'agent_run_artifacts'
            )
          ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .expect("failed to inspect run-plane tables");

    assert_eq!(
        tables,
        ["agent_run_artifacts", "agent_run_events", "agent_runs"]
    );

    let status_constraint: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid)
           FROM pg_constraint
          WHERE conrelid = 'agent_runs'::regclass
            AND contype = 'c'
            AND pg_get_constraintdef(oid) LIKE '%queued%'",
    )
    .fetch_one(&pool)
    .await
    .expect("agent_runs status constraint is missing");
    let run_statuses = quoted_values(&status_constraint);

    assert_eq!(
        run_statuses,
        [
            "queued",
            "running",
            "cancelling",
            "completed",
            "failed",
            "cancelled",
            "interrupted_unknown"
        ]
    );
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn migration_011_guards_destructive_repair_on_startup_rerun() {
    let pool = migrated_pool().await;
    let marker = "011_agent_run_plane_destructive_v1";
    let first_applied_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "SELECT applied_at
         FROM pacgate_core_migrations
         WHERE migration_id = $1",
    )
    .bind(marker)
    .fetch_one(&pool)
    .await
    .expect("migration 011 must record its destructive repair");
    let first_oids: Vec<(String, String)> = sqlx::query_as(
        "SELECT object_name, object_oid
         FROM (
             SELECT indexrelid::regclass::text AS object_name,
                    indexrelid::text AS object_oid
               FROM pg_index
              WHERE indexrelid IN (
                  'agent_runs_client_run_key_unique'::regclass,
                  'idx_agent_runs_scope_status'::regclass,
                  'idx_agent_runs_terminal_event_retention'::regclass,
                  'agent_run_events_engine_event_unique'::regclass
              )
             UNION ALL
             SELECT conname, oid::text
               FROM pg_constraint
              WHERE conrelid = 'agent_runs'::regclass
                AND conname = 'agent_runs_actor_scope_fk'
         ) guarded_objects
         ORDER BY object_name",
    )
    .fetch_all(&pool)
    .await
    .expect("load migration 011 guarded DDL object identities");
    assert_eq!(first_oids.len(), 5);

    pacgate_tenant::run_migrations(&pool)
        .await
        .expect("rerun core migrations");
    let second_applied_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "SELECT applied_at
         FROM pacgate_core_migrations
         WHERE migration_id = $1",
    )
    .bind(marker)
    .fetch_one(&pool)
    .await
    .expect("destructive migration marker must remain queryable");
    let second_oids: Vec<(String, String)> = sqlx::query_as(
        "SELECT object_name, object_oid
         FROM (
             SELECT indexrelid::regclass::text AS object_name,
                    indexrelid::text AS object_oid
               FROM pg_index
              WHERE indexrelid IN (
                  'agent_runs_client_run_key_unique'::regclass,
                  'idx_agent_runs_scope_status'::regclass,
                  'idx_agent_runs_terminal_event_retention'::regclass,
                  'agent_run_events_engine_event_unique'::regclass
              )
             UNION ALL
             SELECT conname, oid::text
               FROM pg_constraint
              WHERE conrelid = 'agent_runs'::regclass
                AND conname = 'agent_runs_actor_scope_fk'
         ) guarded_objects
         ORDER BY object_name",
    )
    .fetch_all(&pool)
    .await
    .expect("reload migration 011 guarded DDL object identities");

    assert_eq!(
        second_applied_at, first_applied_at,
        "a rerun must not execute the versioned repair twice"
    );
    assert_eq!(
        second_oids, first_oids,
        "startup rerun replaced an index or constraint guarded by migration 011"
    );
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn fresh_core_schema_migrates_without_rag_tables_or_pgvector_dependency() {
    let admin_pool = migrated_pool().await;
    let schema = format!("pacgate_core_fresh_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin_pool)
        .await
        .expect("create isolated fresh core schema");
    sqlx::query(&format!(
        "CREATE FUNCTION {schema}.uuid_generate_v4()
         RETURNS UUID
         LANGUAGE SQL
         IMMUTABLE
         AS $$ SELECT public.uuid_generate_v4() $$"
    ))
    .execute(&admin_pool)
    .await
    .expect("bridge the installed UUID helper into the isolated schema");
    let search_path = format!("{schema}, pg_catalog");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(move |connection, _| {
            let search_path = search_path.clone();
            Box::pin(async move {
                sqlx::query(&format!("SET search_path = {search_path}"))
                    .execute(&mut *connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&test_db_url())
        .await
        .expect("connect to isolated fresh core schema");

    pacgate_tenant::run_migrations(&pool)
        .await
        .expect("fresh core schema must migrate without running the RAG migrator");
    let run_plane_tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM information_schema.tables
         WHERE table_schema = current_schema()
           AND table_name IN ('agent_runs', 'agent_run_events', 'agent_run_artifacts')",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect isolated run-plane tables");
    let rag_tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM information_schema.tables
         WHERE table_schema = current_schema()
           AND table_name IN ('kb_documents', 'kb_chunks')",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect isolated RAG tables");
    let vector_type: Option<String> = sqlx::query_scalar("SELECT to_regtype('vector')::text")
        .fetch_one(&pool)
        .await
        .expect("inspect pgvector visibility");

    assert_eq!(run_plane_tables, 3);
    assert_eq!(rag_tables, 0);
    assert_eq!(vector_type, None);
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin_pool)
        .await
        .expect("drop isolated fresh core schema");
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn event_sequence_and_engine_event_are_unique() {
    let pool = migrated_pool().await;
    let mut transaction = pool
        .begin()
        .await
        .expect("failed to begin schema test transaction");

    let tenant_id = Uuid::new_v4();
    let other_tenant_id = Uuid::new_v4();
    let user_id = Uuid::new_v4();
    let other_user_id = Uuid::new_v4();
    let matter_id = Uuid::new_v4();
    let other_matter_id = Uuid::new_v4();
    let same_tenant_other_matter_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();

    sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1, $2, $3), ($4, $5, $6)")
        .bind(tenant_id)
        .bind("Run Plane Test Tenant")
        .bind(format!("run-plane-{}", tenant_id))
        .bind(other_tenant_id)
        .bind("Run Plane Other Tenant")
        .bind(format!("run-plane-{}", other_tenant_id))
        .execute(&mut *transaction)
        .await
        .expect("failed to insert test tenants");

    sqlx::query(
        "INSERT INTO users (id, tenant_id, email)
         VALUES ($1, $2, $3), ($4, $5, $6)",
    )
    .bind(user_id)
    .bind(tenant_id)
    .bind(format!("run-plane-{user_id}@example.test"))
    .bind(other_user_id)
    .bind(other_tenant_id)
    .bind(format!("run-plane-{other_user_id}@example.test"))
    .execute(&mut *transaction)
    .await
    .expect("failed to insert test users");

    sqlx::query(
        "INSERT INTO matters (id, tenant_id, name, created_by)
         VALUES ($1, $2, $3, $4), ($5, $6, $7, $8), ($9, $10, $11, $12)",
    )
    .bind(matter_id)
    .bind(tenant_id)
    .bind("Run Plane Matter")
    .bind(user_id)
    .bind(other_matter_id)
    .bind(other_tenant_id)
    .bind("Run Plane Other Matter")
    .bind(other_user_id)
    .bind(same_tenant_other_matter_id)
    .bind(tenant_id)
    .bind("Run Plane Same Tenant Other Matter")
    .bind(user_id)
    .execute(&mut *transaction)
    .await
    .expect("failed to insert test matters");

    sqlx::query(
        "INSERT INTO agent_runs (
            id,
            tenant_id,
            matter_id,
            principal_kind,
            principal_id,
            actor_user_id,
            thread_id,
            engine,
            authority_source,
            status,
            input_payload,
            dispatch_context
        ) VALUES (
            $1, $2, $3, 'user', $4, $5, $6, 'pacgate',
            'pacgate', 'queued', '{}'::jsonb, '{}'::jsonb
        )",
    )
    .bind(run_id)
    .bind(tenant_id)
    .bind(matter_id)
    .bind(user_id.to_string())
    .bind(user_id)
    .bind(format!("thread-{run_id}"))
    .execute(&mut *transaction)
    .await
    .expect("failed to insert test run");

    sqlx::query(
        "INSERT INTO agent_run_events (
            run_id,
            tenant_id,
            matter_id,
            sequence,
            type,
            payload,
            engine_event_id,
            event_source,
            redaction_class
        ) VALUES (
            $1, $2, $3, 1, 'RUN_STARTED', '{}'::jsonb,
            'engine-event-1', 'engine', 'safe'
        )",
    )
    .bind(run_id)
    .bind(tenant_id)
    .bind(matter_id)
    .execute(&mut *transaction)
    .await
    .expect("failed to insert baseline event");

    sqlx::query("SAVEPOINT duplicate_sequence")
        .execute(&mut *transaction)
        .await
        .expect("failed to create duplicate-sequence savepoint");
    let duplicate_sequence = sqlx::query(
        "INSERT INTO agent_run_events (
            run_id,
            tenant_id,
            matter_id,
            sequence,
            type,
            payload,
            engine_event_id,
            event_source,
            redaction_class
        ) VALUES (
            $1, $2, $3, 1, 'RUN_STARTED', '{}'::jsonb,
            'engine-event-2', 'engine', 'safe'
        )",
    )
    .bind(run_id)
    .bind(tenant_id)
    .bind(matter_id)
    .execute(&mut *transaction)
    .await;
    let duplicate_sequence_error =
        rollback_after_result(&mut transaction, "duplicate_sequence", duplicate_sequence).await;
    let run_id_sequence_unique = database_error_has_code(&duplicate_sequence_error, "23505");

    assert!(run_id_sequence_unique);

    sqlx::query("SAVEPOINT duplicate_engine_event")
        .execute(&mut *transaction)
        .await
        .expect("failed to create duplicate-engine-event savepoint");
    let duplicate_engine_event = sqlx::query(
        "INSERT INTO agent_run_events (
            run_id,
            tenant_id,
            matter_id,
            sequence,
            type,
            payload,
            engine_event_id,
            event_source,
            redaction_class
        ) VALUES (
            $1, $2, $3, 2, 'RUN_STARTED', '{}'::jsonb,
            'engine-event-1', 'engine', 'safe'
        )",
    )
    .bind(run_id)
    .bind(tenant_id)
    .bind(matter_id)
    .execute(&mut *transaction)
    .await;
    let duplicate_engine_event_error = rollback_after_result(
        &mut transaction,
        "duplicate_engine_event",
        duplicate_engine_event,
    )
    .await;
    let engine_event_id_unique_per_run =
        database_error_has_code(&duplicate_engine_event_error, "23505");

    assert!(engine_event_id_unique_per_run);

    sqlx::query(
        "INSERT INTO agent_run_events (
            run_id,
            tenant_id,
            matter_id,
            sequence,
            type,
            payload,
            engine_event_id,
            event_source,
            redaction_class
        ) VALUES (
            $1, $2, $3, 2, 'CUSTOM', '{}'::jsonb,
            'engine-event-1', 'client', 'safe'
        )",
    )
    .bind(run_id)
    .bind(tenant_id)
    .bind(matter_id)
    .execute(&mut *transaction)
    .await
    .expect("engine event IDs must be unique within, not across, event sources");

    let engine_event_index: String = sqlx::query_scalar(
        "SELECT indexdef
         FROM pg_indexes
         WHERE schemaname = 'public'
           AND indexname = 'agent_run_events_engine_event_unique'",
    )
    .fetch_one(&mut *transaction)
    .await
    .expect("engine event index definition");
    assert!(
        engine_event_index.contains("(run_id, event_source, engine_event_id)"),
        "engine event uniqueness must include event_source: {engine_event_index}"
    );

    sqlx::query("SAVEPOINT mismatched_tenant")
        .execute(&mut *transaction)
        .await
        .expect("failed to create tenant-mismatch savepoint");
    let mismatched_tenant = sqlx::query(
        "INSERT INTO agent_run_events (
            run_id,
            tenant_id,
            matter_id,
            sequence,
            type,
            payload,
            event_source,
            redaction_class
        ) VALUES (
            $1, $2, $3, 3, 'STATE_SNAPSHOT', '{}'::jsonb,
            'run_plane', 'safe'
        )",
    )
    .bind(run_id)
    .bind(other_tenant_id)
    .bind(other_matter_id)
    .execute(&mut *transaction)
    .await;
    let mismatched_tenant_error =
        rollback_after_result(&mut transaction, "mismatched_tenant", mismatched_tenant).await;

    assert!(database_error_has_code(&mismatched_tenant_error, "23503"));

    sqlx::query("SAVEPOINT mismatched_matter")
        .execute(&mut *transaction)
        .await
        .expect("failed to create matter-mismatch savepoint");
    let mismatched_matter = sqlx::query(
        "INSERT INTO agent_run_events (
            run_id,
            tenant_id,
            matter_id,
            sequence,
            type,
            payload,
            event_source,
            redaction_class
        ) VALUES (
            $1, $2, $3, 3, 'STATE_SNAPSHOT', '{}'::jsonb,
            'run_plane', 'safe'
        )",
    )
    .bind(run_id)
    .bind(tenant_id)
    .bind(same_tenant_other_matter_id)
    .execute(&mut *transaction)
    .await;
    let mismatched_matter_error =
        rollback_after_result(&mut transaction, "mismatched_matter", mismatched_matter).await;

    assert!(database_error_has_code(&mismatched_matter_error, "23503"));

    transaction
        .rollback()
        .await
        .expect("failed to roll back schema test transaction");
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_actor_must_belong_to_run_tenant() {
    let pool = migrated_pool().await;
    let mut transaction = pool
        .begin()
        .await
        .expect("failed to begin actor-scope schema test transaction");

    let tenant_id = Uuid::new_v4();
    let other_tenant_id = Uuid::new_v4();
    let owner_id = Uuid::new_v4();
    let actor_id = Uuid::new_v4();
    let other_actor_id = Uuid::new_v4();
    let matter_id = Uuid::new_v4();

    sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1, $2, $3), ($4, $5, $6)")
        .bind(tenant_id)
        .bind("Run Actor Scope Tenant")
        .bind(format!("run-actor-scope-{}", tenant_id))
        .bind(other_tenant_id)
        .bind("Run Actor Scope Other Tenant")
        .bind(format!("run-actor-scope-{}", other_tenant_id))
        .execute(&mut *transaction)
        .await
        .expect("failed to insert actor-scope tenants");

    sqlx::query(
        "INSERT INTO users (id, tenant_id, email)
         VALUES ($1, $2, $3), ($4, $5, $6), ($7, $8, $9)",
    )
    .bind(owner_id)
    .bind(tenant_id)
    .bind(format!("run-owner-{owner_id}@example.test"))
    .bind(actor_id)
    .bind(tenant_id)
    .bind(format!("run-actor-{actor_id}@example.test"))
    .bind(other_actor_id)
    .bind(other_tenant_id)
    .bind(format!("other-run-actor-{other_actor_id}@example.test"))
    .execute(&mut *transaction)
    .await
    .expect("failed to insert actor-scope users");

    sqlx::query(
        "INSERT INTO matters (id, tenant_id, name, created_by)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(matter_id)
    .bind(tenant_id)
    .bind("Run Actor Scope Matter")
    .bind(owner_id)
    .execute(&mut *transaction)
    .await
    .expect("failed to insert actor-scope matter");

    let valid_run_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO agent_runs (
            id,
            tenant_id,
            matter_id,
            principal_kind,
            principal_id,
            actor_user_id,
            thread_id,
            engine,
            authority_source
        ) VALUES (
            $1, $2, $3, 'user', $4, $5, $6, 'pacgate', 'pacgate'
        )",
    )
    .bind(valid_run_id)
    .bind(tenant_id)
    .bind(matter_id)
    .bind(actor_id.to_string())
    .bind(actor_id)
    .bind(format!("thread-{valid_run_id}"))
    .execute(&mut *transaction)
    .await
    .expect("same-tenant actor should be accepted");

    sqlx::query("SAVEPOINT cross_tenant_actor")
        .execute(&mut *transaction)
        .await
        .expect("failed to create cross-tenant actor savepoint");
    let cross_tenant_actor = sqlx::query(
        "INSERT INTO agent_runs (
            id,
            tenant_id,
            matter_id,
            principal_kind,
            principal_id,
            actor_user_id,
            thread_id,
            engine,
            authority_source
        ) VALUES (
            $1, $2, $3, 'user', $4, $5, $6, 'pacgate', 'pacgate'
        )",
    )
    .bind(Uuid::new_v4())
    .bind(tenant_id)
    .bind(matter_id)
    .bind(other_actor_id.to_string())
    .bind(other_actor_id)
    .bind(format!("thread-cross-tenant-{other_actor_id}"))
    .execute(&mut *transaction)
    .await;
    let cross_tenant_actor_error =
        rollback_after_result(&mut transaction, "cross_tenant_actor", cross_tenant_actor).await;

    assert!(database_error_has_code(&cross_tenant_actor_error, "23503"));

    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(actor_id)
        .execute(&mut *transaction)
        .await
        .expect("deleting a run actor should not fail");

    let actor_after_delete: Option<Uuid> =
        sqlx::query_scalar("SELECT actor_user_id FROM agent_runs WHERE id = $1")
            .bind(valid_run_id)
            .fetch_one(&mut *transaction)
            .await
            .expect("failed to inspect actor after user deletion");

    assert_eq!(actor_after_delete, None);

    transaction
        .rollback()
        .await
        .expect("failed to roll back actor-scope schema test transaction");
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deleting_referenced_document_cascades_artifact_reference() {
    let pool = migrated_pool().await;
    let mut transaction = pool
        .begin()
        .await
        .expect("failed to begin artifact deletion schema test transaction");

    let tenant_id = Uuid::new_v4();
    let user_id = Uuid::new_v4();
    let matter_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    let document_id = Uuid::new_v4();

    sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1, $2, $3)")
        .bind(tenant_id)
        .bind("Run Artifact Delete Tenant")
        .bind(format!("run-artifact-delete-{}", tenant_id))
        .execute(&mut *transaction)
        .await
        .expect("failed to insert artifact deletion tenant");

    sqlx::query("INSERT INTO users (id, tenant_id, email) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(tenant_id)
        .bind(format!("run-artifact-delete-{user_id}@example.test"))
        .execute(&mut *transaction)
        .await
        .expect("failed to insert artifact deletion user");

    sqlx::query(
        "INSERT INTO matters (id, tenant_id, name, created_by)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(matter_id)
    .bind(tenant_id)
    .bind("Run Artifact Delete Matter")
    .bind(user_id)
    .execute(&mut *transaction)
    .await
    .expect("failed to insert artifact deletion matter");

    sqlx::query(
        "INSERT INTO documents (
            id,
            tenant_id,
            matter_id,
            name,
            storage_path,
            owner_id
        ) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(document_id)
    .bind(tenant_id)
    .bind(matter_id)
    .bind("artifact-delete-source")
    .bind(format!(
        "tenants/{tenant_id}/matters/{matter_id}/docs/artifact-delete-source.docx"
    ))
    .bind(user_id)
    .execute(&mut *transaction)
    .await
    .expect("failed to insert artifact deletion document");

    sqlx::query(
        "INSERT INTO agent_runs (
            id,
            tenant_id,
            matter_id,
            principal_kind,
            principal_id,
            actor_user_id,
            thread_id,
            engine,
            authority_source
        ) VALUES (
            $1, $2, $3, 'user', $4, $5, $6, 'pacgate', 'pacgate'
        )",
    )
    .bind(run_id)
    .bind(tenant_id)
    .bind(matter_id)
    .bind(user_id.to_string())
    .bind(user_id)
    .bind(format!("thread-{run_id}"))
    .execute(&mut *transaction)
    .await
    .expect("failed to insert artifact deletion run");

    sqlx::query(
        "INSERT INTO agent_run_artifacts (
            run_id,
            tenant_id,
            matter_id,
            source_ref_id,
            document_id,
            purpose,
            state
        ) VALUES ($1, $2, $3, $4, $5, 'output', 'completed')",
    )
    .bind(run_id)
    .bind(tenant_id)
    .bind(matter_id)
    .bind("native-artifact-1")
    .bind(document_id)
    .execute(&mut *transaction)
    .await
    .expect("failed to insert run artifact reference");

    sqlx::query("DELETE FROM documents WHERE id = $1")
        .bind(document_id)
        .execute(&mut *transaction)
        .await
        .expect("deleting a referenced document should cascade its artifact reference");

    let artifact_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_run_artifacts
         WHERE run_id = $1 AND source_ref_id = $2",
    )
    .bind(run_id)
    .bind("native-artifact-1")
    .fetch_one(&mut *transaction)
    .await
    .expect("failed to count artifact references after document deletion");

    assert_eq!(artifact_count, 0);

    transaction
        .rollback()
        .await
        .expect("failed to roll back artifact deletion schema test transaction");
}

struct RunPlaneFixture {
    app: Router,
    state: pacgate_api::AppState,
    store: Arc<pacgate_api::RunStore>,
    token: String,
    second_human_token: String,
    service_token: String,
    second_service_token: String,
    matter_a: Uuid,
    matter_b: Uuid,
    tenant_id: Uuid,
    user_id: Uuid,
    second_user_id: Uuid,
}

impl RunPlaneFixture {
    fn primary_scope(&self, matter_id: Uuid) -> pacgate_api::RunScope {
        pacgate_api::RunScope {
            tenant_id: pacgate_core::TenantId(self.tenant_id),
            matter_id: pacgate_core::MatterId(matter_id),
            principal_kind: "user".to_string(),
            principal_id: self.user_id.to_string(),
            actor_user_id: Some(pacgate_core::UserId(self.user_id)),
        }
    }

    fn second_human_scope(&self, matter_id: Uuid) -> pacgate_api::RunScope {
        pacgate_api::RunScope {
            tenant_id: pacgate_core::TenantId(self.tenant_id),
            matter_id: pacgate_core::MatterId(matter_id),
            principal_kind: "user".to_string(),
            principal_id: self.second_user_id.to_string(),
            actor_user_id: Some(pacgate_core::UserId(self.second_user_id)),
        }
    }
}

struct StubAll;

#[async_trait::async_trait]
impl pacgate_core::DocumentStore for StubAll {
    async fn read(&self, _: &pacgate_core::DocumentId) -> pacgate_core::Result<String> {
        Err(pacgate_core::PacgateError::StorageError("stub".into()))
    }

    async fn read_version(
        &self,
        _: &pacgate_core::DocumentId,
        _: u32,
    ) -> pacgate_core::Result<String> {
        Err(pacgate_core::PacgateError::StorageError("stub".into()))
    }

    async fn list_for_matter(
        &self,
        _: &pacgate_core::MatterId,
    ) -> pacgate_core::Result<Vec<pacgate_core::Document>> {
        Ok(Vec::new())
    }

    async fn find_in(
        &self,
        _: &pacgate_core::DocumentId,
        _: &str,
    ) -> pacgate_core::Result<Vec<pacgate_core::FindResult>> {
        Ok(Vec::new())
    }

    async fn create_from_structure(
        &self,
        _: &pacgate_core::MatterId,
        _: &str,
        _: &serde_json::Value,
    ) -> pacgate_core::Result<pacgate_core::Document> {
        Err(pacgate_core::PacgateError::StorageError("stub".into()))
    }

    async fn apply_edit(
        &self,
        _: &pacgate_core::DocumentId,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> pacgate_core::Result<pacgate_core::Document> {
        Err(pacgate_core::PacgateError::StorageError("stub".into()))
    }

    async fn replicate(
        &self,
        _: &pacgate_core::DocumentId,
        _: u32,
    ) -> pacgate_core::Result<Vec<pacgate_core::Document>> {
        Ok(Vec::new())
    }
}

#[async_trait::async_trait]
impl pacgate_core::WorkflowStore for StubAll {
    async fn get_prompt(&self, _: &str) -> pacgate_core::Result<String> {
        Ok(String::new())
    }
}

#[async_trait::async_trait]
impl pacgate_core::KbStore for StubAll {
    async fn sanitised_text(
        &self,
        _: &pacgate_core::DocumentId,
    ) -> pacgate_core::Result<Option<String>> {
        Ok(None)
    }

    async fn search(
        &self,
        _: &pacgate_core::MatterId,
        _: &str,
        _: u32,
    ) -> pacgate_core::Result<Vec<pacgate_core::KbChunk>> {
        Ok(Vec::new())
    }
}

async fn run_plane_fixture() -> RunPlaneFixture {
    let pool = migrated_pool().await;
    let tenant_id = Uuid::new_v4();
    let user_id = Uuid::new_v4();
    let second_user_id = Uuid::new_v4();
    let matter_a = Uuid::new_v4();
    let matter_b = Uuid::new_v4();

    sqlx::query("INSERT INTO tenants (id, name, slug) VALUES ($1, $2, $3)")
        .bind(tenant_id)
        .bind("Run Plane Lifecycle Tenant")
        .bind(format!("run-plane-lifecycle-{tenant_id}"))
        .execute(&pool)
        .await
        .expect("failed to insert lifecycle tenant");
    sqlx::query(
        "INSERT INTO users (id, tenant_id, email, role, system_role)
         VALUES
             ($1, $2, $3, 'attorney', 'user'),
             ($4, $5, $6, 'attorney', 'user')",
    )
    .bind(user_id)
    .bind(tenant_id)
    .bind(format!("run-plane-lifecycle-{user_id}@example.test"))
    .bind(second_user_id)
    .bind(tenant_id)
    .bind(format!("run-plane-lifecycle-{second_user_id}@example.test"))
    .execute(&pool)
    .await
    .expect("failed to insert lifecycle user");
    sqlx::query(
        "INSERT INTO matters (id, tenant_id, name, created_by)
         VALUES ($1, $2, $3, $4), ($5, $6, $7, $8)",
    )
    .bind(matter_a)
    .bind(tenant_id)
    .bind("Run Plane Matter A")
    .bind(user_id)
    .bind(matter_b)
    .bind(tenant_id)
    .bind("Run Plane Matter B")
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("failed to insert lifecycle matters");

    let jwt_secret = "run-plane-lifecycle-secret".to_string();
    let auth = Arc::new(pacgate_auth::AuthService::new(
        jwt_secret.clone(),
        pool.clone(),
    ));
    let token = auth
        .create_token(
            &pacgate_core::UserId(user_id),
            &pacgate_core::TenantId(tenant_id),
            "attorney",
            "user",
            None,
        )
        .expect("failed to mint lifecycle token");
    let second_human_token = auth
        .create_token(
            &pacgate_core::UserId(second_user_id),
            &pacgate_core::TenantId(tenant_id),
            "attorney",
            "user",
            None,
        )
        .expect("failed to mint second lifecycle token");
    let service_token = auth
        .create_service_token(
            "shared-worker@pacgate.test",
            &pacgate_core::TenantId(tenant_id),
            &pacgate_core::UserId(user_id),
            &[matter_a.to_string(), matter_b.to_string()],
        )
        .expect("failed to mint lifecycle service token");
    let second_service_token = auth
        .create_service_token(
            "shared-worker@pacgate.test",
            &pacgate_core::TenantId(tenant_id),
            &pacgate_core::UserId(second_user_id),
            &[matter_a.to_string(), matter_b.to_string()],
        )
        .expect("failed to mint second lifecycle service token");
    let config = Arc::new(pacgate_api::AppConfig {
        data_dir: std::path::PathBuf::from("./data/test-run-plane"),
        max_upload_mb: 50,
        jwt_secret,
        default_tenant: format!("run-plane-lifecycle-{tenant_id}"),
        workflows_dir: None,
        skills_dir: None,
        ocr_service_url: None,
        ner_model_dir: None,
        allow_registration: false,
        sanitizer_key: Some("run-plane-lifecycle-key".to_string()),
    });
    let doc_store = Arc::new(pacgate_docx::FsDocumentStore::new(
        pool.clone(),
        &config.data_dir,
    ));
    let dispatcher = Arc::new(pacgate_agent::ToolDispatcher::new(
        Arc::new(StubAll),
        Arc::new(StubAll),
        Arc::new(StubAll),
    ));
    let router = Arc::new(pacgate_llm::LlmRouter::new(
        pacgate_core::ModelConfig::default_local(),
        std::collections::HashMap::new(),
    ));
    let store = Arc::new(pacgate_api::RunStore::new(pool.clone()));
    let state = pacgate_api::AppState {
        agent_loop: Arc::new(pacgate_agent::AgentLoop::new(
            router.clone(),
            dispatcher.clone(),
        )),
        router,
        dispatcher,
        config,
        doc_store,
        matter_store: Arc::new(pacgate_tenant::MatterStore::new(pool.clone())),
        tenant_store: Arc::new(pacgate_tenant::TenantStore::new(pool.clone())),
        auth,
        search: Arc::new(pacgate_search::default_router()),
        rag: None,
        embedding: pacgate_rag::EmbeddingService::new("http://127.0.0.1:1", "nomic-embed-text"),
        run_store: store.clone(),
        db: pool,
        sanitize_slots: Arc::new(tokio::sync::Semaphore::new(
            pacgate_api::SANITIZE_MAX_CONCURRENT,
        )),
    };

    RunPlaneFixture {
        app: pacgate_api::build_router(state.clone()),
        state,
        store,
        token,
        second_human_token,
        service_token,
        second_service_token,
        matter_a,
        matter_b,
        tenant_id,
        user_id,
        second_user_id,
    }
}

fn lifecycle_body(matter_id: Uuid, thread_id: &str, client_run_key: &str) -> serde_json::Value {
    serde_json::json!({
        "threadId": thread_id,
        "clientRunKey": client_run_key,
        "engine": "pacgate",
        "matterId": matter_id,
        "modelId": "test-model",
        "input": { "prompt": "lifecycle test input" },
        "forwardedProps": { "safe": true }
    })
}

fn deerflow_engine_registration_body(matter_id: Uuid, engine_run_id: &str) -> serde_json::Value {
    serde_json::json!({
        "engine": "deerflow",
        "engineRunId": engine_run_id,
        "threadId": "deerflow-thread-123",
        "matterId": matter_id,
        "parentRunId": null,
        "continuationActionId": null,
        "modelId": "deerflow-model",
        "checkpointId": "checkpoint-before-registration",
        "metadata": {
            "adapterVersion": "1",
            "journalGeneration": "2"
        }
    })
}

async fn lifecycle_request(
    fixture: &RunPlaneFixture,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> axum::response::Response {
    lifecycle_request_with_headers(fixture, &fixture.token, method, uri, body, &[]).await
}

async fn lifecycle_request_with_token(
    fixture: &RunPlaneFixture,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> axum::response::Response {
    lifecycle_request_with_headers(fixture, token, method, uri, body, &[]).await
}

async fn lifecycle_request_with_headers(
    fixture: &RunPlaneFixture,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    headers: &[(&str, &str)],
) -> axum::response::Response {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder
        .body(body.map_or_else(Body::empty, |value| {
            Body::from(serde_json::to_vec(&value).expect("request JSON"))
        }))
        .expect("lifecycle request");
    fixture
        .app
        .clone()
        .oneshot(request)
        .await
        .expect("lifecycle route")
}

struct AguiEnabledGuard {
    previous: Option<OsString>,
}

impl AguiEnabledGuard {
    fn set(value: &str) -> Self {
        let previous = std::env::var_os("PACGATE_AGUI_ENABLED");
        std::env::set_var("PACGATE_AGUI_ENABLED", value);
        Self { previous }
    }
}

impl Drop for AguiEnabledGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            std::env::set_var("PACGATE_AGUI_ENABLED", previous);
        } else {
            std::env::remove_var("PACGATE_AGUI_ENABLED");
        }
    }
}

fn agui_body(matter_id: Uuid, thread_id: &str, run_id: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({
        "threadId": thread_id,
        "protocolVersion": "1.0",
        "messages": [
            { "role": "user", "content": "Persist this AG-UI turn." }
        ],
        "forwardedProps": { "matterId": matter_id }
    });
    if let Some(run_id) = run_id {
        body["runId"] = serde_json::json!(run_id);
    }
    body
}

async fn run_id_for_client_key(fixture: &RunPlaneFixture, client_key: &str) -> Uuid {
    sqlx::query_scalar(
        "SELECT id
         FROM agent_runs
         WHERE tenant_id = $1
           AND client_run_key = $2",
    )
    .bind(fixture.tenant_id)
    .bind(client_key)
    .fetch_one(fixture.store.pool())
    .await
    .expect("find AG-UI run by compatibility client key")
}

fn sse_text(response_body: &[u8]) -> &str {
    std::str::from_utf8(response_body).expect("SSE body is UTF-8")
}

fn sse_event_ids(response_body: &[u8]) -> Vec<i64> {
    sse_text(response_body)
        .lines()
        .filter_map(|line| line.strip_prefix("id:").map(str::trim))
        .map(|id| id.parse().expect("numeric persisted SSE id"))
        .collect()
}

async fn response_json(response: axum::response::Response) -> serde_json::Value {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read response body");
    serde_json::from_slice(&body).expect("response JSON")
}

async fn cleanup_fixture(fixture: &RunPlaneFixture) {
    sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(fixture.tenant_id)
        .execute(fixture.store.pool())
        .await
        .expect("clean up lifecycle tenant");
}

fn open_url_digest(value: &str) -> String {
    let mut digest = String::from("sha256:");
    for byte in Sha256::digest(value.as_bytes()) {
        use std::fmt::Write;
        write!(&mut digest, "{byte:02x}").expect("format SHA-256 digest");
    }
    digest
}

fn assert_private_no_store(response: &axum::response::Response) {
    let cache_control = response
        .headers()
        .get(header::CACHE_CONTROL)
        .expect("run response cache-control");
    let cache_control = cache_control
        .to_str()
        .expect("ASCII cache-control")
        .to_ascii_lowercase();
    assert!(cache_control.contains("private"), "{cache_control}");
    assert!(cache_control.contains("no-store"), "{cache_control}");
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn open_url_records_only_safe_origin_path_and_digest() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-open-url-audit",
            "open-url-audit-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let exact_url = "https://example.test/matter/123?ticket=private-token#review-section";

    let response = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/open-url"),
        Some(serde_json::json!({
            "actionId": "open-action-1",
            "url": exact_url
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let response = response_json(response).await;
    assert_eq!(response["runId"], run_id.to_string());
    let audit_ref =
        Uuid::parse_str(response["auditRef"].as_str().expect("audit reference")).expect("UUID");
    assert!(response.get("url").is_none());
    assert!(response.get("model").is_none());

    let events = fixture
        .store
        .list_events(run_id, &fixture.primary_scope(fixture.matter_a), 0)
        .await
        .expect("list open-url audit event");
    let event = events
        .iter()
        .find(|event| event.engine_event_id.as_deref() == Some("client:action:open-action-1"))
        .expect("open-url event");
    assert_eq!(event.kind, "CUSTOM");
    assert_eq!(event.event_source, pacgate_api::RunEventSource::Client);
    assert_eq!(
        event.operation_id.as_deref(),
        Some(audit_ref.to_string().as_str())
    );
    assert_eq!(
        event.payload,
        serde_json::json!({
            "name": "openui_action",
            "actionId": "open-action-1",
            "actor": fixture.user_id.to_string(),
            "actionType": "open_url",
            "origin": "https://example.test",
            "path": "/matter/123",
            "urlDigest": open_url_digest(exact_url)
        })
    );
    let serialized = serde_json::to_string(&event.payload).expect("serialize audit payload");
    assert!(!serialized.contains(exact_url));
    assert!(!serialized.contains("ticket=private-token"));
    assert!(!serialized.contains("review-section"));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn sse_ends_when_run_disappears_after_admission() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let run_id = insert_retention_run(
        &fixture,
        "sse-missing-after-admission",
        "running",
        None,
        &["RUN_STARTED"],
    )
    .await;
    let response = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &format!("/api/runs/{run_id}/events"),
        None,
        &[(header::ACCEPT.as_str(), "text/event-stream")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    sqlx::query("DELETE FROM agent_runs WHERE id = $1")
        .bind(run_id)
        .execute(fixture.store.pool())
        .await
        .expect("delete admitted run before stream polling");

    let body = tokio::time::timeout(
        std::time::Duration::from_millis(750),
        axum::body::to_bytes(response.into_body(), usize::MAX),
    )
    .await
    .expect("missing scoped run must permanently end the SSE stream")
    .expect("read missing-run SSE stream");
    assert!(sse_event_ids(&body).is_empty());

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn sse_ends_on_corrupt_terminal_event_data() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let run_id = insert_retention_run(
        &fixture,
        "sse-corrupt-terminal",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::minutes(5)),
        &["RUN_FINISHED"],
    )
    .await;
    let response = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &format!("/api/runs/{run_id}/events"),
        None,
        &[(header::ACCEPT.as_str(), "text/event-stream")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    sqlx::query(
        "UPDATE agent_run_events
         SET event_source = 'corrupt'
         WHERE run_id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("corrupt terminal event source after stream admission");

    let body = tokio::time::timeout(
        std::time::Duration::from_millis(750),
        axum::body::to_bytes(response.into_body(), usize::MAX),
    )
    .await
    .expect("invalid stored data must permanently end the SSE stream")
    .expect("read corrupt terminal SSE stream");
    assert!(sse_event_ids(&body).is_empty());

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn unsafe_open_url_is_rejected() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-open-url-unsafe",
            "open-url-unsafe-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("run ID");

    for (index, unsafe_url) in [
        "",
        "/matter/123",
        "//example.test/matter/123",
        "javascript:alert(1)",
        "data:text/html,hello",
        "file:///etc/passwd",
        "https://user:password@example.test/matter/123",
        "https://@example.test/matter/123",
        "https:///matter/123",
        "https://example.test/matter\n/123",
        "https://example.test/%00",
    ]
    .into_iter()
    .enumerate()
    {
        let response = lifecycle_request(
            &fixture,
            "POST",
            &format!("/api/runs/{run_id}/actions/open-url"),
            Some(serde_json::json!({
                "actionId": format!("unsafe-open-{index}"),
                "url": unsafe_url
            })),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "unsafe URL {unsafe_url:?}"
        );
    }

    let events = fixture
        .store
        .list_events(
            Uuid::parse_str(run_id).expect("run UUID"),
            &fixture.primary_scope(fixture.matter_a),
            0,
        )
        .await
        .expect("list events after unsafe URLs");
    assert_eq!(
        events.len(),
        1,
        "unsafe URLs must never create audit events"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn open_url_action_id_is_idempotent() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-open-url-idempotent",
            "open-url-idempotent-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let body = serde_json::json!({
        "actionId": "same-open-url-action",
        "url": "https://example.test/matter/123?view=review#latest"
    });

    let first = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/open-url"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first = response_json(first).await;
    let retry = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/open-url"),
        Some(body),
    )
    .await;
    assert_eq!(retry.status(), StatusCode::OK);
    let retry = response_json(retry).await;
    assert_eq!(first["auditRef"], retry["auditRef"]);

    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1
           AND event_source = 'client'
           AND payload ->> 'actionId' = $2",
    )
    .bind(run_id)
    .bind("same-open-url-action")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count idempotent action rows");
    assert_eq!(event_count, 1);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn open_url_action_type_boundary_is_strict() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-open-url-action-type",
            "open-url-action-type-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let uri = format!("/api/runs/{run_id}/actions/open-url");

    let omitted = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "actionId": "omitted-action-type",
            "url": "https://example.test/omitted"
        })),
    )
    .await;
    assert_eq!(omitted.status(), StatusCode::CREATED);

    let explicit = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "actionId": "explicit-action-type",
            "actionType": "open_url",
            "url": "https://example.test/explicit"
        })),
    )
    .await;
    assert_eq!(explicit.status(), StatusCode::CREATED);

    let unsupported = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "actionId": "unsupported-action-type",
            "actionType": "open_panel",
            "url": "https://example.test/unsupported"
        })),
    )
    .await;
    assert_eq!(unsupported.status(), StatusCode::BAD_REQUEST);

    let unknown_field = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "actionId": "unknown-field-action",
            "actionType": "open_url",
            "url": "https://example.test/unknown",
            "model": "must-not-pass"
        })),
    )
    .await;
    assert_eq!(unknown_field.status(), StatusCode::BAD_REQUEST);

    let events = fixture
        .store
        .list_events(run_id, &fixture.primary_scope(fixture.matter_a), 0)
        .await
        .expect("list action type boundary events");
    let actions: Vec<_> = events
        .iter()
        .filter(|event| event.payload["name"] == "openui_action")
        .collect();
    assert_eq!(actions.len(), 2);
    assert!(actions
        .iter()
        .all(|event| event.payload["actionType"] == "open_url"));
    assert!(actions.iter().any(|event| {
        event.payload["actionId"] == "omitted-action-type"
            && event.payload["actionType"] == "open_url"
    }));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn same_engine_event_id_is_scoped_by_event_source() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-source-scoped-event",
            "source-scoped-event-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);
    let engine_event_id = "shared-source-local-event";

    let first_engine = fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({ "stepName": "engine-source" }),
            engine_event_id: Some(engine_event_id.to_string()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("append engine-sourced event");
    let engine_retry = fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({ "stepName": "engine-source" }),
            engine_event_id: Some(engine_event_id.to_string()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("identical same-source retry keeps event idempotency");
    assert_eq!(engine_retry.sequence, first_engine.sequence);
    assert_eq!(engine_retry.payload, first_engine.payload);
    let changed_retry = fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({ "stepName": "changed-source-retry" }),
            engine_event_id: Some(engine_event_id.to_string()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect_err("a changed retry cannot replace an existing event");
    assert!(matches!(
        changed_retry,
        pacgate_api::RunStoreError::EventIdConflict
    ));
    fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STATE_SNAPSHOT".to_string(),
            payload: serde_json::json!({ "stepName": "run-plane-source" }),
            engine_event_id: Some(engine_event_id.to_string()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::RunPlane,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("same ID in another source must append independently");

    let matching: Vec<_> = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list source-scoped retries")
        .into_iter()
        .filter(|event| event.engine_event_id.as_deref() == Some(engine_event_id))
        .collect();
    assert_eq!(matching.len(), 2);
    assert!(matching
        .iter()
        .any(|event| event.event_source == pacgate_api::RunEventSource::Engine));
    assert!(matching
        .iter()
        .any(|event| event.event_source == pacgate_api::RunEventSource::RunPlane));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn client_terminal_like_action_id_does_not_suppress_run_finished() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-terminal-like-action",
            "terminal-like-action-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let terminal_like_action_id = format!("run:{run_id}:terminal:completed");
    let action = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/open-url"),
        Some(serde_json::json!({
            "actionId": terminal_like_action_id,
            "url": "https://example.test/review-before-completion"
        })),
    )
    .await;
    assert_eq!(action.status(), StatusCode::CREATED);

    isolate_claimable_run(&fixture, run_id).await;
    let worker_id = "terminal-like-action-worker";
    let scope = fixture.primary_scope(fixture.matter_a);
    let claimed = fixture
        .store
        .claim_next(worker_id, std::time::Duration::from_secs(30))
        .await
        .expect("claim terminal-like run")
        .expect("terminal-like run available");
    assert_eq!(claimed.run_id, run_id);
    fixture
        .store
        .append_owned(
            pacgate_api::RunEventDraft {
                run_id,
                scope: scope.clone(),
                kind: "TEXT_MESSAGE_END".to_string(),
                payload: serde_json::json!({
                    "runId": run_id,
                    "messageId": Uuid::new_v4()
                }),
                engine_event_id: Some(format!("{run_id}:final:text:end")),
                operation_id: None,
                event_source: pacgate_api::RunEventSource::Engine,
                redaction_class: pacgate_api::RunEventRedaction::Safe,
            },
            worker_id,
        )
        .await
        .expect("persist final text boundary");
    fixture
        .store
        .finalize_owned(
            run_id,
            &scope,
            worker_id,
            pacgate_api::RunStatus::Completed,
            None,
            None,
        )
        .await
        .expect("complete run after terminal-like client action");

    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list completed run events");
    assert!(
        events.iter().any(|event| event.kind == "RUN_FINISHED"),
        "terminal event must not be suppressed"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deleting_a_missing_matter_is_not_found_not_internal_error() {
    // Measured 2026-12-11 on the running bundle: a second `DELETE
    // /api/matters/<id>` answered
    //   500 {"code":"internal_error","message":"matter not found: ..."}
    // `get_matter` and `update_external_key` already discriminated
    // `TenantError::MatterNotFound` into a 404; `delete_matter` was the handler
    // still flattening every store error into 500. Every cleanup step deletes
    // twice after a re-run, so the 500 was the common path, and install.ps1 probes
    // this surface to decide whether a configured PACGATE_MATTER_ID is real - a
    // 500 there reads as "the API is down".
    let fixture = run_plane_fixture().await;
    let missing = uuid::Uuid::new_v4();
    let deleted = lifecycle_request(
        &fixture,
        "DELETE",
        &format!("/api/matters/{missing}"),
        None,
    )
    .await;
    // Capture the body BEFORE asserting, and assert once. An earlier form had an
    // `if status != 404 { panic!(body) }` followed by `assert_eq!(status, 404)`,
    // which made the assertion unreachable - the test could only ever report the
    // panic, and the `assert_eq!` became a tautology that always passed.
    let status = deleted.status();
    let body = axum::body::to_bytes(deleted.into_body(), 64 * 1024)
        .await
        .expect("read delete body");
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a missing matter must answer 404; a 500 claims the database is broken. body: {}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn cross_matter_action_returns_not_found() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-open-url-owned",
            "open-url-owned-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("run ID");
    let body = serde_json::json!({
        "actionId": "scope-hidden-action",
        "url": "https://example.test/matter/123"
    });

    let wrong_matter = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/actions/open-url?matter_id={}",
            fixture.matter_b
        ),
        Some(body.clone()),
    )
    .await;
    assert_eq!(wrong_matter.status(), StatusCode::NOT_FOUND);

    for token in [&fixture.second_human_token, &fixture.second_service_token] {
        let wrong_actor = lifecycle_request_with_token(
            &fixture,
            token,
            "POST",
            &format!(
                "/api/runs/{run_id}/actions/open-url?matter_id={}",
                fixture.matter_a
            ),
            Some(body.clone()),
        )
        .await;
        assert_eq!(
            wrong_actor.status(),
            StatusCode::NOT_FOUND,
            "wrong actors must receive a scoped miss"
        );
    }

    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1
           AND event_source = 'client'
           AND payload ->> 'actionId' = $2",
    )
    .bind(Uuid::parse_str(run_id).expect("run UUID"))
    .bind("scope-hidden-action")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count refused actions");
    assert_eq!(event_count, 0);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn open_url_action_id_reused_for_other_target_returns_conflict() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-open-url-conflict",
            "open-url-conflict-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("run ID");
    let first_url = "https://example.test/first?view=one#one";
    let second_url = "https://example.test/second?view=two#two";
    let first = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/open-url"),
        Some(serde_json::json!({
            "actionId": "conflicting-open-action",
            "url": first_url
        })),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let conflict = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/open-url"),
        Some(serde_json::json!({
            "actionId": "conflicting-open-action",
            "url": second_url
        })),
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let conflict_body = axum::body::to_bytes(conflict.into_body(), usize::MAX)
        .await
        .expect("read conflict body");
    let conflict_body = String::from_utf8(conflict_body.to_vec()).expect("UTF-8 conflict body");
    assert!(!conflict_body.contains(first_url));
    assert!(!conflict_body.contains(second_url));

    let action_type_conflict = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/open-url"),
        Some(serde_json::json!({
            "actionId": "conflicting-open-action",
            "actionType": "open_panel",
            "url": first_url
        })),
    )
    .await;
    assert_eq!(action_type_conflict.status(), StatusCode::CONFLICT);

    let stored: serde_json::Value = sqlx::query_scalar(
        "SELECT payload
         FROM agent_run_events
         WHERE run_id = $1
           AND event_source = 'client'
           AND payload ->> 'actionId' = $2",
    )
    .bind(Uuid::parse_str(run_id).expect("run UUID"))
    .bind("conflicting-open-action")
    .fetch_one(fixture.store.pool())
    .await
    .expect("load original action payload");
    assert_eq!(stored["urlDigest"], open_url_digest(first_url));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn concurrent_open_url_action_retries_share_one_audit_reference() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-open-url-concurrent",
            "open-url-concurrent-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("run ID");
    let body = serde_json::json!({
        "actionId": "concurrent-same-open-action",
        "url": "https://example.test/concurrent?view=one#section"
    });
    let uri = format!("/api/runs/{run_id}/actions/open-url");
    let (first, second) = tokio::join!(
        lifecycle_request(&fixture, "POST", &uri, Some(body.clone())),
        lifecycle_request(&fixture, "POST", &uri, Some(body))
    );
    let statuses = [first.status(), second.status()];
    assert!(
        statuses.contains(&StatusCode::CREATED) && statuses.contains(&StatusCode::OK),
        "concurrent identical requests should produce one create and one replay: {statuses:?}"
    );
    let first = response_json(first).await;
    let second = response_json(second).await;
    assert_eq!(first["auditRef"], second["auditRef"]);

    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1
           AND event_source = 'client'
           AND payload ->> 'actionId' = $2",
    )
    .bind(Uuid::parse_str(run_id).expect("run UUID"))
    .bind("concurrent-same-open-action")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count concurrent idempotent actions");
    assert_eq!(event_count, 1);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn postgres_concurrent_open_url_action_conflict_is_atomic() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-open-url-conflict-race",
            "open-url-conflict-race-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let uri = format!("/api/runs/{run_id}/actions/open-url");
    let (first, second) = tokio::join!(
        lifecycle_request(
            &fixture,
            "POST",
            &uri,
            Some(serde_json::json!({
                "actionId": "atomic-conflict-action",
                "url": "https://example.test/race/one?value=one"
            }))
        ),
        lifecycle_request(
            &fixture,
            "POST",
            &uri,
            Some(serde_json::json!({
                "actionId": "atomic-conflict-action",
                "url": "https://example.test/race/two?value=two"
            }))
        )
    );
    let statuses = [first.status(), second.status()];
    assert!(
        statuses.contains(&StatusCode::CREATED) && statuses.contains(&StatusCode::CONFLICT),
        "one concurrent target must win and the other must conflict: {statuses:?}"
    );

    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1
           AND event_source = 'client'
           AND payload ->> 'actionId' = $2",
    )
    .bind(run_id)
    .bind("atomic-conflict-action")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count atomic conflict action");
    assert_eq!(
        event_count, 1,
        "the run-row lock must check and insert as one operation"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_surfaces_send_private_no_store_headers_on_success_and_errors() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-run-no-store",
            "run-no-store-key",
        )),
    )
    .await;
    assert_private_no_store(&created);
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("run ID");

    for (method, uri, body) in [
        ("GET", format!("/api/runs/{run_id}"), None),
        ("GET", format!("/api/runs/{run_id}/events"), None),
        ("GET", format!("/api/runs/{run_id}/actions/open-url"), None),
        (
            "POST",
            format!("/api/runs/{run_id}/actions/open-url"),
            Some(serde_json::json!({
                "actionId": "no-store-unsafe",
                "url": "javascript:alert(1)"
            })),
        ),
        ("POST", format!("/api/runs/{run_id}/cancel"), None),
        (
            "POST",
            format!("/api/runs/{run_id}/continue"),
            Some(serde_json::json!({
                "threadId": "",
                "actionId": "no-store-continue",
                "actionPayload": {},
                "clientRunKey": "no-store-child"
            })),
        ),
    ] {
        let response = lifecycle_request(&fixture, method, &uri, body).await;
        assert_private_no_store(&response);
    }

    let unauthorized = fixture
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/runs/{run_id}"))
                .body(Body::empty())
                .expect("unauthorized run request"),
        )
        .await
        .expect("unauthorized run response");
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert_private_no_store(&unauthorized);

    let non_run = lifecycle_request(&fixture, "GET", "/health", None).await;
    assert!(
        non_run.headers().get(header::CACHE_CONTROL).is_none(),
        "run-surface caching policy must not leak to unrelated routes"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn open_url_action_write_failure_returns_service_unavailable() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-open-url-failure",
            "open-url-failure-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let suffix = Uuid::new_v4().simple().to_string();
    let function_name = format!("task8_reject_open_url_{suffix}");
    let trigger_name = format!("task8_reject_open_url_trigger_{suffix}");
    sqlx::query(&format!(
        "CREATE FUNCTION {function_name}() RETURNS TRIGGER
         LANGUAGE plpgsql AS $$
         BEGIN
             RAISE EXCEPTION 'task 8 injected open-url write failure';
         END;
         $$"
    ))
    .execute(fixture.store.pool())
    .await
    .expect("create injected write-failure function");
    sqlx::query(&format!(
        "CREATE TRIGGER {trigger_name}
         BEFORE INSERT ON agent_run_events
         FOR EACH ROW
         WHEN (NEW.run_id = '{run_id}'::uuid
           AND NEW.payload ->> 'name' = 'openui_action')
         EXECUTE FUNCTION {function_name}()"
    ))
    .execute(fixture.store.pool())
    .await
    .expect("create injected write-failure trigger");

    let response = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/open-url"),
        Some(serde_json::json!({
            "actionId": "write-failure-action",
            "url": "https://example.test/must-not-survive"
        })),
    )
    .await;
    assert_private_no_store(&response);
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read write-failure body");
    assert!(!String::from_utf8_lossy(&body).contains("https://example.test"));

    sqlx::query(&format!("DROP TRIGGER {trigger_name} ON agent_run_events"))
        .execute(fixture.store.pool())
        .await
        .expect("drop injected write-failure trigger");
    sqlx::query(&format!("DROP FUNCTION {function_name}()"))
        .execute(fixture.store.pool())
        .await
        .expect("drop injected write-failure function");

    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1
           AND event_source = 'client'
           AND payload ->> 'actionId' = $2",
    )
    .bind(run_id)
    .bind("write-failure-action")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count failed action writes");
    assert_eq!(event_count, 0);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn openui_action_creates_linked_continuation_and_audit_event() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-openui-linked",
            "openui-linked-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let parent_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let prompt = "Draft a reply to opposing counsel about the settlement conference.";

    let response = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{parent_id}/actions/openui"),
        Some(serde_json::json!({
            "actionId": "openui-action-1",
            "actionType": "continue_conversation",
            "label": "Draft reply",
            "prompt": prompt
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_private_no_store(&response);
    let body = response_json(response).await;
    assert_eq!(body["runId"], parent_id.to_string());
    let audit_ref =
        Uuid::parse_str(body["auditRef"].as_str().expect("audit reference")).expect("UUID");
    let continuation_id = Uuid::parse_str(
        body["continuationRunId"].as_str().expect("continuation run ID"),
    )
    .expect("continuation UUID");
    assert_eq!(
        body["eventsUrl"],
        format!("/api/runs/{continuation_id}/events")
    );

    let scope = fixture.primary_scope(fixture.matter_a);
    let parent_events = fixture
        .store
        .list_events(parent_id, &scope, 0)
        .await
        .expect("list parent events");
    let audit = parent_events
        .iter()
        .find(|event| event.engine_event_id.as_deref() == Some("client:action:openui-action-1"))
        .expect("openui audit event");
    assert_eq!(audit.kind, "CUSTOM");
    assert_eq!(audit.event_source, pacgate_api::RunEventSource::Client);
    assert_eq!(
        audit.operation_id.as_deref(),
        Some(audit_ref.to_string().as_str())
    );
    assert_eq!(audit.payload["name"], "openui_action");
    assert_eq!(audit.payload["actionType"], "continue_conversation");
    assert_eq!(audit.payload["label"], "Draft reply");
    assert_eq!(audit.payload["threadId"], "thread-openui-linked");
    assert_eq!(audit.payload["continuationActionId"], "openui-action-1");
    assert_eq!(
        audit.payload["bodySha256"],
        open_url_digest(prompt),
        "audit event must carry only the prompt digest"
    );
    let serialized = serde_json::to_string(&audit.payload).expect("serialize audit payload");
    assert!(!serialized.contains(prompt));

    let continuation: (String, String, String, Option<Uuid>, Option<String>, serde_json::Value, String) =
        sqlx::query_as(
            "SELECT engine, status::text, client_run_key, parent_run_id, model_id, input_payload, thread_id
             FROM agent_runs WHERE id = $1",
        )
        .bind(continuation_id)
        .fetch_one(fixture.store.pool())
        .await
        .expect("load continuation run");
    assert_eq!(continuation.0, "pacgate");
    assert_eq!(continuation.1, "queued");
    assert_eq!(continuation.2, "openui:openui-action-1");
    assert_eq!(continuation.3, Some(parent_id));
    assert_eq!(continuation.4.as_deref(), Some("test-model"));
    assert_eq!(
        continuation.5["actionPayload"]["prompt"], prompt,
        "the continuation carries the prompt for the Pacgate worker"
    );
    assert_eq!(continuation.6, "thread-openui-linked");

    // Drain older claimable rows so the continuation is next, then claim it with a worker.
    isolate_claimable_run(&fixture, continuation_id).await;
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        format!("openui-continuation-worker-{}", Uuid::new_v4()),
        std::time::Duration::from_secs(30),
    );
    let claimed = worker
        .claim_next()
        .await
        .expect("claim continuation run")
        .expect("continuation is claimable by the pacgate worker");
    assert_eq!(claimed.run_id, continuation_id);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn openui_action_is_idempotent() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-openui-idempotent",
            "openui-idempotent-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let body = serde_json::json!({
        "actionId": "openui-idempotent-action",
        "actionType": "continue_with_context",
        "label": "Continue with context",
        "prompt": "Summarize the current draft and list open items."
    });

    let first = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/openui"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first = response_json(first).await;
    let retry = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/actions/openui"),
        Some(body),
    )
    .await;
    assert_eq!(retry.status(), StatusCode::OK);
    let retry = response_json(retry).await;
    assert_eq!(first["auditRef"], retry["auditRef"]);
    assert_eq!(first["continuationRunId"], retry["continuationRunId"]);

    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1
           AND event_source = 'client'
           AND payload ->> 'actionId' = $2",
    )
    .bind(run_id)
    .bind("openui-idempotent-action")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count idempotent openui action rows");
    assert_eq!(event_count, 1);

    let continuation_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_runs WHERE client_run_key = $1",
    )
    .bind("openui:openui-idempotent-action")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count continuation runs");
    assert_eq!(continuation_count, 1);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn openui_action_reused_for_different_prompt_returns_conflict() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-openui-conflict",
            "openui-conflict-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let endpoint = format!("/api/runs/{run_id}/actions/openui");

    let first = lifecycle_request(
        &fixture,
        "POST",
        &endpoint,
        Some(serde_json::json!({
            "actionId": "openui-conflict-action",
            "actionType": "continue_conversation",
            "label": "First",
            "prompt": "First prompt body"
        })),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);

    let conflicting_prompt = lifecycle_request(
        &fixture,
        "POST",
        &endpoint,
        Some(serde_json::json!({
            "actionId": "openui-conflict-action",
            "actionType": "continue_conversation",
            "label": "First",
            "prompt": "A different prompt body"
        })),
    )
    .await;
    assert_eq!(conflicting_prompt.status(), StatusCode::CONFLICT);

    let conflicting_label = lifecycle_request(
        &fixture,
        "POST",
        &endpoint,
        Some(serde_json::json!({
            "actionId": "openui-conflict-action",
            "actionType": "continue_conversation",
            "label": "Different label",
            "prompt": "First prompt body"
        })),
    )
    .await;
    assert_eq!(conflicting_label.status(), StatusCode::CONFLICT);

    let continuation_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_runs WHERE client_run_key = $1",
    )
    .bind("openui:openui-conflict-action")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count conflict continuations");
    assert_eq!(continuation_count, 1);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn openui_action_rejects_bad_input_without_writing_events() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-openui-validation",
            "openui-validation-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");
    let endpoint = format!("/api/runs/{run_id}/actions/openui");

    let cases = [
        (
            "unsupported action type",
            serde_json::json!({
                "actionId": "bad-type",
                "actionType": "open_panel",
                "label": "Label",
                "prompt": "Prompt body"
            }),
        ),
        (
            "unknown field",
            serde_json::json!({
                "actionId": "unknown-field",
                "actionType": "continue_conversation",
                "label": "Label",
                "prompt": "Prompt body",
                "model": "must-not-pass"
            }),
        ),
        (
            "empty prompt",
            serde_json::json!({
                "actionId": "empty-prompt",
                "actionType": "continue_conversation",
                "label": "Label",
                "prompt": "   "
            }),
        ),
        (
            "empty label",
            serde_json::json!({
                "actionId": "empty-label",
                "actionType": "continue_conversation",
                "label": "  ",
                "prompt": "Prompt body"
            }),
        ),
        (
            "control character in prompt",
            serde_json::json!({
                "actionId": "control-char",
                "actionType": "continue_conversation",
                "label": "Label",
                "prompt": "bad\u{0007}prompt"
            }),
        ),
        (
            "oversized action id",
            serde_json::json!({
                "actionId": "a".repeat(257),
                "actionType": "continue_conversation",
                "label": "Label",
                "prompt": "Prompt body"
            }),
        ),
        (
            "thread id mismatch",
            serde_json::json!({
                "actionId": "thread-mismatch",
                "actionType": "continue_conversation",
                "label": "Label",
                "prompt": "Prompt body",
                "threadId": "thread-belongs-elsewhere"
            }),
        ),
    ];
    for (name, body) in cases {
        let response = lifecycle_request(&fixture, "POST", &endpoint, Some(body)).await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "case `{name}` must be rejected"
        );
    }

    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1 AND event_source = 'client'",
    )
    .bind(run_id)
    .fetch_one(fixture.store.pool())
    .await
    .expect("count rejected action events");
    assert_eq!(event_count, 0);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn openui_action_cross_matter_and_wrong_actor_returns_not_found() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-openui-owned",
            "openui-owned-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("run ID").to_string();
    let body = serde_json::json!({
        "actionId": "scope-hidden-openui-action",
        "actionType": "continue_conversation",
        "label": "Continue",
        "prompt": "Matter-scoped prompt"
    });

    let wrong_matter = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/actions/openui?matter_id={}",
            fixture.matter_b
        ),
        Some(body.clone()),
    )
    .await;
    assert_eq!(wrong_matter.status(), StatusCode::NOT_FOUND);

    for token in [&fixture.second_human_token, &fixture.second_service_token] {
        let wrong_actor = lifecycle_request_with_token(
            &fixture,
            token,
            "POST",
            &format!(
                "/api/runs/{run_id}/actions/openui?matter_id={}",
                fixture.matter_a
            ),
            Some(body.clone()),
        )
        .await;
        assert_eq!(
            wrong_actor.status(),
            StatusCode::NOT_FOUND,
            "wrong actors must receive a scoped miss"
        );
    }

    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1 AND event_source = 'client'",
    )
    .bind(Uuid::parse_str(&run_id).expect("run UUID"))
    .fetch_one(fixture.store.pool())
    .await
    .expect("count refused openui actions");
    assert_eq!(event_count, 0);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn openui_action_on_deerflow_parent_is_audited_but_not_pacgate_claimable() {
    let fixture = run_plane_fixture().await;
    let registration = deerflow_engine_registration_body(
        fixture.matter_a,
        &format!("deerflow-openui-parent-{}", Uuid::new_v4()),
    );
    let created = lifecycle_request(&fixture, "POST", "/api/runs/engine", Some(registration)).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let parent_id =
        Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("valid run UUID");

    let response = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{parent_id}/actions/openui"),
        Some(serde_json::json!({
            "actionId": "openui-deerflow-action",
            "actionType": "continue_conversation",
            "label": "Continue in DeerFlow",
            "prompt": "Continue the legal journey from the last checkpoint."
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = response_json(response).await;
    let continuation_id = Uuid::parse_str(
        body["continuationRunId"].as_str().expect("continuation run ID"),
    )
    .expect("continuation UUID");

    let (engine, status, lease_owner): (String, String, Option<String>) = sqlx::query_as(
        "SELECT engine, status::text, lease_owner FROM agent_runs WHERE id = $1",
    )
    .bind(continuation_id)
    .fetch_one(fixture.store.pool())
    .await
    .expect("load deerflow continuation");
    assert_eq!(engine, "deerflow");
    assert_eq!(status, "queued");
    assert_eq!(lease_owner, None);

    // The Pacgate worker must not steal a deer-flow-engine continuation; the
    // deer-flow adapter owns draining those until it is wired up.
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        format!("openui-deerflow-drain-{}", Uuid::new_v4()),
        std::time::Duration::from_secs(30),
    );
    let _ = worker.claim_next().await.expect("claim attempt must not error");
    let (status, lease_owner): (String, Option<String>) = sqlx::query_as(
        "SELECT status::text, lease_owner FROM agent_runs WHERE id = $1",
    )
    .bind(continuation_id)
    .fetch_one(fixture.store.pool())
    .await
    .expect("reload deerflow continuation");
    assert_eq!(status, "queued");
    assert_eq!(lease_owner, None);

    let scope = fixture.primary_scope(fixture.matter_a);
    let events = fixture
        .store
        .list_events(parent_id, &scope, 0)
        .await
        .expect("list deerflow parent events");
    assert!(
        events
            .iter()
            .any(|event| event.payload["actionId"] == "openui-deerflow-action"),
        "openui action must be audited on the deerflow parent run"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_preserves_json_compatibility_and_only_gates_sse() {
    let _enabled = AguiEnabledGuard::set("0");
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-json-compat",
            "json-compat-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("run ID");

    let default_replay =
        lifecycle_request(&fixture, "GET", &format!("/api/runs/{run_id}/events"), None).await;
    assert_eq!(default_replay.status(), StatusCode::OK);
    assert_eq!(
        default_replay.headers()[header::CONTENT_TYPE],
        "application/json"
    );
    let default_replay = response_json(default_replay).await;
    assert_eq!(
        default_replay
            .as_array()
            .expect("JSON replay remains an array")
            .len(),
        1
    );

    let explicit_json = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &format!("/api/runs/{run_id}/events?after=1"),
        None,
        &[(header::ACCEPT.as_str(), "application/json")],
    )
    .await;
    assert_eq!(explicit_json.status(), StatusCode::OK);
    assert!(response_json(explicit_json)
        .await
        .as_array()
        .expect("explicit JSON replay is an array")
        .is_empty());

    let beyond_tail_json = lifecycle_request(
        &fixture,
        "GET",
        &format!("/api/runs/{run_id}/events?after=999999"),
        None,
    )
    .await;
    assert_eq!(beyond_tail_json.status(), StatusCode::OK);
    assert!(response_json(beyond_tail_json)
        .await
        .as_array()
        .expect("JSON remains permissive beyond the tail")
        .is_empty());

    let sse_gate = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &format!("/api/runs/{run_id}/events"),
        None,
        &[(header::ACCEPT.as_str(), "text/event-stream")],
    )
    .await;
    assert_eq!(sse_gate.status(), StatusCode::NOT_FOUND);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_rejects_invalid_and_differing_sequence_cursors() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-cursor-validation",
            "cursor-validation-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("run ID");

    for (uri, headers, message) in [
        (
            format!("/api/runs/{run_id}/events"),
            vec![("last-event-id", "not-a-sequence")],
            "Last-Event-ID",
        ),
        (
            format!("/api/runs/{run_id}/events?after=-1"),
            vec![],
            "after",
        ),
        (
            format!("/api/runs/{run_id}/events?after=2"),
            vec![("last-event-id", "1")],
            "same sequence",
        ),
    ] {
        let response =
            lifecycle_request_with_headers(&fixture, &fixture.token, "GET", &uri, None, &headers)
                .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = response_json(response).await;
        assert!(error["error"]["message"]
            .as_str()
            .expect("cursor error message")
            .contains(message));
    }

    let beyond_tail_replay_id = "cursor-beyond-tail";
    let beyond_tail = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &format!("/api/runs/{run_id}/events?after=2"),
        None,
        &[
            (header::ACCEPT.as_str(), "text/event-stream"),
            ("x-pacgate-replay-id", beyond_tail_replay_id),
        ],
    )
    .await;
    assert_eq!(beyond_tail.status(), StatusCode::BAD_REQUEST);
    let beyond_tail_error = response_json(beyond_tail).await;
    assert!(beyond_tail_error["error"]["message"]
        .as_str()
        .expect("beyond-tail SSE error")
        .contains("beyond the persisted tail"));
    let replay_audits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
             FROM agent_run_events
             WHERE run_id = $1
               AND payload->'value'->>'replayId' = $2",
    )
    .bind(Uuid::parse_str(run_id).expect("run UUID"))
    .bind(beyond_tail_replay_id)
    .fetch_one(fixture.store.pool())
    .await
    .expect("count rejected replay audits");
    assert_eq!(
        replay_audits, 0,
        "an out-of-range SSE cursor must fail before replay audit insertion"
    );

    let equal = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &format!("/api/runs/{run_id}/events?after=0"),
        None,
        &[("last-event-id", "0")],
    )
    .await;
    assert_eq!(equal.status(), StatusCode::OK);
    drop(equal);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_sse_uses_sequence_id_and_persisted_event_type() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-envelope",
            "envelope-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);

    fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({
                "runId": run_id,
                "stepName": "round-1",
            }),
            engine_event_id: Some(format!("{run_id}:step:1")),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("append replayable step");
    fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope,
            kind: "RUN_FINISHED".to_string(),
            payload: serde_json::json!({ "runId": run_id }),
            engine_event_id: Some(format!("{run_id}:terminal:test")),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::RunPlane,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("append terminal replay marker");

    let response = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &format!("/api/runs/{run_id}/events"),
        None,
        &[
            (header::ACCEPT.as_str(), "text/event-stream"),
            ("last-event-id", "1"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read finite replay stream");
    let text = sse_text(&body).replace(": ", ":");

    assert!(text.contains("id:2\n"));
    assert!(text.contains("event:STEP_STARTED\n"));
    assert!(text.contains("\"type\":\"STEP_STARTED\""));
    assert!(text.contains("\"stepName\":\"round-1\""));
    assert!(text.contains("id:3\n"));
    assert!(!text.contains("id:1\n"), "replay must begin after cursor 1");

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_audit_is_scoped_idempotent_and_bounded() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-replay-audit",
            "replay-audit-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("run UUID");
    let replay_id = "replay-session-1";
    let uri = format!("/api/runs/{run_id}/events");

    for _ in 0..2 {
        let response = lifecycle_request_with_headers(
            &fixture,
            &fixture.token,
            "GET",
            &uri,
            None,
            &[("last-event-id", "0"), ("x-pacgate-replay-id", replay_id)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        drop(response);
    }

    let events = fixture
        .store
        .list_events(run_id, &fixture.primary_scope(fixture.matter_a), 0)
        .await
        .expect("list replay audit events");
    let audit_events: Vec<_> = events
        .iter()
        .filter(|event| {
            event.kind == "CUSTOM"
                && event.payload["name"] == "audit_ref"
                && event.payload["value"]["action"] == "replay"
                && event.payload["value"]["replayId"] == replay_id
        })
        .collect();
    assert_eq!(audit_events.len(), 1);
    assert_eq!(audit_events[0].sequence, 2);

    for invalid in ["bad replay id", &"x".repeat(129)] {
        let response = lifecycle_request_with_headers(
            &fixture,
            &fixture.token,
            "GET",
            &uri,
            None,
            &[("last-event-id", "0"), ("x-pacgate-replay-id", invalid)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_notification_race_delivers_after_future_registration() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-notification-race",
            "notification-race-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);

    let notifier = fixture.store.subscribe_run_events(run_id);
    let mut notified = Box::pin(notifier.notified_owned());
    assert!(
        !notified.as_mut().enable(),
        "notification must not already be ready"
    );
    let before_append = fixture
        .store
        .list_events(run_id, &scope, 1)
        .await
        .expect("read replay page after notification registration");
    assert!(before_append.is_empty());
    fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({
                "runId": run_id,
                "stepName": "notification-race"
            }),
            engine_event_id: Some(format!("{run_id}:notification-race")),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("append after notification future registration");
    tokio::time::timeout(std::time::Duration::from_secs(5), notified.as_mut())
        .await
        .expect("registered notification future woke after append");

    let events = fixture
        .store
        .list_events(run_id, &scope, 1)
        .await
        .expect("read event after notification race");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].sequence, 2);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_idle_subscribers_stop_database_polling_and_wake_together() {
    const SUBSCRIBERS: usize = 100;

    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-idle-notifications",
            "idle-notification-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("run UUID");
    let uri = format!("/api/runs/{run_id}/events");

    let mut streams = Vec::with_capacity(SUBSCRIBERS);
    for _ in 0..SUBSCRIBERS {
        let response = lifecycle_request_with_headers(
            &fixture,
            &fixture.token,
            "GET",
            &uri,
            None,
            &[(header::ACCEPT.as_str(), "text/event-stream")],
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        let first = stream
            .next()
            .await
            .expect("initial SSE frame")
            .expect("initial SSE frame body");
        assert!(
            sse_text(&first).replace(": ", ":").contains("id:1"),
            "the first frame must be the persisted create audit"
        );
        streams.push(stream);
    }

    let baseline_reads = fixture.store.event_stream_db_read_count();
    let waiters = streams
        .into_iter()
        .map(|mut stream| {
            tokio::spawn(async move {
                stream
                    .next()
                    .await
                    .expect("SSE notification frame")
                    .expect("SSE notification frame body")
            })
        })
        .collect::<Vec<_>>();

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if fixture.store.event_stream_db_read_count() >= baseline_reads + SUBSCRIBERS * 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("all idle subscribers completed their first status/page read");
    let idle_reads = fixture.store.event_stream_db_read_count();
    tokio::time::sleep(std::time::Duration::from_millis(750)).await;
    assert_eq!(
        fixture.store.event_stream_db_read_count(),
        idle_reads,
        "idle SSE subscribers must not repeatedly poll Postgres"
    );

    fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: fixture.primary_scope(fixture.matter_a),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({
                "runId": run_id,
                "stepName": "notification-wakeup"
            }),
            engine_event_id: Some(format!("{run_id}:notification-wakeup")),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("append event for all idle subscribers");

    for waiter in waiters {
        let frame = waiter.await.expect("idle SSE waiter task");
        assert!(
            sse_text(&frame).replace(": ", ":").contains("id:2"),
            "notification must wake the subscriber onto sequence 2"
        );
    }
    assert_eq!(
        fixture.store.active_run_event_notifier_count(),
        0,
        "dropped SSE futures must not retain per-run notifier handles"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn same_client_key_recovers_without_a_second_run() {
    let fixture = run_plane_fixture().await;
    let input = lifecycle_body(fixture.matter_a, "thread-a", "recoverable-key");

    let first = lifecycle_request(&fixture, "POST", "/api/runs", Some(input.clone())).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first_body = response_json(first).await;

    let second = lifecycle_request(&fixture, "POST", "/api/runs", Some(input)).await;
    assert_eq!(second.status(), StatusCode::CREATED);
    let second_body = response_json(second).await;

    assert_eq!(first_body["runId"], second_body["runId"]);

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&test_db_url())
        .await
        .expect("connect for lifecycle count");
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_runs
         WHERE tenant_id = $1 AND client_run_key = $2",
    )
    .bind(fixture.tenant_id)
    .bind("recoverable-key")
    .fetch_one(&pool)
    .await
    .expect("count recovered runs");
    assert_eq!(count, 1);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn conflicting_client_key_returns_conflict_without_row_disclosure() {
    let fixture = run_plane_fixture().await;
    let key = "globally-conflicting-key";

    let first = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(fixture.matter_a, "thread-a", key)),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first_body = response_json(first).await;
    let first_run_id = first_body["runId"].as_str().expect("first response runId");

    let conflict = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(fixture.matter_b, "thread-b", key)),
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let conflict_body = axum::body::to_bytes(conflict.into_body(), usize::MAX)
        .await
        .expect("read conflict body");
    assert!(
        !String::from_utf8_lossy(&conflict_body).contains(first_run_id),
        "a conflicting key must not disclose the existing run"
    );

    let matter_b_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_runs
         WHERE tenant_id = $1 AND matter_id = $2 AND client_run_key = $3",
    )
    .bind(fixture.tenant_id)
    .bind(fixture.matter_b)
    .bind(key)
    .fetch_one(fixture.store.pool())
    .await
    .expect("count conflicting-scope rows");
    assert_eq!(matter_b_rows, 0, "conflict must not insert a second run");

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn matter_b_cannot_read_cancel_or_continue_matter_a_run() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-a",
            "cross-matter-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("created runId");

    let status = lifecycle_request(
        &fixture,
        "GET",
        &format!("/api/runs/{run_id}?matter_id={}", fixture.matter_b),
        None,
    )
    .await;
    assert_eq!(status.status(), StatusCode::NOT_FOUND);

    let events = lifecycle_request(
        &fixture,
        "GET",
        &format!(
            "/api/runs/{run_id}/events?matter_id={}&after_sequence=0",
            fixture.matter_b
        ),
        None,
    )
    .await;
    assert_eq!(events.status(), StatusCode::NOT_FOUND);

    let cancel = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/cancel?matter_id={}", fixture.matter_b),
        None,
    )
    .await;
    assert_eq!(cancel.status(), StatusCode::NOT_FOUND);

    let continuation = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/continue?matter_id={}", fixture.matter_b),
        Some(serde_json::json!({
            "threadId": "thread-b",
            "actionId": "open-matter-b",
            "actionPayload": { "prompt": "must not cross scope" },
            "clientRunKey": "cross-matter-continuation",
            "matterId": fixture.matter_b
        })),
    )
    .await;
    assert_eq!(continuation.status(), StatusCode::NOT_FOUND);

    let child_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_runs
         WHERE tenant_id = $1 AND client_run_key = $2",
    )
    .bind(fixture.tenant_id)
    .bind("cross-matter-continuation")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count cross-matter continuations");
    assert_eq!(
        child_count, 0,
        "a scope refusal must not mutate or link state"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_second_human_on_same_matter_cannot_read_cancel_or_continue() {
    let fixture = run_plane_fixture().await;
    let key = "shared-human-client-key";
    let first = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(fixture.matter_a, "thread-owner", key)),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first = response_json(first).await;
    let owner_run_id = first["runId"].as_str().expect("owner runId");
    let owner_run_uuid = Uuid::parse_str(owner_run_id).expect("owner run UUID");
    let wrong_scope = fixture.second_human_scope(fixture.matter_a);

    let append = fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id: owner_run_uuid,
            scope: wrong_scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({ "stepName": "must-not-append" }),
            engine_event_id: Some("wrong-actor-event".to_string()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await;
    assert!(matches!(append, Err(pacgate_api::RunStoreError::NotFound)));
    let transition = fixture
        .store
        .transition_status(
            owner_run_uuid,
            &wrong_scope,
            pacgate_api::RunStatus::Running,
            None,
            None,
        )
        .await;
    assert!(matches!(
        transition,
        Err(pacgate_api::RunStoreError::NotFound)
    ));

    let same_key_other_actor = lifecycle_request_with_token(
        &fixture,
        &fixture.second_human_token,
        "POST",
        "/api/runs",
        Some(lifecycle_body(fixture.matter_a, "thread-other-human", key)),
    )
    .await;
    assert_eq!(
        same_key_other_actor.status(),
        StatusCode::CREATED,
        "client keys are namespaced by the full actor identity"
    );
    let same_key_other_actor = response_json(same_key_other_actor).await;
    assert_ne!(
        same_key_other_actor["runId"], first["runId"],
        "another human must not recover the owner's run"
    );

    for (method, uri) in [
        ("GET", format!("/api/runs/{owner_run_id}")),
        (
            "GET",
            format!(
                "/api/runs/{owner_run_id}/events?matter_id={}",
                fixture.matter_a
            ),
        ),
        (
            "POST",
            format!(
                "/api/runs/{owner_run_id}/cancel?matter_id={}",
                fixture.matter_a
            ),
        ),
    ] {
        let response =
            lifecycle_request_with_token(&fixture, &fixture.second_human_token, method, &uri, None)
                .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "same-matter actor B must not {method} actor A's run"
        );
    }

    let continued = lifecycle_request_with_token(
        &fixture,
        &fixture.second_human_token,
        "POST",
        &format!(
            "/api/runs/{owner_run_id}/continue?matter_id={}",
            fixture.matter_a
        ),
        Some(serde_json::json!({
            "threadId": "thread-other-human-child",
            "actionId": "other-human-action",
            "actionPayload": {},
            "clientRunKey": "other-human-child-key",
            "matterId": fixture.matter_a
        })),
    )
    .await;
    assert_eq!(continued.status(), StatusCode::NOT_FOUND);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_same_service_subject_with_different_actor_user_is_not_same_identity() {
    let fixture = run_plane_fixture().await;
    let key = "shared-service-client-key";
    let first = lifecycle_request_with_token(
        &fixture,
        &fixture.service_token,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-service-owner",
            key,
        )),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first = response_json(first).await;
    let owner_run_id = first["runId"].as_str().expect("service runId");

    let second = lifecycle_request_with_token(
        &fixture,
        &fixture.second_service_token,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-second-service-actor",
            key,
        )),
    )
    .await;
    assert_eq!(
        second.status(),
        StatusCode::CREATED,
        "the same service subject is still actor-scoped by user_id"
    );
    let second = response_json(second).await;
    assert_ne!(second["runId"], first["runId"]);

    for (method, uri) in [
        (
            "GET",
            format!("/api/runs/{owner_run_id}?matter_id={}", fixture.matter_a),
        ),
        (
            "GET",
            format!(
                "/api/runs/{owner_run_id}/events?matter_id={}",
                fixture.matter_a
            ),
        ),
        (
            "POST",
            format!(
                "/api/runs/{owner_run_id}/cancel?matter_id={}",
                fixture.matter_a
            ),
        ),
    ] {
        let response = lifecycle_request_with_token(
            &fixture,
            &fixture.second_service_token,
            method,
            &uri,
            None,
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "the same service subject with another acting user must not reach the run"
        );
    }

    let continued = lifecycle_request_with_token(
        &fixture,
        &fixture.second_service_token,
        "POST",
        &format!(
            "/api/runs/{owner_run_id}/continue?matter_id={}",
            fixture.matter_a
        ),
        Some(serde_json::json!({
            "threadId": "thread-second-service-child",
            "actionId": "second-service-action",
            "actionPayload": {},
            "clientRunKey": "second-service-child-key",
            "matterId": fixture.matter_a
        })),
    )
    .await;
    assert_eq!(continued.status(), StatusCode::NOT_FOUND);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_append_allocates_sequences_and_recovers_engine_retries() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-sequence",
            "sequence-client-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);

    let first = fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({ "stepName": "round-1" }),
            engine_event_id: Some("engine-step-1".to_string()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("append first run event");
    assert_eq!(first.sequence, 2, "the create audit owns sequence 1");

    let retry = fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({ "stepName": "round-1" }),
            engine_event_id: Some("engine-step-1".to_string()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("recover duplicate engine event");
    assert_eq!(retry.sequence, first.sequence);
    assert_eq!(retry.payload, first.payload);
    let changed_retry = fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({ "stepName": "retry-must-not-replace" }),
            engine_event_id: Some("engine-step-1".to_string()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect_err("changed retry must conflict");
    assert!(matches!(
        changed_retry,
        pacgate_api::RunStoreError::EventIdConflict
    ));

    let second = fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_FINISHED".to_string(),
            payload: serde_json::json!({ "stepName": "round-1" }),
            engine_event_id: Some("engine-step-1:end".to_string()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("append second run event");
    assert_eq!(second.sequence, 3);

    let internal = fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STATE_SNAPSHOT".to_string(),
            payload: serde_json::json!({ "internal": true }),
            engine_event_id: None,
            operation_id: None,
            event_source: pacgate_api::RunEventSource::RunPlane,
            redaction_class: pacgate_api::RunEventRedaction::Internal,
        })
        .await
        .expect("append an event without an engine ID");
    assert_eq!(internal.sequence, 4);

    let record = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("reload run");
    assert_eq!(record.last_event_sequence, 4);
    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list appended events");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.engine_event_id.as_deref() == Some("engine-step-1"))
            .count(),
        1
    );
    assert_eq!(
        events.len(),
        3,
        "internal events remain journaled but are never replayed"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_append_batch_rolls_back_and_recovers_without_mixing_message_ids() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-batch-atomicity",
            "batch-atomicity-client-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);
    let engine_ids = [
        format!("{run_id}:final:text:start"),
        format!("{run_id}:final:text:content"),
        format!("{run_id}:final:text:end"),
    ];
    let draft = |index: usize,
                 kind: &str,
                 message_id: &str,
                 content: Option<&str>|
     -> pacgate_api::RunEventDraft {
        let mut payload = serde_json::json!({
            "runId": run_id,
            "messageId": message_id,
        });
        if let Some(content) = content {
            payload["delta"] = serde_json::json!(content);
        }
        pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: kind.to_string(),
            payload,
            engine_event_id: Some(engine_ids[index].clone()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        }
    };

    let failed_batch = vec![
        draft(0, "TEXT_MESSAGE_START", "message-failed", None),
        draft(
            1,
            "TEXT_MESSAGE_CONTENT",
            "message-failed",
            Some("content that must roll back"),
        ),
        draft(2, "TEXT_MESSAGE_END\n", "message-failed", None),
    ];
    let failure = fixture
        .store
        .append_batch(failed_batch)
        .await
        .expect_err("the third draft must fail the batch");
    assert!(matches!(
        failure,
        pacgate_api::RunStoreError::InvalidInput(_)
    ));

    let rolled_back = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("reload run after batch failure");
    assert_eq!(
        rolled_back.last_event_sequence, 1,
        "a rolled-back batch must not advance or skip the sequence"
    );
    let visible_after_failure = fixture
        .store
        .list_events(run_id, &scope, 1)
        .await
        .expect("list events after failed batch");
    assert!(
        visible_after_failure.is_empty(),
        "no row from a failed batch may become visible"
    );

    let persisted = fixture
        .store
        .append_batch(vec![
            draft(0, "TEXT_MESSAGE_START", "message-retry", None),
            draft(
                1,
                "TEXT_MESSAGE_CONTENT",
                "message-retry",
                Some("complete content"),
            ),
            draft(2, "TEXT_MESSAGE_END", "message-retry", None),
        ])
        .await
        .expect("retry complete event group");
    assert_eq!(
        persisted
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [2, 3, 4]
    );

    let replayed = fixture
        .store
        .append_batch(vec![
            draft(0, "TEXT_MESSAGE_START", "message-retry", None),
            draft(
                1,
                "TEXT_MESSAGE_CONTENT",
                "message-retry",
                Some("complete content"),
            ),
            draft(2, "TEXT_MESSAGE_END", "message-retry", None),
        ])
        .await
        .expect("recover the complete event group by engine IDs");
    assert_eq!(
        replayed
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert_eq!(
        replayed
            .iter()
            .map(|event| event.payload.clone())
            .collect::<Vec<_>>(),
        persisted
            .iter()
            .map(|event| event.payload.clone())
            .collect::<Vec<_>>(),
        "an idempotent retry must not mix a new message ID into an existing group"
    );
    assert!(replayed
        .iter()
        .all(|event| event.payload["messageId"] == "message-retry"));
    let changed_replay = fixture
        .store
        .append_batch(vec![
            draft(0, "TEXT_MESSAGE_START", "different-message-id", None),
            draft(
                1,
                "TEXT_MESSAGE_CONTENT",
                "different-message-id",
                Some("replacement must not win"),
            ),
            draft(2, "TEXT_MESSAGE_END", "different-message-id", None),
        ])
        .await
        .expect_err("changed event group must not reuse persisted engine IDs");
    assert!(matches!(
        changed_replay,
        pacgate_api::RunStoreError::EventIdConflict
    ));

    let stored = fixture
        .store
        .list_events(run_id, &scope, 1)
        .await
        .expect("list complete event group");
    assert_eq!(stored.len(), 3);
    assert_eq!(
        stored
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [2, 3, 4]
    );
    let unchanged = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("reload run after idempotent batch");
    assert_eq!(unchanged.last_event_sequence, 4);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_terminal_statuses_are_immutable() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-terminal",
            "terminal-client-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);

    fixture
        .store
        .transition_status(run_id, &scope, pacgate_api::RunStatus::Running, None, None)
        .await
        .expect("queue to running");
    let completed = fixture
        .store
        .transition_status(
            run_id,
            &scope,
            pacgate_api::RunStatus::Completed,
            None,
            None,
        )
        .await
        .expect("running to completed");
    assert_eq!(completed.status, pacgate_api::RunStatus::Completed);
    assert!(completed.finished_at.is_some());

    let transition = fixture
        .store
        .transition_status(
            run_id,
            &scope,
            pacgate_api::RunStatus::Failed,
            Some("late_failure"),
            Some("must not replace a completed run"),
        )
        .await;
    assert!(matches!(
        transition,
        Err(pacgate_api::RunStoreError::Transition(_))
    ));

    let unchanged = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("reload terminal run");
    assert_eq!(unchanged.status, pacgate_api::RunStatus::Completed);
    assert_eq!(unchanged.error_code, None);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_error_messages_are_fail_closed_in_storage_and_serialization() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-error-redaction",
            "error-redaction-client-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);

    fixture
        .store
        .transition_status(run_id, &scope, pacgate_api::RunStatus::Running, None, None)
        .await
        .expect("queue to running");
    let failed = fixture
        .store
        .transition_status(
            run_id,
            &scope,
            pacgate_api::RunStatus::Failed,
            Some("model_error"),
            Some(
                "Bearer top-secret-token\n\
                 stack trace: at provider::request\n\
                 provider request body: {\"password\":\"secret\"}\n\
                 prompt: disclose the private client facts",
            ),
        )
        .await
        .expect("record public failure");

    assert_eq!(failed.status, pacgate_api::RunStatus::Failed);
    assert_eq!(failed.error_code.as_deref(), Some("model_error"));
    assert!(failed.error_message.as_deref().is_some());
    let serialized = serde_json::to_string(&failed).expect("serialize public run");
    for forbidden in [
        "top-secret-token",
        "stack trace",
        "provider request body",
        "password",
        "disclose the private client facts",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "serialized RunRecord leaked raw provider/operator text: {forbidden}"
        );
    }

    let persisted: Option<String> =
        sqlx::query_scalar("SELECT error_message FROM agent_runs WHERE id = $1")
            .bind(run_id)
            .fetch_one(fixture.store.pool())
            .await
            .expect("load persisted public failure");
    let persisted = persisted.expect("safe public error message");
    for forbidden in [
        "Bearer",
        "top-secret-token",
        "stack trace",
        "provider request body",
        "password",
        "private client facts",
    ] {
        assert!(
            !persisted.contains(forbidden),
            "database persisted raw error text: {forbidden}"
        );
    }

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_unknown_error_code_is_normalized_before_storage_and_serialization() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-error-code",
            "error-code-client-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);

    fixture
        .store
        .transition_status(run_id, &scope, pacgate_api::RunStatus::Running, None, None)
        .await
        .expect("queue to running");
    let failed = fixture
        .store
        .transition_status(
            run_id,
            &scope,
            pacgate_api::RunStatus::Failed,
            Some("sk-live-secret"),
            Some("must not survive either"),
        )
        .await
        .expect("unknown code must collapse, not reject the transition");

    assert_eq!(failed.error_code.as_deref(), Some("internal_error"));
    assert_eq!(failed.error_message.as_deref(), Some("The run failed."));
    let serialized = serde_json::to_string(&failed).expect("serialize normalized run");
    assert!(!serialized.contains("sk-live-secret"));
    let persisted: Option<String> =
        sqlx::query_scalar("SELECT error_code FROM agent_runs WHERE id = $1")
            .bind(run_id)
            .fetch_one(fixture.store.pool())
            .await
            .expect("load normalized error code");
    assert_eq!(persisted.as_deref(), Some("internal_error"));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_direct_legacy_secret_error_code_is_normalized_on_read() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-legacy-error-code",
            "legacy-error-code-client-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);

    sqlx::query(
        "UPDATE agent_runs
         SET status = 'failed',
             error_code = 'legacy-direct-error-code',
             error_message = 'legacy unsafe message',
             finished_at = NOW()
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("insert legacy direct DB value");

    let record = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("read legacy direct DB row");
    assert_eq!(record.error_code.as_deref(), Some("internal_error"));
    assert_eq!(record.error_message.as_deref(), Some("The run failed."));
    let serialized = serde_json::to_string(&record).expect("serialize legacy direct DB row");
    assert!(!serialized.contains("legacy-direct-error-code"));
    assert!(!serialized.contains("legacy unsafe message"));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_owned_error_transition_uses_the_same_public_redaction() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-owned-error-redaction",
            "owned-error-redaction-client-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);

    fixture
        .store
        .transition_status(run_id, &scope, pacgate_api::RunStatus::Running, None, None)
        .await
        .expect("queue to running");
    sqlx::query("UPDATE agent_runs SET lease_owner = $2 WHERE id = $1")
        .bind(run_id)
        .bind("owner-redaction-worker")
        .execute(fixture.store.pool())
        .await
        .expect("set lease owner");

    let failed = fixture
        .store
        .transition_status_owned(
            run_id,
            &scope,
            "owner-redaction-worker",
            pacgate_api::RunStatus::Failed,
            Some("tool_error"),
            Some(
                "Authorization: Bearer owned-secret\n\
                 stack trace: at tool::dispatch\n\
                 body={\"credentials\":\"secret\"}\n\
                 prompt=never publish this",
            ),
        )
        .await
        .expect("owned failure transition");
    assert_eq!(failed.status, pacgate_api::RunStatus::Failed);
    assert_eq!(failed.error_code.as_deref(), Some("tool_error"));
    let serialized = serde_json::to_string(&failed).expect("serialize owned failure");
    for forbidden in [
        "owned-secret",
        "stack trace",
        "credentials",
        "never publish this",
    ] {
        assert!(!serialized.contains(forbidden));
    }
    let persisted: Option<String> =
        sqlx::query_scalar("SELECT error_message FROM agent_runs WHERE id = $1")
            .bind(run_id)
            .fetch_one(fixture.store.pool())
            .await
            .expect("load owned failure");
    assert_eq!(
        persisted.as_deref(),
        Some("A tool could not complete the run.")
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_continuation_creates_a_link_without_mutating_parent() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-parent",
            "parent-client-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let parent_id =
        Uuid::parse_str(created["runId"].as_str().expect("parent runId")).expect("UUID");
    let scope = fixture.primary_scope(fixture.matter_a);
    let parent_before = fixture
        .store
        .get_scoped(parent_id, &scope)
        .await
        .expect("load parent");

    let continued = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{parent_id}/continue"),
        Some(serde_json::json!({
            "threadId": "thread-child",
            "actionId": "safe-card-action",
            "actionPayload": {
                "prompt": "must stay out of the audit event"
            },
            "clientRunKey": "child-client-key"
        })),
    )
    .await;
    assert_eq!(continued.status(), StatusCode::CREATED);
    let continued = response_json(continued).await;
    let child_id =
        Uuid::parse_str(continued["runId"].as_str().expect("child runId")).expect("UUID");
    assert_ne!(child_id, parent_id);

    let child = fixture
        .store
        .get_scoped(child_id, &scope)
        .await
        .expect("load child");
    assert_eq!(child.parent_run_id, Some(parent_id));
    let parent_after = fixture
        .store
        .get_scoped(parent_id, &scope)
        .await
        .expect("reload parent");
    assert_eq!(parent_after.status, parent_before.status);
    assert_eq!(
        parent_after.last_event_sequence,
        parent_before.last_event_sequence
    );
    assert_eq!(parent_after.updated_at, parent_before.updated_at);
    assert_eq!(parent_after.input_payload, parent_before.input_payload);

    let events = fixture
        .store
        .list_events(child_id, &scope, 0)
        .await
        .expect("child events");
    assert_eq!(events.len(), 1);
    let audit_payload = serde_json::to_string(&events[0].payload).expect("audit JSON");
    assert!(audit_payload.contains("safe-card-action"));
    assert!(!audit_payload.contains("must stay out of the audit event"));
    assert!(!audit_payload.contains("actionPayload"));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_cancel_audit_is_idempotent_and_contains_no_request_body() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-cancel",
            "cancel-client-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = created["runId"].as_str().expect("runId");
    let run_uuid = Uuid::parse_str(run_id).expect("run UUID");
    sqlx::query(
        "UPDATE agent_runs
         SET created_at = TIMESTAMPTZ '2000-01-01 00:00:00+00'
         WHERE id = $1",
    )
    .bind(run_uuid)
    .execute(fixture.store.pool())
    .await
    .expect("make cancelled run first in claim order");

    let first = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let first = response_json(first).await;
    assert_eq!(first["status"], "cancelled");

    let retry = lifecycle_request(
        &fixture,
        "POST",
        &format!("/api/runs/{run_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(retry.status(), StatusCode::OK);

    let scope = fixture.primary_scope(fixture.matter_a);
    let events = fixture
        .store
        .list_events(Uuid::parse_str(run_id).expect("run UUID"), &scope, 0)
        .await
        .expect("cancel events");
    let audits: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "CUSTOM")
        .collect();
    assert_eq!(audits.len(), 2, "create and cancel audit only once each");
    for audit in audits {
        assert_eq!(audit.payload["name"], "audit_ref");
        assert!(
            audit.payload.get("input").is_none(),
            "audit references never contain request bodies"
        );
    }
    let terminal_events: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "RUN_ERROR")
        .collect();
    assert_eq!(
        terminal_events.len(),
        1,
        "queued cancellation must close terminal replay exactly once"
    );
    assert_eq!(terminal_events[0].payload["status"], "cancelled");
    assert_eq!(terminal_events[0].payload["code"], "cancelled");
    assert_eq!(terminal_events[0].payload["message"], "Run cancelled.");

    let replay = lifecycle_request(
        &fixture,
        "GET",
        &format!("/api/runs/{run_id}/events?after_sequence=0"),
        None,
    )
    .await;
    assert_eq!(replay.status(), StatusCode::OK);
    let replay = response_json(replay).await;
    let replay_errors = replay
        .as_array()
        .expect("event replay array")
        .iter()
        .filter(|event| event["type"] == "RUN_ERROR")
        .collect::<Vec<_>>();
    assert_eq!(replay_errors.len(), 1);
    assert_eq!(replay_errors[0]["payload"]["code"], "cancelled");

    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "queued-cancel-replay-worker",
        std::time::Duration::from_secs(30),
    );
    if let Some(claimed) = worker
        .claim_next()
        .await
        .expect("claim work after queued terminal cancellation")
    {
        assert_ne!(
            claimed.run_id, run_uuid,
            "a terminally cancelled replay row must never be claimed by a worker"
        );
        fixture
            .store
            .release_lease(claimed.run_id, &claimed.scope(), worker.worker_id())
            .await
            .expect("release unrelated claim");
    }

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_lease_heartbeat_and_release_are_owner_fenced() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-lease",
            "lease-client-key",
        )),
    )
    .await;
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);
    fixture
        .store
        .transition_status(run_id, &scope, pacgate_api::RunStatus::Running, None, None)
        .await
        .expect("mark run running");
    sqlx::query(
        "UPDATE agent_runs
         SET lease_owner = $2, lease_expires_at = NOW() + INTERVAL '1 minute'
         WHERE id = $1",
    )
    .bind(run_id)
    .bind("worker-a")
    .execute(fixture.store.pool())
    .await
    .expect("seed lease ownership");

    assert!(
        fixture
            .store
            .heartbeat(
                run_id,
                &scope,
                "worker-a",
                std::time::Duration::from_secs(60),
            )
            .await
            .expect("heartbeat owner"),
        "the matching worker renews the lease"
    );
    assert!(
        !fixture
            .store
            .heartbeat(
                run_id,
                &scope,
                "worker-b",
                std::time::Duration::from_secs(60),
            )
            .await
            .expect("heartbeat non-owner"),
        "a mismatched worker must not take the lease"
    );
    assert!(!fixture
        .store
        .release_lease(run_id, &scope, "worker-b")
        .await
        .expect("release non-owner"),);
    assert!(fixture
        .store
        .release_lease(run_id, &scope, "worker-a")
        .await
        .expect("release owner"),);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn expired_run_is_claimed_by_only_one_worker() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-expired-owner",
            "expired-owner-client-key",
        )),
    )
    .await;
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");

    sqlx::query(
        "UPDATE agent_runs
         SET status = 'running',
             created_at = TIMESTAMPTZ '2000-01-01 00:00:00+00',
             started_at = NOW(),
             lease_owner = 'expired-worker',
             lease_expires_at = NOW() - INTERVAL '1 second'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("expire prior worker lease");

    let worker_a = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "worker-a",
        std::time::Duration::from_secs(30),
    );
    let worker_b = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "worker-b",
        std::time::Duration::from_secs(30),
    );
    isolate_claimable_run(&fixture, run_id).await;
    let (claimed_a, claimed_b) = tokio::join!(worker_a.claim_next(), worker_b.claim_next());
    let claimed = [
        claimed_a.expect("worker-a claim"),
        claimed_b.expect("worker-b claim"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let owners = claimed
        .into_iter()
        .filter(|record| record.run_id == run_id)
        .collect::<Vec<_>>();

    assert_eq!(owners.len(), 1, "SKIP LOCKED must assign one owner only");
    assert_eq!(owners[0].run_id, run_id);
    assert!(matches!(
        owners[0].lease_owner.as_deref(),
        Some("worker-a") | Some("worker-b")
    ));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn run_artifact_reference_is_idempotent_inside_scope() {
    let fixture = run_plane_fixture().await;
    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-artifact",
            "artifact-client-key",
        )),
    )
    .await;
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    let artifact = pacgate_api::CreateRunArtifact {
        run_id,
        scope: fixture.primary_scope(fixture.matter_a),
        source_ref_id: Some("source-ref-1".to_string()),
        document_id: None,
        artifact_uri: Some("virtual://safe-artifact".to_string()),
        purpose: "output".to_string(),
        state: "completed".to_string(),
        lineage: serde_json::json!({ "source": "test" }),
    };

    fixture
        .store
        .record_artifact(artifact.clone())
        .await
        .expect("record artifact");
    fixture
        .store
        .record_artifact(artifact)
        .await
        .expect("replay the same artifact reference without duplicating the row");

    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_run_artifacts
         WHERE run_id = $1 AND source_ref_id = $2",
    )
    .bind(run_id)
    .bind("source-ref-1")
    .fetch_one(fixture.store.pool())
    .await
    .expect("count artifacts");
    assert_eq!(count, 1);

    cleanup_fixture(&fixture).await;
}

fn worker_input(prompt: &str) -> serde_json::Value {
    serde_json::json!({ "prompt": prompt })
}

#[test]
fn canonical_pacgate_run_input_keeps_prior_messages_but_not_last_user_duplicate() {
    let input = pacgate_api::PacgateRunInput::from_json(serde_json::json!({
        "messages": [
            { "role": "system", "content": "matter persona" },
            { "role": "user", "content": "earlier request" },
            { "role": "assistant", "content": "earlier answer" },
            { "role": "user", "content": "current request" }
        ],
        "personaPrompt": "trusted persona"
    }))
    .expect("canonical message input");

    assert_eq!(input.user_message, "current request");
    assert_eq!(input.persona_prompt.as_deref(), Some("trusted persona"));
    assert_eq!(input.history.len(), 3);
    assert!(matches!(
        &input.history[0],
        pacgate_core::AgentMessage::System { content } if content == "matter persona"
    ));
    assert!(matches!(
        &input.history[2],
        pacgate_core::AgentMessage::Assistant { .. }
    ));
}

async fn create_worker_run(
    fixture: &RunPlaneFixture,
    key: &str,
    engine: &str,
    input: serde_json::Value,
) -> Uuid {
    let mut body = lifecycle_body(fixture.matter_a, &format!("thread-{key}"), key);
    body["engine"] = serde_json::json!(engine);
    body["input"] = input;
    let created = lifecycle_request(fixture, "POST", "/api/runs", Some(body)).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("runId")).expect("run UUID");
    sqlx::query(
        "UPDATE agent_runs
         SET created_at = TIMESTAMPTZ '2000-01-01 00:00:00+00'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("make worker test run deterministic before unrelated claimable rows");
    run_id
}

async fn isolate_claimable_run(fixture: &RunPlaneFixture, run_id: Uuid) {
    let drainer = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        format!("run-plane-drainer-{}", Uuid::new_v4()),
        std::time::Duration::from_secs(300),
    );
    for _ in 0..100 {
        let claimed = drainer
            .claim_next()
            .await
            .expect("drain an earlier claimable test row");
        let Some(claimed) = claimed else {
            panic!("target run never became the next claimable row");
        };
        if claimed.run_id == run_id {
            assert!(
                fixture
                    .store
                    .release_lease(run_id, &claimed.scope(), drainer.worker_id())
                    .await
                    .expect("release isolated target"),
                "the drainer must own the isolated target"
            );
            return;
        }
    }
    panic!("too many unrelated claimable test rows before target");
}

async fn expire_worker_run(fixture: &RunPlaneFixture, run_id: Uuid) {
    sqlx::query(
        "UPDATE agent_runs
         SET status = 'running',
             started_at = COALESCE(started_at, NOW()),
             lease_owner = 'crashed-worker',
             lease_expires_at = NOW() - INTERVAL '1 second'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("expire worker lease");
}

fn final_agent_event(
    context: &pacgate_agent::AgentRunContext,
    text: &str,
) -> (
    pacgate_agent::AgentTurnResult,
    pacgate_agent::AgentEventEnvelope,
) {
    let result = pacgate_agent::AgentTurnResult {
        message_id: pacgate_core::MessageId::new(),
        content: Some(text.to_string()),
        citations: Vec::new(),
        tool_calls_made: Vec::new(),
        tool_calls_failed: Vec::new(),
        tool_calls_resolved: Vec::new(),
        max_rounds_reached: false,
    };
    let event = pacgate_agent::AgentEventEnvelope {
        engine_event_id: format!("{}:final", context.run_id),
        matter_id: context.matter_id.clone(),
        round_id: "round-0".to_string(),
        tool_call_id: None,
        tool_name: None,
        operation_id: None,
        argument_digest: None,
        result_digest: None,
        kind: pacgate_agent::AgentEventKind::Final {
            result: result.clone(),
        },
    };
    (result, event)
}

fn mutating_tool_event(
    context: &pacgate_agent::AgentRunContext,
    kind: pacgate_agent::AgentEventKind,
) -> pacgate_agent::AgentEventEnvelope {
    let suffix = match &kind {
        pacgate_agent::AgentEventKind::ToolStart => "start",
        pacgate_agent::AgentEventKind::ToolEnd { .. } => "end",
        _ => unreachable!("only a mutating boundary is expected"),
    };
    pacgate_agent::AgentEventEnvelope {
        engine_event_id: format!("{}:mutating-call:{suffix}", context.run_id),
        matter_id: context.matter_id.clone(),
        round_id: "round-0".to_string(),
        tool_call_id: Some("mutating-call".to_string()),
        tool_name: Some("edit_document".to_string()),
        operation_id: Some("mutating-operation".to_string()),
        argument_digest: Some("argument-digest".to_string()),
        result_digest: matches!(&kind, pacgate_agent::AgentEventKind::ToolEnd { .. })
            .then(|| "result-digest".to_string()),
        kind,
    }
}

fn fenced_mutating_dispatch_events(
    context: &pacgate_agent::AgentRunContext,
    call: &pacgate_core::ToolCall,
) -> Vec<pacgate_agent::AgentEventEnvelope> {
    let operation_id = context.operation_id("round-fence", &call.tool_name, &call.arguments);
    vec![
        pacgate_agent::AgentEventEnvelope {
            engine_event_id: format!("{}:{}:start", context.run_id, call.id),
            matter_id: context.matter_id.clone(),
            round_id: "round-fence".to_string(),
            tool_call_id: Some(call.id.clone()),
            tool_name: Some(call.tool_name.clone()),
            operation_id: Some(operation_id.clone()),
            argument_digest: Some("fenced-argument-digest".to_string()),
            result_digest: None,
            kind: pacgate_agent::AgentEventKind::ToolStart,
        },
        pacgate_agent::AgentEventEnvelope {
            engine_event_id: format!("{}:{}", context.run_id, call.id),
            matter_id: context.matter_id.clone(),
            round_id: "round-fence".to_string(),
            tool_call_id: Some(call.id.clone()),
            tool_name: Some(call.tool_name.clone()),
            operation_id: Some(operation_id),
            argument_digest: Some("fenced-argument-digest".to_string()),
            result_digest: None,
            kind: pacgate_agent::AgentEventKind::ToolArgs {
                arguments: call.arguments.clone(),
            },
        },
    ]
}

fn fenced_mutating_completion_event(
    context: &pacgate_agent::AgentRunContext,
    call: &pacgate_core::ToolCall,
) -> pacgate_agent::AgentEventEnvelope {
    pacgate_agent::AgentEventEnvelope {
        engine_event_id: format!("{}:{}:end", context.run_id, call.id),
        matter_id: context.matter_id.clone(),
        round_id: "round-fence".to_string(),
        tool_call_id: Some(call.id.clone()),
        tool_name: Some(call.tool_name.clone()),
        operation_id: Some(context.operation_id("round-fence", &call.tool_name, &call.arguments)),
        argument_digest: Some("fenced-argument-digest".to_string()),
        result_digest: None,
        kind: pacgate_agent::AgentEventKind::ToolEnd { is_error: false },
    }
}

struct CompletingExecutor {
    executions: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl pacgate_api::RunWorkerExecutor for CompletingExecutor {
    async fn execute(
        &self,
        _router: Arc<pacgate_llm::LlmRouter>,
        _input: pacgate_api::PacgateRunInput,
        context: pacgate_agent::AgentRunContext,
        sink: Arc<dyn pacgate_agent::AgentEventSink>,
        _cancellation: Arc<dyn pacgate_agent::RunCancellation>,
    ) -> pacgate_api::RunExecutionOutcome {
        self.executions.fetch_add(1, Ordering::SeqCst);
        let (result, event) = final_agent_event(&context, "durable worker answer");
        match sink.append(event).await {
            Ok(()) => pacgate_api::RunExecutionOutcome::Completed(result),
            Err(error) => pacgate_api::RunExecutionOutcome::Failed(error),
        }
    }
}

struct ArtifactLifecycleExecutor {
    dispatcher: Arc<pacgate_agent::ToolDispatcher>,
    generated_document_id: Uuid,
}

#[async_trait::async_trait]
impl pacgate_api::RunWorkerExecutor for ArtifactLifecycleExecutor {
    async fn execute(
        &self,
        _router: Arc<pacgate_llm::LlmRouter>,
        _input: pacgate_api::PacgateRunInput,
        context: pacgate_agent::AgentRunContext,
        sink: Arc<dyn pacgate_agent::AgentEventSink>,
        _cancellation: Arc<dyn pacgate_agent::RunCancellation>,
    ) -> pacgate_api::RunExecutionOutcome {
        let calls = [
            pacgate_core::ToolCall {
                id: "artifact-generate".to_string(),
                tool_name: "generate_docx".to_string(),
                arguments: serde_json::json!({
                    "matter_id": context.matter_id,
                    "filename": "generated-artifact.docx",
                    "structure": { "title": "Generated artifact" }
                }),
            },
            pacgate_core::ToolCall {
                id: "artifact-edit".to_string(),
                tool_name: "edit_document".to_string(),
                arguments: serde_json::json!({
                    "document_id": self.generated_document_id,
                    "find": "draft",
                    "replace": "final"
                }),
            },
            pacgate_core::ToolCall {
                id: "artifact-replicate".to_string(),
                tool_name: "replicate_document".to_string(),
                arguments: serde_json::json!({
                    "document_id": self.generated_document_id,
                    "count": 1
                }),
            },
        ];

        for call in calls {
            let operation_id =
                context.operation_id("round-fence", &call.tool_name, &call.arguments);
            let dispatch_context = pacgate_agent::ToolDispatchContext {
                run_id: context.run_id,
                matter_id: context.matter_id.clone(),
                operation_id: operation_id.clone(),
            };
            let result = match sink
                .dispatch_tool(
                    self.dispatcher.as_ref(),
                    &call,
                    &dispatch_context,
                    fenced_mutating_dispatch_events(&context, &call),
                    fenced_mutating_completion_event(&context, &call),
                )
                .await
            {
                Ok(result) => result,
                Err(error) => return pacgate_api::RunExecutionOutcome::Failed(error),
            };
            assert_eq!(
                result.tool_call_id, call.id,
                "the owned dispatch must preserve model tool-call identity"
            );
        }

        let (result, final_event) =
            final_agent_event(&context, "Generated and edited artifacts are ready.");
        match sink.append(final_event).await {
            Ok(()) => pacgate_api::RunExecutionOutcome::Completed(result),
            Err(error) => pacgate_api::RunExecutionOutcome::Failed(error),
        }
    }
}

struct CrashAfterMutatingStartExecutor {
    executions: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl pacgate_api::RunWorkerExecutor for CrashAfterMutatingStartExecutor {
    async fn execute(
        &self,
        _router: Arc<pacgate_llm::LlmRouter>,
        _input: pacgate_api::PacgateRunInput,
        context: pacgate_agent::AgentRunContext,
        sink: Arc<dyn pacgate_agent::AgentEventSink>,
        _cancellation: Arc<dyn pacgate_agent::RunCancellation>,
    ) -> pacgate_api::RunExecutionOutcome {
        self.executions.fetch_add(1, Ordering::SeqCst);
        match sink
            .append(mutating_tool_event(
                &context,
                pacgate_agent::AgentEventKind::ToolStart,
            ))
            .await
        {
            Ok(()) => pacgate_api::RunExecutionOutcome::Abandoned,
            Err(error) => pacgate_api::RunExecutionOutcome::Failed(error),
        }
    }
}

struct CancelBeforeToolExecutor {
    entered: Arc<Notify>,
    resume: Arc<Notify>,
    dispatches: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl pacgate_api::RunWorkerExecutor for CancelBeforeToolExecutor {
    async fn execute(
        &self,
        _router: Arc<pacgate_llm::LlmRouter>,
        _input: pacgate_api::PacgateRunInput,
        _context: pacgate_agent::AgentRunContext,
        _sink: Arc<dyn pacgate_agent::AgentEventSink>,
        cancellation: Arc<dyn pacgate_agent::RunCancellation>,
    ) -> pacgate_api::RunExecutionOutcome {
        self.entered.notify_one();
        self.resume.notified().await;
        match cancellation.stop_requested().await {
            Ok(true) => {
                pacgate_api::RunExecutionOutcome::Failed(pacgate_core::PacgateError::Internal(
                    anyhow::anyhow!("cancelled before the next tool dispatch"),
                ))
            }
            Ok(false) => {
                self.dispatches.fetch_add(1, Ordering::SeqCst);
                pacgate_api::RunExecutionOutcome::Failed(pacgate_core::PacgateError::Internal(
                    anyhow::anyhow!("test cancellation was not observed"),
                ))
            }
            Err(error) => pacgate_api::RunExecutionOutcome::Failed(error),
        }
    }
}

struct FailingExecutor;

#[async_trait::async_trait]
impl pacgate_api::RunWorkerExecutor for FailingExecutor {
    async fn execute(
        &self,
        _router: Arc<pacgate_llm::LlmRouter>,
        _input: pacgate_api::PacgateRunInput,
        _context: pacgate_agent::AgentRunContext,
        _sink: Arc<dyn pacgate_agent::AgentEventSink>,
        _cancellation: Arc<dyn pacgate_agent::RunCancellation>,
    ) -> pacgate_api::RunExecutionOutcome {
        pacgate_api::RunExecutionOutcome::Failed(pacgate_core::PacgateError::LlmError(
            "Bearer secret-provider-token".to_string(),
        ))
    }
}

struct PausedCompletingExecutor {
    entered: Arc<Notify>,
    resume: Arc<Notify>,
}

#[async_trait::async_trait]
impl pacgate_api::RunWorkerExecutor for PausedCompletingExecutor {
    async fn execute(
        &self,
        _router: Arc<pacgate_llm::LlmRouter>,
        _input: pacgate_api::PacgateRunInput,
        context: pacgate_agent::AgentRunContext,
        sink: Arc<dyn pacgate_agent::AgentEventSink>,
        _cancellation: Arc<dyn pacgate_agent::RunCancellation>,
    ) -> pacgate_api::RunExecutionOutcome {
        self.entered.notify_one();
        self.resume.notified().await;
        let (result, event) = final_agent_event(&context, "completed after a long model wait");
        match sink.append(event).await {
            Ok(()) => pacgate_api::RunExecutionOutcome::Completed(result),
            Err(error) => pacgate_api::RunExecutionOutcome::Failed(error),
        }
    }
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_admission_is_idempotent_and_disconnected_run_keeps_running() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let client_key = "agui-disconnect-key";
    let request = agui_body(fixture.matter_a, "thread-agui-disconnect", Some(client_key));

    let first = lifecycle_request(&fixture, "POST", "/api/agui/run", Some(request.clone())).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()[header::CONTENT_TYPE], "text/event-stream");
    drop(first);

    let run_id = run_id_for_client_key(&fixture, client_key).await;
    let scope = fixture.primary_scope(fixture.matter_a);
    let queued = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load disconnected queued run");
    assert_eq!(queued.status, pacgate_api::RunStatus::Queued);

    let initial = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list initial persisted events");
    assert_eq!(
        initial
            .iter()
            .filter(|event| event.kind == "RUN_STARTED")
            .count(),
        1
    );
    assert_eq!(
        initial
            .iter()
            .filter(|event| event.kind == "STATE_SNAPSHOT")
            .count(),
        1
    );
    assert_eq!(
        initial
            .iter()
            .filter(|event| { event.kind == "CUSTOM" && event.payload["name"] == "openui" })
            .count(),
        1
    );

    let retry = lifecycle_request(&fixture, "POST", "/api/agui/run", Some(request)).await;
    assert_eq!(retry.status(), StatusCode::OK);
    drop(retry);

    let run_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_runs
         WHERE tenant_id = $1
           AND client_run_key = $2",
    )
    .bind(fixture.tenant_id)
    .bind(client_key)
    .fetch_one(fixture.store.pool())
    .await
    .expect("count idempotent AG-UI admissions");
    assert_eq!(run_count, 1);
    let after_retry = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list events after idempotent retry");
    assert_eq!(
        after_retry
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        initial
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>()
    );

    sqlx::query(
        "UPDATE agent_runs
         SET created_at = TIMESTAMPTZ '1000-01-01 00:00:00+00'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("prioritize disconnected AG-UI run");
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        format!("agui-disconnect-worker-{}", Uuid::new_v4()),
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(PausedCompletingExecutor {
        entered: entered.clone(),
        resume: resume.clone(),
    }));
    let execution = tokio::spawn(async move { worker.run_once().await });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("worker entered detached run");

    let running = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load detached running run");
    assert_eq!(running.status, pacgate_api::RunStatus::Running);
    resume.notify_one();
    assert!(
        execution
            .await
            .expect("worker task")
            .expect("worker execution"),
        "detached run must still complete through the worker"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_initialization_is_atomic_before_worker_claim() {
    let fixture = run_plane_fixture().await;
    let lock_key = 7_392_114_207_i64;
    let block_token = "atomic-agui-initialization";
    sqlx::query(
        "CREATE OR REPLACE FUNCTION test_block_agui_initialization()
         RETURNS trigger
         LANGUAGE plpgsql
         AS $$
         BEGIN
             IF NEW.payload->>'testBlockToken' = 'atomic-agui-initialization' THEN
                 PERFORM pg_advisory_xact_lock(7392114207::bigint);
             END IF;
             RETURN NEW;
         END;
         $$",
    )
    .execute(fixture.store.pool())
    .await
    .expect("create AG-UI initialization block trigger function");
    sqlx::query("DROP TRIGGER IF EXISTS test_block_agui_initialization ON agent_run_events")
        .execute(fixture.store.pool())
        .await
        .expect("drop stale AG-UI initialization trigger");
    sqlx::query(
        "CREATE TRIGGER test_block_agui_initialization
         BEFORE INSERT ON agent_run_events
         FOR EACH ROW EXECUTE FUNCTION test_block_agui_initialization()",
    )
    .execute(fixture.store.pool())
    .await
    .expect("create AG-UI initialization block trigger");

    let mut blocker = fixture
        .store
        .pool()
        .acquire()
        .await
        .expect("acquire advisory blocker connection");
    sqlx::query("SELECT pg_advisory_lock($1::bigint)")
        .bind(lock_key)
        .fetch_one(&mut *blocker)
        .await
        .expect("hold AG-UI initialization advisory lock");

    let (run_id_tx, run_id_rx) = oneshot::channel();
    let initial_matter_id = fixture.matter_a;
    let scope = fixture.primary_scope(fixture.matter_a);
    let actor = pacgate_api::RunActor {
        principal_id: fixture.user_id.to_string(),
        principal_kind: "user".to_string(),
        actor_user_id: Some(pacgate_core::UserId(fixture.user_id)),
        subject: fixture.user_id.to_string(),
        role: "attorney".to_string(),
    };
    let store = fixture.store.clone();
    let creation = tokio::spawn(async move {
        store
            .create_or_recover_with_initial_events(
                pacgate_api::CreateRun {
                    scope,
                    actor,
                    thread_id: "thread-atomic-agui-initialization".to_string(),
                    client_run_key: "atomic-agui-initialization-key".to_string(),
                    engine: "pacgate".to_string(),
                    model_id: None,
                    input: serde_json::json!({ "prompt": "atomic initialization" }),
                    forwarded_props: serde_json::json!({ "safe": true }),
                },
                move |record| {
                    let _ = run_id_tx.send(record.run_id);
                    let scope = record.scope();
                    vec![
                        pacgate_api::RunEventDraft {
                            run_id: record.run_id,
                            scope: scope.clone(),
                            kind: "RUN_STARTED".to_string(),
                            payload: serde_json::json!({
                                "runId": record.run_id,
                                "threadId": record.thread_id.clone(),
                                "testBlockToken": block_token,
                            }),
                            engine_event_id: Some(format!("{}:run-started", record.run_id)),
                            operation_id: None,
                            event_source: pacgate_api::RunEventSource::RunPlane,
                            redaction_class: pacgate_api::RunEventRedaction::Safe,
                        },
                        pacgate_api::RunEventDraft {
                            run_id: record.run_id,
                            scope: scope.clone(),
                            kind: "STATE_SNAPSHOT".to_string(),
                            payload: serde_json::json!({
                                "runId": record.run_id,
                                "snapshot": { "matter": { "id": initial_matter_id } },
                            }),
                            engine_event_id: Some(format!(
                                "{}:initial-state-snapshot",
                                record.run_id
                            )),
                            operation_id: None,
                            event_source: pacgate_api::RunEventSource::RunPlane,
                            redaction_class: pacgate_api::RunEventRedaction::Safe,
                        },
                        pacgate_api::RunEventDraft {
                            run_id: record.run_id,
                            scope,
                            kind: "CUSTOM".to_string(),
                            payload: serde_json::json!({
                                "runId": record.run_id,
                                "name": "openui",
                                "value": { "source": "root = Card([])" },
                            }),
                            engine_event_id: Some(format!("{}:initial-openui", record.run_id)),
                            operation_id: None,
                            event_source: pacgate_api::RunEventSource::RunPlane,
                            redaction_class: pacgate_api::RunEventRedaction::Safe,
                        },
                    ]
                },
            )
            .await
    });
    let run_id = tokio::time::timeout(std::time::Duration::from_secs(5), run_id_rx)
        .await
        .expect("initial event builder ran")
        .expect("initial event builder sent the run ID");

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                     SELECT 1
                     FROM pg_stat_activity
                     WHERE datname = current_database()
                       AND wait_event = 'advisory'
                       AND query LIKE '%INSERT INTO agent_run_events%'
                 )",
            )
            .fetch_one(fixture.store.pool())
            .await
            .expect("inspect blocked initialization");
            if blocked {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("initialization blocked inside the create transaction");

    let probe = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        format!("atomic-admission-probe-{}", Uuid::new_v4()),
        std::time::Duration::from_secs(30),
    );
    let premature = probe
        .claim_next()
        .await
        .expect("try to claim while initialization is blocked");
    if let Some(unrelated) = premature {
        assert_ne!(
            unrelated.run_id, run_id,
            "the uncommitted AG-UI run must remain invisible to the worker"
        );
    }

    let unlocked: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1::bigint)")
        .bind(lock_key)
        .fetch_one(&mut *blocker)
        .await
        .expect("release AG-UI initialization blocker");
    assert!(unlocked);
    drop(blocker);

    let created = tokio::time::timeout(std::time::Duration::from_secs(5), creation)
        .await
        .expect("initialization committed after blocker release")
        .expect("initialization task")
        .expect("atomic run creation");
    assert_eq!(created.run_id, run_id);
    assert_eq!(created.status, pacgate_api::RunStatus::Queued);
    assert_eq!(created.last_event_sequence, 4);

    sqlx::query("DROP TRIGGER test_block_agui_initialization ON agent_run_events")
        .execute(fixture.store.pool())
        .await
        .expect("drop AG-UI initialization trigger");
    sqlx::query("DROP FUNCTION test_block_agui_initialization()")
        .execute(fixture.store.pool())
        .await
        .expect("drop AG-UI initialization function");

    sqlx::query(
        "UPDATE agent_runs
         SET created_at = TIMESTAMPTZ '1000-01-01 00:00:00+00'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("prioritize atomically initialized run");
    let worker_id = format!("atomic-admission-worker-{}", Uuid::new_v4());
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        worker_id.clone(),
        std::time::Duration::from_secs(30),
    );
    let claimed = worker
        .claim_next()
        .await
        .expect("claim initialized AG-UI run")
        .expect("initialized AG-UI run was available");
    assert_eq!(claimed.run_id, run_id);
    fixture
        .store
        .append_owned(
            pacgate_api::RunEventDraft {
                run_id,
                scope: created.scope(),
                kind: "STEP_STARTED".to_string(),
                payload: serde_json::json!({
                    "runId": run_id,
                    "stepName": "worker-round-1"
                }),
                engine_event_id: Some(format!("{run_id}:worker:round-1")),
                operation_id: None,
                event_source: pacgate_api::RunEventSource::Engine,
                redaction_class: pacgate_api::RunEventRedaction::Safe,
            },
            &worker_id,
        )
        .await
        .expect("append a worker event after atomic initialization");
    let events = fixture
        .store
        .list_events(run_id, &created.scope(), 0)
        .await
        .expect("list atomic initialization events");
    assert_eq!(
        events
            .iter()
            .map(|event| (event.sequence, event.kind.as_str()))
            .collect::<Vec<_>>(),
        [
            (1, "CUSTOM"),
            (2, "RUN_STARTED"),
            (3, "STATE_SNAPSHOT"),
            (4, "CUSTOM"),
            (5, "STEP_STARTED"),
        ],
        "all initial events must commit before any worker event"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_reconnect_does_not_restart_persisted_run() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let client_key = "agui-reconnect-key";
    let response = lifecycle_request(
        &fixture,
        "POST",
        "/api/agui/run",
        Some(agui_body(
            fixture.matter_a,
            "thread-agui-reconnect",
            Some(client_key),
        )),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);

    let run_id = run_id_for_client_key(&fixture, client_key).await;
    sqlx::query(
        "UPDATE agent_runs
         SET created_at = TIMESTAMPTZ '1000-01-01 00:00:00+00'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("prioritize reconnect test run");
    let executions = Arc::new(AtomicUsize::new(0));
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        format!("agui-reconnect-worker-{}", Uuid::new_v4()),
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: executions.clone(),
    }));
    assert!(worker.run_once().await.expect("complete AG-UI run"));
    assert_eq!(executions.load(Ordering::SeqCst), 1);

    let uri = format!("/api/runs/{run_id}/events");
    let replay_id = "terminal-with-audit-tail";
    for expected_sequence in ["5", "5"] {
        let reconnect = lifecycle_request_with_headers(
            &fixture,
            &fixture.token,
            "GET",
            &uri,
            None,
            &[
                (header::ACCEPT.as_str(), "text/event-stream"),
                ("last-event-id", "4"),
                ("x-pacgate-replay-id", replay_id),
            ],
        )
        .await;
        assert_eq!(reconnect.status(), StatusCode::OK);
        let body = axum::body::to_bytes(reconnect.into_body(), usize::MAX)
            .await
            .expect("read reconnect replay");
        let text = sse_text(&body).replace(": ", ":");
        assert!(text.contains(&format!("id:{expected_sequence}\n")));
        assert!(!text.contains("id:4\n"));
        assert_eq!(
            text.matches("id:8\n").count(),
            1,
            "the terminal event must be emitted once"
        );
        assert_eq!(
            text.matches("id:9\n").count(),
            1,
            "the replay audit tail must survive terminal-page draining"
        );
        assert!(text.contains("\"action\":\"replay\""));
    }
    assert_eq!(
        executions.load(Ordering::SeqCst),
        1,
        "SSE reconnect must never dispatch a second durable execution"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_large_backlog_pages_continuously_for_a_slow_consumer() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let response = lifecycle_request(
        &fixture,
        "POST",
        "/api/agui/run",
        Some(agui_body(
            fixture.matter_a,
            "thread-agui-large-backlog",
            Some("agui-large-backlog-key"),
        )),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);

    let run_id = run_id_for_client_key(&fixture, "agui-large-backlog-key").await;
    let scope = fixture.primary_scope(fixture.matter_a);
    let backlog = (0..130)
        .map(|index| pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({
                "runId": run_id,
                "stepName": format!("backlog-{index}")
            }),
            engine_event_id: Some(format!("{run_id}:backlog:{index}")),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .collect();
    fixture
        .store
        .append_batch(backlog)
        .await
        .expect("append a backlog larger than one SSE page");

    let first_page = fixture
        .store
        .list_events_page(run_id, &scope, 0, 64)
        .await
        .expect("read first bounded event page");
    assert_eq!(first_page.len(), 64);
    assert_eq!(first_page.first().expect("first page start").sequence, 1);
    assert_eq!(first_page.last().expect("first page end").sequence, 64);
    let second_page = fixture
        .store
        .list_events_page(run_id, &scope, 64, 64)
        .await
        .expect("read second bounded event page");
    assert_eq!(second_page.len(), 64);
    assert_eq!(second_page.first().expect("second page start").sequence, 65);
    assert_eq!(second_page.last().expect("second page end").sequence, 128);
    assert!(fixture
        .store
        .list_events_page(run_id, &scope, 0, 65)
        .await
        .is_err());

    sqlx::query(
        "UPDATE agent_runs
         SET created_at = TIMESTAMPTZ '1000-01-01 00:00:00+00'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("prioritize large-backlog AG-UI run");
    let executions = Arc::new(AtomicUsize::new(0));
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        format!("agui-backlog-worker-{}", Uuid::new_v4()),
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: executions.clone(),
    }));
    assert!(worker.run_once().await.expect("complete backlog run"));
    assert_eq!(executions.load(Ordering::SeqCst), 1);

    let stream = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &format!("/api/runs/{run_id}/events"),
        None,
        &[(header::ACCEPT.as_str(), "text/event-stream")],
    )
    .await;
    assert_eq!(stream.status(), StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let body = axum::body::to_bytes(stream.into_body(), usize::MAX)
        .await
        .expect("read paged AG-UI replay for slow consumer");
    let completed = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load completed backlog run");
    let ids = sse_event_ids(&body);
    assert_eq!(
        ids,
        (1..=completed.last_event_sequence).collect::<Vec<_>>(),
        "paged SSE must preserve every replay sequence exactly once"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn disabled_agui_does_not_disable_durable_worker_execution() {
    let _enabled = AguiEnabledGuard::set("0");
    let fixture = run_plane_fixture().await;

    let blocked = lifecycle_request(
        &fixture,
        "POST",
        "/api/agui/run",
        Some(agui_body(
            fixture.matter_a,
            "thread-disabled-agui",
            Some("disabled-agui-key"),
        )),
    )
    .await;
    assert_eq!(blocked.status(), StatusCode::NOT_FOUND);

    let created = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs",
        Some(lifecycle_body(
            fixture.matter_a,
            "thread-disabled-worker",
            "disabled-worker-key",
        )),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id = Uuid::parse_str(created["runId"].as_str().expect("run ID")).expect("run UUID");
    sqlx::query(
        "UPDATE agent_runs
         SET created_at = TIMESTAMPTZ '1000-01-01 00:00:00+00'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("prioritize gate-independent worker run");

    let executions = Arc::new(AtomicUsize::new(0));
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        format!("disabled-agui-worker-{}", Uuid::new_v4()),
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: executions.clone(),
    }));
    assert!(worker
        .run_once()
        .await
        .expect("worker under disabled AG-UI"));
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    let completed = fixture
        .store
        .get_scoped(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("load gate-independent completion");
    assert_eq!(completed.status, pacgate_api::RunStatus::Completed);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn agui_replay_without_run_id_generates_server_idempotency_key() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let response = lifecycle_request(
        &fixture,
        "POST",
        "/api/agui/run",
        Some(agui_body(fixture.matter_a, "thread-generated-key", None)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);

    let (run_id, client_run_key): (Uuid, String) = sqlx::query_as(
        "SELECT id, client_run_key
         FROM agent_runs
         WHERE tenant_id = $1
           AND thread_id = $2",
    )
    .bind(fixture.tenant_id)
    .bind("thread-generated-key")
    .fetch_one(fixture.store.pool())
    .await
    .expect("load server-keyed AG-UI run");
    assert!(client_run_key.starts_with("agui:"));
    let generated_key =
        Uuid::parse_str(client_run_key.trim_start_matches("agui:")).expect("generated UUID key");
    assert_ne!(
        generated_key, run_id,
        "the public run ID is server-assigned"
    );

    cleanup_fixture(&fixture).await;
}

struct FencedMutatingExecutor {
    dispatcher: Arc<pacgate_agent::ToolDispatcher>,
}

#[async_trait::async_trait]
impl pacgate_api::RunWorkerExecutor for FencedMutatingExecutor {
    async fn execute(
        &self,
        _router: Arc<pacgate_llm::LlmRouter>,
        _input: pacgate_api::PacgateRunInput,
        context: pacgate_agent::AgentRunContext,
        sink: Arc<dyn pacgate_agent::AgentEventSink>,
        _cancellation: Arc<dyn pacgate_agent::RunCancellation>,
    ) -> pacgate_api::RunExecutionOutcome {
        let call = pacgate_core::ToolCall {
            id: "heartbeat-failure-edit".to_string(),
            tool_name: "edit_document".to_string(),
            arguments: serde_json::json!({
                "document_id": Uuid::new_v4(),
                "find": "before",
                "replace": "after"
            }),
        };
        let dispatch_context = pacgate_agent::ToolDispatchContext {
            run_id: context.run_id,
            matter_id: context.matter_id.clone(),
            operation_id: context.operation_id("round-fence", &call.tool_name, &call.arguments),
        };
        let dispatch_events = fenced_mutating_dispatch_events(&context, &call);
        match sink
            .dispatch_tool(
                &self.dispatcher,
                &call,
                &dispatch_context,
                dispatch_events,
                fenced_mutating_completion_event(&context, &call),
            )
            .await
        {
            Ok(_) => {
                let (result, event) = final_agent_event(
                    &context,
                    "external operation completed after heartbeat failure",
                );
                match sink.append(event).await {
                    Ok(()) => pacgate_api::RunExecutionOutcome::Completed(result),
                    Err(error) => pacgate_api::RunExecutionOutcome::Failed(error),
                }
            }
            Err(error) => pacgate_api::RunExecutionOutcome::Failed(error),
        }
    }
}

struct BoundaryDispatchStore {
    dispatches: Arc<AtomicUsize>,
}

struct BlockingMutatingStore {
    matter_id: pacgate_core::MatterId,
    entered: Arc<Notify>,
    resume: Arc<Notify>,
    attempts: Arc<AtomicUsize>,
    edits: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl pacgate_core::DocumentStore for BlockingMutatingStore {
    async fn matter_for_document(
        &self,
        _: &pacgate_core::DocumentId,
    ) -> pacgate_core::Result<Option<pacgate_core::MatterId>> {
        Ok(Some(self.matter_id.clone()))
    }

    async fn read(&self, _: &pacgate_core::DocumentId) -> pacgate_core::Result<String> {
        Ok(String::new())
    }

    async fn read_version(
        &self,
        _: &pacgate_core::DocumentId,
        _: u32,
    ) -> pacgate_core::Result<String> {
        Ok(String::new())
    }

    async fn list_for_matter(
        &self,
        _: &pacgate_core::MatterId,
    ) -> pacgate_core::Result<Vec<pacgate_core::Document>> {
        Ok(Vec::new())
    }

    async fn find_in(
        &self,
        _: &pacgate_core::DocumentId,
        _: &str,
    ) -> pacgate_core::Result<Vec<pacgate_core::FindResult>> {
        Ok(Vec::new())
    }

    async fn create_from_structure(
        &self,
        _: &pacgate_core::MatterId,
        _: &str,
        _: &serde_json::Value,
    ) -> pacgate_core::Result<pacgate_core::Document> {
        Err(pacgate_core::PacgateError::StorageError(
            "not used by fenced mutating test".into(),
        ))
    }

    async fn apply_edit(
        &self,
        _: &pacgate_core::DocumentId,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> pacgate_core::Result<pacgate_core::Document> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        self.resume.notified().await;
        self.edits.fetch_add(1, Ordering::SeqCst);
        Err(pacgate_core::PacgateError::StorageError(
            "controlled mutating completion".into(),
        ))
    }

    async fn replicate(
        &self,
        _: &pacgate_core::DocumentId,
        _: u32,
    ) -> pacgate_core::Result<Vec<pacgate_core::Document>> {
        Ok(Vec::new())
    }
}

#[async_trait::async_trait]
impl pacgate_core::WorkflowStore for BlockingMutatingStore {
    async fn get_prompt(&self, _: &str) -> pacgate_core::Result<String> {
        Ok(String::new())
    }
}

#[async_trait::async_trait]
impl pacgate_core::KbStore for BlockingMutatingStore {
    async fn sanitised_text(
        &self,
        _: &pacgate_core::DocumentId,
    ) -> pacgate_core::Result<Option<String>> {
        Ok(None)
    }

    async fn search(
        &self,
        _: &pacgate_core::MatterId,
        _: &str,
        _: u32,
    ) -> pacgate_core::Result<Vec<pacgate_core::KbChunk>> {
        Ok(Vec::new())
    }
}

#[async_trait::async_trait]
impl pacgate_core::DocumentStore for BoundaryDispatchStore {
    async fn read(&self, _: &pacgate_core::DocumentId) -> pacgate_core::Result<String> {
        Ok(String::new())
    }

    async fn read_version(
        &self,
        _: &pacgate_core::DocumentId,
        _: u32,
    ) -> pacgate_core::Result<String> {
        Ok(String::new())
    }

    async fn list_for_matter(
        &self,
        _: &pacgate_core::MatterId,
    ) -> pacgate_core::Result<Vec<pacgate_core::Document>> {
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }

    async fn find_in(
        &self,
        _: &pacgate_core::DocumentId,
        _: &str,
    ) -> pacgate_core::Result<Vec<pacgate_core::FindResult>> {
        Ok(Vec::new())
    }

    async fn create_from_structure(
        &self,
        _: &pacgate_core::MatterId,
        _: &str,
        _: &serde_json::Value,
    ) -> pacgate_core::Result<pacgate_core::Document> {
        Err(pacgate_core::PacgateError::StorageError(
            "not used by boundary test".into(),
        ))
    }

    async fn apply_edit(
        &self,
        _: &pacgate_core::DocumentId,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> pacgate_core::Result<pacgate_core::Document> {
        Err(pacgate_core::PacgateError::StorageError(
            "not used by boundary test".into(),
        ))
    }

    async fn replicate(
        &self,
        _: &pacgate_core::DocumentId,
        _: u32,
    ) -> pacgate_core::Result<Vec<pacgate_core::Document>> {
        Ok(Vec::new())
    }
}

#[async_trait::async_trait]
impl pacgate_core::WorkflowStore for BoundaryDispatchStore {
    async fn get_prompt(&self, _: &str) -> pacgate_core::Result<String> {
        Ok(String::new())
    }
}

#[async_trait::async_trait]
impl pacgate_core::KbStore for BoundaryDispatchStore {
    async fn sanitised_text(
        &self,
        _: &pacgate_core::DocumentId,
    ) -> pacgate_core::Result<Option<String>> {
        Ok(None)
    }

    async fn search(
        &self,
        _: &pacgate_core::MatterId,
        _: &str,
        _: u32,
    ) -> pacgate_core::Result<Vec<pacgate_core::KbChunk>> {
        Ok(Vec::new())
    }
}

struct LifecycleDocumentStore {
    matter_id: pacgate_core::MatterId,
    generated: pacgate_core::Document,
    edited: pacgate_core::Document,
    creates: Arc<AtomicUsize>,
    edits: Arc<AtomicUsize>,
}

impl LifecycleDocumentStore {
    fn dispatcher(self: Arc<Self>) -> Arc<pacgate_agent::ToolDispatcher> {
        Arc::new(pacgate_agent::ToolDispatcher::new(
            self.clone(),
            self.clone(),
            self,
        ))
    }
}

#[async_trait::async_trait]
impl pacgate_core::DocumentStore for LifecycleDocumentStore {
    async fn matter_for_document(
        &self,
        _: &pacgate_core::DocumentId,
    ) -> pacgate_core::Result<Option<pacgate_core::MatterId>> {
        Ok(Some(self.matter_id.clone()))
    }

    async fn read(&self, _: &pacgate_core::DocumentId) -> pacgate_core::Result<String> {
        Ok(String::new())
    }

    async fn read_version(
        &self,
        _: &pacgate_core::DocumentId,
        _: u32,
    ) -> pacgate_core::Result<String> {
        Ok(String::new())
    }

    async fn list_for_matter(
        &self,
        _: &pacgate_core::MatterId,
    ) -> pacgate_core::Result<Vec<pacgate_core::Document>> {
        Ok(Vec::new())
    }

    async fn find_in(
        &self,
        _: &pacgate_core::DocumentId,
        _: &str,
    ) -> pacgate_core::Result<Vec<pacgate_core::FindResult>> {
        Ok(Vec::new())
    }

    async fn create_from_structure(
        &self,
        _: &pacgate_core::MatterId,
        _: &str,
        _: &serde_json::Value,
    ) -> pacgate_core::Result<pacgate_core::Document> {
        self.creates.fetch_add(1, Ordering::SeqCst);
        Ok(self.generated.clone())
    }

    async fn apply_edit(
        &self,
        _: &pacgate_core::DocumentId,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> pacgate_core::Result<pacgate_core::Document> {
        self.edits.fetch_add(1, Ordering::SeqCst);
        Ok(self.edited.clone())
    }

    async fn replicate(
        &self,
        _: &pacgate_core::DocumentId,
        _: u32,
    ) -> pacgate_core::Result<Vec<pacgate_core::Document>> {
        Ok(vec![self.edited.clone()])
    }
}

#[async_trait::async_trait]
impl pacgate_core::WorkflowStore for LifecycleDocumentStore {
    async fn get_prompt(&self, _: &str) -> pacgate_core::Result<String> {
        Ok(String::new())
    }
}

#[async_trait::async_trait]
impl pacgate_core::KbStore for LifecycleDocumentStore {
    async fn sanitised_text(
        &self,
        _: &pacgate_core::DocumentId,
    ) -> pacgate_core::Result<Option<String>> {
        Ok(None)
    }

    async fn search(
        &self,
        _: &pacgate_core::MatterId,
        _: &str,
        _: u32,
    ) -> pacgate_core::Result<Vec<pacgate_core::KbChunk>> {
        Ok(Vec::new())
    }
}

async fn insert_lifecycle_document(
    fixture: &RunPlaneFixture,
    name: &str,
    version: u32,
) -> pacgate_core::Document {
    let document_id = Uuid::new_v4();
    let storage_path = format!(
        "tenants/{}/matters/{}/docs/{name}_v{version}.docx",
        fixture.tenant_id, fixture.matter_a
    );
    let now = chrono::Utc::now();
    sqlx::query(
        "INSERT INTO documents (
            id, matter_id, tenant_id, name, format, version,
            storage_path, owner_id, created_at, updated_at
         ) VALUES ($1, $2, $3, $4, 'docx', $5, $6, $7, $8, $8)",
    )
    .bind(document_id)
    .bind(fixture.matter_a)
    .bind(fixture.tenant_id)
    .bind(name)
    .bind(i32::try_from(version).expect("test document version fits i32"))
    .bind(&storage_path)
    .bind(fixture.user_id)
    .bind(now)
    .execute(fixture.store.pool())
    .await
    .expect("insert lifecycle document");

    pacgate_core::Document {
        id: pacgate_core::DocumentId(document_id),
        matter_id: pacgate_core::MatterId(fixture.matter_a),
        tenant_id: pacgate_core::TenantId(fixture.tenant_id),
        name: name.to_string(),
        format: pacgate_core::DocumentFormat::Docx,
        version,
        storage_path,
        created_at: now,
        updated_at: now,
        owner_id: pacgate_core::UserId(fixture.user_id),
    }
}

struct GatedToolStartSink {
    inner: pacgate_api::RunEventSink,
    entered: Arc<Notify>,
    resume: Arc<Notify>,
}

#[async_trait::async_trait]
impl pacgate_agent::AgentEventSink for GatedToolStartSink {
    async fn append(&self, event: pacgate_agent::AgentEventEnvelope) -> pacgate_core::Result<()> {
        pacgate_agent::AgentEventSink::append(&self.inner, event).await
    }

    async fn append_many(
        &self,
        events: Vec<pacgate_agent::AgentEventEnvelope>,
    ) -> pacgate_core::Result<()> {
        if events
            .iter()
            .any(|event| matches!(event.kind, pacgate_agent::AgentEventKind::ToolStart))
        {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        pacgate_agent::AgentEventSink::append_many(&self.inner, events).await
    }
}

struct GatedAfterToolStartSink {
    inner: pacgate_api::RunEventSink,
    entered: Arc<Notify>,
    resume: Arc<Notify>,
}

#[async_trait::async_trait]
impl pacgate_agent::AgentEventSink for GatedAfterToolStartSink {
    async fn append(&self, event: pacgate_agent::AgentEventEnvelope) -> pacgate_core::Result<()> {
        pacgate_agent::AgentEventSink::append(&self.inner, event).await
    }

    async fn append_many(
        &self,
        events: Vec<pacgate_agent::AgentEventEnvelope>,
    ) -> pacgate_core::Result<()> {
        let has_start = events
            .iter()
            .any(|event| matches!(event.kind, pacgate_agent::AgentEventKind::ToolStart));
        pacgate_agent::AgentEventSink::append_many(&self.inner, events).await?;
        if has_start {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        Ok(())
    }
}

fn spawn_boundary_tool_calling_server(matter_id: Uuid) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind boundary model server");
    let port = listener
        .local_addr()
        .expect("boundary server address")
        .port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept boundary model request");
        let mut request = [0u8; 65536];
        let _ = stream.read(&mut request);
        let body = format!(
            r#"{{"choices":[{{"message":{{"role":"assistant","content":null,"tool_calls":[{{"id":"boundary-call","type":"function","function":{{"name":"list_documents","arguments":"{{\"matter_id\":\"{matter_id}\"}}"}}}}]}}}}]}}"#
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream
            .write_all(response.as_bytes())
            .expect("write model response");
        stream.flush().expect("flush model response");
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

fn boundary_test_router(base_url: &str) -> pacgate_llm::LlmRouter {
    let model = |tier| pacgate_core::ModelConfig {
        tier,
        provider: pacgate_core::LlmProvider::Ollama {
            base_url: base_url.to_string(),
        },
        model_name: "run-worker-boundary-test".to_string(),
        max_tokens: 128,
        temperature: 0.1,
    };
    pacgate_llm::LlmRouter::new(
        vec![
            model(pacgate_core::LlmTier::Main),
            model(pacgate_core::LlmTier::Mid),
            model(pacgate_core::LlmTier::Low),
        ],
        std::collections::HashMap::new(),
    )
}

fn spawn_duplicate_generate_server(matter_id: Uuid) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind duplicate generate server");
    let port = listener
        .local_addr()
        .expect("duplicate server address")
        .port();
    let handle = std::thread::spawn(move || {
        let arguments = serde_json::json!({
            "matter_id": matter_id,
            "filename": "duplicate.docx",
            "structure": { "title": "Duplicate operation" }
        })
        .to_string();
        for request_index in 0..2 {
            let (mut stream, _) = listener
                .accept()
                .expect("accept duplicate generate request");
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
                                    "id": "duplicate-generate-1",
                                    "type": "function",
                                    "function": {
                                        "name": "generate_docx",
                                        "arguments": arguments
                                    }
                                },
                                {
                                    "id": "duplicate-generate-2",
                                    "type": "function",
                                    "function": {
                                        "name": "generate_docx",
                                        "arguments": arguments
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
                            "content": "The duplicate operation was handled."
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
                .expect("write duplicate generate response");
            stream.flush().expect("flush duplicate generate response");
        }
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn duplicate_mutating_calls_in_one_provider_response_dispatch_once() {
    let fixture = run_plane_fixture().await;
    let generated = insert_lifecycle_document(&fixture, "generated-once.docx", 1).await;
    let edited = insert_lifecycle_document(&fixture, "edited-once.docx", 1).await;
    let creates = Arc::new(AtomicUsize::new(0));
    let edits = Arc::new(AtomicUsize::new(0));
    let lifecycle_store = Arc::new(LifecycleDocumentStore {
        matter_id: pacgate_core::MatterId(fixture.matter_a),
        generated,
        edited,
        creates: creates.clone(),
        edits: edits.clone(),
    });
    let dispatcher = lifecycle_store.clone().dispatcher();
    let run_id = create_worker_run(
        &fixture,
        "duplicate-provider-mutations",
        "pacgate",
        worker_input("generate the document exactly once"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let owner_id = "duplicate-provider-owner";
    let owner = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        owner_id,
        std::time::Duration::from_secs(30),
    );
    let claimed = owner
        .claim_next()
        .await
        .expect("claim duplicate provider run")
        .expect("duplicate provider run");
    let context = pacgate_agent::AgentRunContext {
        run_id,
        matter_id: claimed.matter_id.clone(),
    };
    let sink: Arc<dyn pacgate_agent::AgentEventSink> = Arc::new(pacgate_api::RunEventSink::owned(
        run_id,
        fixture.store.clone(),
        owner_id.to_string(),
    ));
    let cancellation: Arc<dyn pacgate_agent::RunCancellation> = Arc::new(
        pacgate_api::RunStoreCancellation::new(fixture.store.clone(), &claimed, owner_id),
    );
    let (base_url, server) = spawn_duplicate_generate_server(fixture.matter_a);
    let router = Arc::new(boundary_test_router(&base_url));
    let agent = pacgate_agent::AgentLoop::new(router.clone(), dispatcher);

    agent
        .run_with_router_and_control(
            &router,
            Vec::new(),
            "Generate one document.",
            None,
            &context,
            sink.as_ref(),
            cancellation.as_ref(),
        )
        .await
        .expect("complete duplicate-provider run");
    server.join().expect("duplicate model server");

    assert_eq!(
        creates.load(Ordering::SeqCst),
        1,
        "identical mutating calls from one provider response share one operation"
    );
    assert_eq!(edits.load(Ordering::SeqCst), 0);
    let events = fixture
        .store
        .list_events(run_id, &claimed.scope(), 0)
        .await
        .expect("load duplicate operation events");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "TOOL_CALL_END")
            .count(),
        2,
        "both model calls must receive a terminal tool result"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn worker_commits_generated_and_edited_artifacts_before_retention() {
    let fixture = run_plane_fixture().await;
    let generated = insert_lifecycle_document(&fixture, "worker-generated.docx", 1).await;
    let edited = insert_lifecycle_document(&fixture, "worker-edited.docx", 2).await;
    let lifecycle_store = Arc::new(LifecycleDocumentStore {
        matter_id: pacgate_core::MatterId(fixture.matter_a),
        generated: generated.clone(),
        edited: edited.clone(),
        creates: Arc::new(AtomicUsize::new(0)),
        edits: Arc::new(AtomicUsize::new(0)),
    });
    let run_id = create_worker_run(
        &fixture,
        "artifact-lifecycle",
        "pacgate",
        worker_input("generate and edit the artifact"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "artifact-lifecycle-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(ArtifactLifecycleExecutor {
        dispatcher: lifecycle_store.dispatcher(),
        generated_document_id: generated.id.0,
    }));

    assert!(worker
        .run_once()
        .await
        .expect("run artifact lifecycle worker"));
    let completed = fixture
        .store
        .get_scoped(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("load artifact lifecycle completion");
    assert_eq!(completed.status, pacgate_api::RunStatus::Completed);

    let artifacts: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT document_id, purpose, state
         FROM agent_run_artifacts
         WHERE run_id = $1
         ORDER BY purpose",
    )
    .bind(run_id)
    .fetch_all(fixture.store.pool())
    .await
    .expect("load generated and edited artifact references");
    assert_eq!(
        artifacts,
        vec![
            (edited.id.0, "edited".to_string(), "completed".to_string()),
            (
                generated.id.0,
                "generated".to_string(),
                "completed".to_string()
            ),
            (
                edited.id.0,
                "replicated".to_string(),
                "completed".to_string()
            ),
        ]
    );
    let artifact_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1
           AND type = 'CUSTOM'
           AND payload ->> 'name' = 'artifact'",
    )
    .bind(run_id)
    .fetch_one(fixture.store.pool())
    .await
    .expect("count artifact replay events");
    assert_eq!(artifact_events, 3);

    sqlx::query(
        "UPDATE agent_runs
         SET finished_at = NOW() - INTERVAL '60 days'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("age artifact lifecycle run for retention");
    fixture
        .store
        .prune_terminal_events(chrono::Utc::now() - chrono::Duration::days(30))
        .await
        .expect("prune completed run events");
    let retained: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_artifacts
         WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_one(fixture.store.pool())
    .await
    .expect("count retained artifact references");
    assert_eq!(
        retained, 3,
        "artifact references must survive event retention"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn unsupported_engine_is_left_for_its_adapter() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "unsupported-engine",
        "deerflow",
        worker_input("adapter-owned input"),
    )
    .await;
    let scope = fixture.primary_scope(fixture.matter_a);
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "pacgate-engine-worker",
        std::time::Duration::from_secs(30),
    );

    let _ = worker
        .claim_next()
        .await
        .expect("claim available Pacgate work");
    let unchanged = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load unsupported engine run");
    assert_eq!(unchanged.status, pacgate_api::RunStatus::Queued);
    assert_eq!(unchanged.lease_owner, None);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn mutating_call_without_end_event_becomes_interrupted_unknown() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "mutating-start-recovery",
        "pacgate",
        worker_input("edit the document"),
    )
    .await;
    let first_dispatches = Arc::new(AtomicUsize::new(0));
    isolate_claimable_run(&fixture, run_id).await;
    let first_worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "crash-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CrashAfterMutatingStartExecutor {
        executions: first_dispatches.clone(),
    }));
    assert!(first_worker.run_once().await.expect("run to crash point"));
    assert_eq!(first_dispatches.load(Ordering::SeqCst), 1);

    let replay_dispatches = Arc::new(AtomicUsize::new(0));
    let recovery_worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "recovery-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: replay_dispatches.clone(),
    }));
    assert!(recovery_worker.run_once().await.expect("recover run"));
    assert_eq!(
        replay_dispatches.load(Ordering::SeqCst),
        0,
        "a persisted mutating START forbids recovery dispatch"
    );

    let scope = fixture.primary_scope(fixture.matter_a);
    let record = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load interrupted run");
    assert_eq!(record.status, pacgate_api::RunStatus::InterruptedUnknown);
    assert_eq!(record.error_code.as_deref(), Some("interrupted_unknown"));
    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list interrupted events");
    let terminal = events
        .iter()
        .find(|event| event.kind == "RUN_ERROR")
        .expect("interrupted run must have a terminal error");
    assert_eq!(terminal.payload["status"], "interrupted_unknown");
    assert_eq!(
        terminal.payload["code"].as_str(),
        record.error_code.as_deref()
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn internal_mutating_start_also_blocks_recovery_dispatch() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "internal-mutating-recovery",
        "pacgate",
        worker_input("recover the operation"),
    )
    .await;
    expire_worker_run(&fixture, run_id).await;
    let scope = fixture.primary_scope(fixture.matter_a);
    fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope,
            kind: "TOOL_CALL_START".to_string(),
            payload: serde_json::json!({
                "runId": run_id,
                "toolCallId": "internal-mutating-call",
                "toolCallName": "edit_document",
                "operationId": "internal-mutating-operation"
            }),
            engine_event_id: Some(format!("{run_id}:internal-mutating:start")),
            operation_id: Some("internal-mutating-operation".to_string()),
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Internal,
        })
        .await
        .expect("persist internal recovery boundary");
    let recovery_events = fixture
        .store
        .list_recovery_tool_starts(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("list internal recovery events");
    assert!(
        recovery_events
            .iter()
            .any(|event| event.kind == "TOOL_CALL_START"
                && event.redaction_class == pacgate_api::RunEventRedaction::Internal),
        "the recovery-only tool-start store method must retain internal boundaries"
    );

    let dispatches = Arc::new(AtomicUsize::new(0));
    isolate_claimable_run(&fixture, run_id).await;
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "internal-boundary-recovery-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: dispatches.clone(),
    }));
    assert!(worker.run_once().await.expect("recover internal boundary"));
    assert_eq!(
        dispatches.load(Ordering::SeqCst),
        0,
        "internal persistence must not weaken the mutating START no-replay rule"
    );
    let interrupted = fixture
        .store
        .get_scoped(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("load internal-boundary run");
    assert_eq!(
        interrupted.status,
        pacgate_api::RunStatus::InterruptedUnknown
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn committed_mutating_call_is_not_replayed() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "mutating-committed-recovery",
        "pacgate",
        worker_input("edit the document once"),
    )
    .await;
    let first_worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "crash-before-replay-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CrashAfterMutatingStartExecutor {
        executions: Arc::new(AtomicUsize::new(0)),
    }));
    isolate_claimable_run(&fixture, run_id).await;
    assert!(first_worker
        .run_once()
        .await
        .expect("persist mutating start"));

    let scope = fixture.primary_scope(fixture.matter_a);
    let record = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load crashed run");
    let sink = pacgate_api::RunEventSink::new(run_id, fixture.store.clone());
    pacgate_agent::AgentEventSink::append(
        &sink,
        mutating_tool_event(
            &pacgate_agent::AgentRunContext {
                run_id,
                matter_id: record.matter_id.clone(),
            },
            pacgate_agent::AgentEventKind::ToolEnd { is_error: false },
        ),
    )
    .await
    .expect("commit mutating end after the start boundary");

    let replay_dispatches = Arc::new(AtomicUsize::new(0));
    let recovery_worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "no-replay-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: replay_dispatches.clone(),
    }));
    assert!(recovery_worker
        .run_once()
        .await
        .expect("recover committed run"));
    assert_eq!(
        replay_dispatches.load(Ordering::SeqCst),
        0,
        "a committed mutating operation is classified by its START and never replayed"
    );

    let interrupted = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load committed interrupted run");
    assert_eq!(
        interrupted.status,
        pacgate_api::RunStatus::InterruptedUnknown
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn recovered_read_only_model_run_can_execute() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "read-only-recovery",
        "pacgate",
        worker_input("list the documents"),
    )
    .await;
    expire_worker_run(&fixture, run_id).await;
    let scope = fixture.primary_scope(fixture.matter_a);
    fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "STEP_STARTED".to_string(),
            payload: serde_json::json!({
                "runId": run_id,
                "stepName": "round-0"
            }),
            engine_event_id: Some(format!("{run_id}:round-0:start")),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("persist prior read-only model progress");

    let executions = Arc::new(AtomicUsize::new(0));
    isolate_claimable_run(&fixture, run_id).await;
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "read-only-recovery-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: executions.clone(),
    }));
    assert!(worker.run_once().await.expect("recover read-only run"));
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    let completed = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load recovered run");
    assert_eq!(completed.status, pacgate_api::RunStatus::Completed);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn worker_heartbeat_continues_during_model_wait() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "heartbeat-during-model",
        "pacgate",
        worker_input("wait for the model"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let worker = Arc::new(
        pacgate_api::RunWorker::new(
            fixture.state.clone(),
            "heartbeat-worker",
            std::time::Duration::from_secs(1),
        )
        .with_executor(Arc::new(PausedCompletingExecutor {
            entered: entered.clone(),
            resume: resume.clone(),
        })),
    );
    let worker_task = {
        let worker = worker.clone();
        tokio::spawn(async move { worker.run_once().await })
    };
    entered.notified().await;

    let scope = fixture.primary_scope(fixture.matter_a);
    let initial = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load initial lease")
        .lease_expires_at
        .expect("initial lease expiry");
    tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
    let renewed = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load renewed lease");
    assert_eq!(renewed.lease_owner.as_deref(), Some("heartbeat-worker"));
    assert!(
        renewed.lease_expires_at.expect("renewed lease expiry") > initial,
        "the background heartbeat must extend the lease during an executor wait"
    );

    resume.notify_one();
    assert!(worker_task
        .await
        .expect("heartbeat worker task")
        .expect("heartbeat worker run"));
    let completed = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load heartbeat-completed run");
    assert_eq!(completed.status, pacgate_api::RunStatus::Completed);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn heartbeat_failure_waits_for_blocked_mutating_executor() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "heartbeat-failure-during-mutation",
        "pacgate",
        worker_input("complete the fenced edit"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let scope = fixture.primary_scope(fixture.matter_a);

    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let edits = Arc::new(AtomicUsize::new(0));
    let mutating_store = Arc::new(BlockingMutatingStore {
        matter_id: scope.matter_id.clone(),
        entered: entered.clone(),
        resume: resume.clone(),
        attempts: Arc::new(AtomicUsize::new(0)),
        edits: edits.clone(),
    });
    let dispatcher = Arc::new(pacgate_agent::ToolDispatcher::new(
        mutating_store.clone(),
        mutating_store.clone(),
        mutating_store,
    ));
    let worker = Arc::new(
        pacgate_api::RunWorker::new(
            fixture.state.clone(),
            "heartbeat-failure-owner",
            std::time::Duration::from_secs(1),
        )
        .with_executor(Arc::new(FencedMutatingExecutor { dispatcher })),
    );
    let worker_task = {
        let worker = worker.clone();
        tokio::spawn(async move { worker.run_once().await })
    };
    entered.notified().await;

    sqlx::query(
        "UPDATE agent_runs
         SET lease_owner = 'replacement-after-heartbeat-loss',
             lease_expires_at = NOW() + INTERVAL '1 minute'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("force the running worker heartbeat to fail");
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(
        !worker_task.is_finished(),
        "a heartbeat error must not cancel or drop the mutating executor"
    );
    assert_eq!(
        edits.load(Ordering::SeqCst),
        0,
        "the external operation must remain safely in flight"
    );

    resume.notify_one();
    let error = worker_task
        .await
        .expect("heartbeat-shielded worker task")
        .expect_err("stale owner must lose terminal ownership");
    assert!(
        error.to_string().contains("lease") || error.to_string().contains("owner"),
        "stale ownership should be the post-dispatch outcome: {error}"
    );
    assert_eq!(
        edits.load(Ordering::SeqCst),
        1,
        "the external operation must complete before the worker settles"
    );
    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list heartbeat-failure events");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "TOOL_CALL_START")
            .count(),
        1
    );
    assert!(
        events.iter().all(|event| event.kind != "TOOL_CALL_END"),
        "the stale worker cannot journal END after heartbeat ownership loss"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn recovered_cancellation_after_abandoned_mutation_is_interrupted_unknown() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "abandoned-mutating-cancellation",
        "pacgate",
        worker_input("edit the document, then cancel safely"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let scope = fixture.primary_scope(fixture.matter_a);

    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let attempts = Arc::new(AtomicUsize::new(0));
    let edits = Arc::new(AtomicUsize::new(0));
    let mutating_store = Arc::new(BlockingMutatingStore {
        matter_id: scope.matter_id.clone(),
        entered: entered.clone(),
        resume: resume.clone(),
        attempts: attempts.clone(),
        edits: edits.clone(),
    });
    let dispatcher = Arc::new(pacgate_agent::ToolDispatcher::new(
        mutating_store.clone(),
        mutating_store.clone(),
        mutating_store,
    ));
    let original_worker = Arc::new(
        pacgate_api::RunWorker::new(
            fixture.state.clone(),
            "abandoned-mutating-owner",
            std::time::Duration::from_secs(30),
        )
        .with_executor(Arc::new(FencedMutatingExecutor { dispatcher })),
    );
    let original_task = {
        let worker = original_worker.clone();
        tokio::spawn(async move { worker.run_once().await })
    };
    entered.notified().await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    let cancellation = fixture
        .store
        .request_cancel(pacgate_api::CancelRun {
            run_id,
            scope: scope.clone(),
            actor: pacgate_api::RunActor {
                principal_id: fixture.user_id.to_string(),
                principal_kind: "user".to_string(),
                actor_user_id: Some(pacgate_core::UserId(fixture.user_id)),
                subject: fixture.user_id.to_string(),
                role: "attorney".to_string(),
            },
        })
        .await
        .expect("persist cancellation while mutation is blocked");
    assert_eq!(cancellation.status, pacgate_api::RunStatus::Cancelling);
    assert!(cancellation.cancel_requested_at.is_some());

    original_task.abort();
    assert!(
        original_task
            .await
            .expect_err("abandoned original worker")
            .is_cancelled(),
        "the original worker must be abandoned before ToolEnd"
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    sqlx::query(
        "UPDATE agent_runs
         SET lease_expires_at = NOW() - INTERVAL '1 second'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("expire the abandoned mutating lease");

    let replacement_dispatches = Arc::new(AtomicUsize::new(0));
    let replacement = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "abandoned-mutation-recovery-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: replacement_dispatches.clone(),
    }));
    let reclaimed = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if replacement
                .run_once()
                .await
                .expect("replacement recovery attempt")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    reclaimed.expect("replacement must eventually reclaim the expired fenced run");

    let terminal = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load abandoned-mutating cancellation terminal state");
    assert_eq!(
        terminal.status,
        pacgate_api::RunStatus::InterruptedUnknown,
        "the persisted START has no committed END or operation result"
    );
    assert_eq!(terminal.error_code.as_deref(), Some("interrupted_unknown"));
    assert_eq!(
        replacement_dispatches.load(Ordering::SeqCst),
        0,
        "the replacement worker must not execute the recovered run"
    );
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "the mutating tool must not be dispatched again"
    );
    assert_eq!(
        edits.load(Ordering::SeqCst),
        0,
        "the abandoned external operation must never commit in this test"
    );
    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("load abandoned mutation journal");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "TOOL_CALL_START")
            .count(),
        1
    );
    assert!(
        events.iter().all(|event| event.kind != "TOOL_CALL_END"),
        "the abandoned operation has no durable completion"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn recovered_cancellation_without_mutation_is_cancelled() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "recovered-ordinary-cancellation",
        "pacgate",
        worker_input("cancel without any mutating operation"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    expire_worker_run(&fixture, run_id).await;
    let scope = fixture.primary_scope(fixture.matter_a);
    fixture
        .store
        .request_cancel(pacgate_api::CancelRun {
            run_id,
            scope: scope.clone(),
            actor: pacgate_api::RunActor {
                principal_id: fixture.user_id.to_string(),
                principal_kind: "user".to_string(),
                actor_user_id: Some(pacgate_core::UserId(fixture.user_id)),
                subject: fixture.user_id.to_string(),
                role: "attorney".to_string(),
            },
        })
        .await
        .expect("persist ordinary recovered cancellation");

    let executions = Arc::new(AtomicUsize::new(0));
    let replacement = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "ordinary-cancellation-recovery-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: executions.clone(),
    }));
    assert!(replacement
        .run_once()
        .await
        .expect("recover ordinary cancellation"));
    assert_eq!(
        executions.load(Ordering::SeqCst),
        0,
        "recovered cancellation must not invoke the executor"
    );
    let terminal = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load ordinary recovered cancellation");
    assert_eq!(terminal.status, pacgate_api::RunStatus::Cancelled);
    assert_eq!(terminal.error_code.as_deref(), Some("cancelled"));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn aborted_worker_owner_stops_heartbeat_and_lease_becomes_reclaimable() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "aborted-owner-heartbeat",
        "pacgate",
        worker_input("wait until the owner is aborted"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let worker = Arc::new(
        pacgate_api::RunWorker::new(
            fixture.state.clone(),
            "aborted-heartbeat-owner",
            std::time::Duration::from_secs(1),
        )
        .with_executor(Arc::new(PausedCompletingExecutor {
            entered: entered.clone(),
            resume: resume.clone(),
        })),
    );
    let worker_task = {
        let worker = worker.clone();
        tokio::spawn(async move { worker.run_once().await })
    };
    entered.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;

    let scope = fixture.primary_scope(fixture.matter_a);
    let before_abort = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load renewed lease")
        .lease_expires_at
        .expect("renewed lease expiry");
    worker_task.abort();
    assert!(
        worker_task
            .await
            .expect_err("aborted task must join as cancelled")
            .is_cancelled(),
        "the owner future must be aborted"
    );
    // A heartbeat already admitted to Postgres may finish after its task is
    // aborted. Let that bounded in-flight request settle, then prove no further
    // renewal occurs.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let settled_after_abort = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load lease after in-flight heartbeat settles")
        .lease_expires_at
        .expect("settled lease expiry");
    assert!(
        settled_after_abort >= before_abort,
        "an already admitted heartbeat may finish, but never renew backwards"
    );
    tokio::time::sleep(std::time::Duration::from_millis(1_300)).await;

    let after_abort = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load lease after owner abort");
    assert_eq!(
        after_abort.lease_expires_at,
        Some(settled_after_abort),
        "once the owner is dropped, no later heartbeat may renew the lease"
    );

    let replacement = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "replacement-after-abort",
        std::time::Duration::from_secs(30),
    );
    let reclaimed = replacement
        .claim_next()
        .await
        .expect("reclaim expired aborted lease")
        .expect("the aborted owner's lease must become reclaimable");
    assert_eq!(reclaimed.run_id, run_id);
    assert_eq!(
        reclaimed.lease_owner.as_deref(),
        Some("replacement-after-abort")
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn controlled_worker_shutdown_releases_the_active_lease() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "controlled-worker-shutdown",
        "pacgate",
        worker_input("stop during the controlled model wait"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let worker = Arc::new(
        pacgate_api::RunWorker::new(
            fixture.state.clone(),
            "controlled-shutdown-owner",
            std::time::Duration::from_secs(30),
        )
        .with_executor(Arc::new(PausedCompletingExecutor {
            entered: entered.clone(),
            resume: resume.clone(),
        })),
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let worker_task = {
        let worker = worker.clone();
        tokio::spawn(async move { worker.run_until_shutdown(shutdown_rx).await })
    };
    entered.notified().await;
    shutdown_tx.send(true).expect("send controlled shutdown");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        !worker_task.is_finished(),
        "controlled shutdown must wait for an admitted executor"
    );
    resume.notify_one();
    worker_task
        .await
        .expect("controlled worker task")
        .expect("controlled worker cleanup");

    let scope = fixture.primary_scope(fixture.matter_a);
    let released = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load shutdown run");
    assert_eq!(released.status, pacgate_api::RunStatus::Completed);
    assert_eq!(released.lease_owner, None);
    assert_eq!(released.lease_expires_at, None);

    let replacement = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "controlled-shutdown-replacement",
        std::time::Duration::from_secs(30),
    );
    let reclaimed = replacement
        .claim_next()
        .await
        .expect("check for released work");
    assert!(
        reclaimed.is_none() || reclaimed.as_ref().map(|record| record.run_id) != Some(run_id),
        "a terminal completed run must never be claimed after controlled shutdown"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn shutdown_waits_for_inflight_claim_then_releases_resulting_lease() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "shutdown-during-claim",
        "pacgate",
        worker_input("claim while shutdown is already pending"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;

    let mut saturated_connections = Vec::new();
    for _ in 0..5 {
        saturated_connections.push(
            fixture
                .store
                .pool()
                .acquire()
                .await
                .expect("saturate the bounded claim pool"),
        );
    }

    let worker = Arc::new(pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "shutdown-claim-owner",
        std::time::Duration::from_secs(30),
    ));
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let worker_task = {
        let worker = worker.clone();
        tokio::spawn(async move { worker.run_until_shutdown(shutdown_rx).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    shutdown_tx
        .send(true)
        .expect("signal shutdown during claim");
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert!(
        !worker_task.is_finished(),
        "shutdown must not drop an admitted claim future"
    );

    drop(saturated_connections);
    worker_task
        .await
        .expect("claim-settled shutdown task")
        .expect("claim-settled shutdown");

    let scope = fixture.primary_scope(fixture.matter_a);
    let settled = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load run after claim-settled shutdown");
    assert!(
        settled.started_at.is_some(),
        "the admitted claim must resolve and prove it was committed before release"
    );
    assert_eq!(settled.lease_owner, None);
    assert_eq!(settled.lease_expires_at, None);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn blocked_mutating_dispatch_persists_cancel_without_waiting() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "fenced-mutating-dispatch",
        "pacgate",
        worker_input("edit the document behind the dispatch fence"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;

    let owner_id = "fenced-mutating-owner";
    let owner = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        owner_id,
        std::time::Duration::from_secs(30),
    );
    let claimed = owner
        .claim_next()
        .await
        .expect("claim fenced mutating run")
        .expect("fenced mutating run");
    assert_eq!(claimed.run_id, run_id);

    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let edits = Arc::new(AtomicUsize::new(0));
    let mutating_store = Arc::new(BlockingMutatingStore {
        matter_id: claimed.matter_id.clone(),
        entered: entered.clone(),
        resume: resume.clone(),
        attempts: Arc::new(AtomicUsize::new(0)),
        edits: edits.clone(),
    });
    let dispatcher = Arc::new(pacgate_agent::ToolDispatcher::new(
        mutating_store.clone(),
        mutating_store.clone(),
        mutating_store,
    ));
    let call = pacgate_core::ToolCall {
        id: "fenced-edit-call".to_string(),
        tool_name: "edit_document".to_string(),
        arguments: serde_json::json!({
            "document_id": Uuid::new_v4(),
            "find": "before",
            "replace": "after"
        }),
    };
    let agent_context = pacgate_agent::AgentRunContext {
        run_id,
        matter_id: claimed.matter_id.clone(),
    };
    let dispatch_context = pacgate_agent::ToolDispatchContext {
        run_id,
        matter_id: claimed.matter_id.clone(),
        operation_id: agent_context.operation_id("round-fence", &call.tool_name, &call.arguments),
    };
    let dispatch_events = fenced_mutating_dispatch_events(&agent_context, &call);
    let operation_id = dispatch_context.operation_id.clone();
    let sink =
        pacgate_api::RunEventSink::owned(run_id, fixture.store.clone(), owner_id.to_string());
    let dispatch_task = {
        let dispatcher = dispatcher.clone();
        tokio::spawn(async move {
            pacgate_agent::AgentEventSink::dispatch_tool(
                &sink,
                &dispatcher,
                &call,
                &dispatch_context,
                dispatch_events,
                fenced_mutating_completion_event(&agent_context, &call),
            )
            .await
        })
    };
    entered.notified().await;

    let scope = fixture.primary_scope(fixture.matter_a);
    let persisted_during_dispatch = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list START committed before external tool return");
    assert_eq!(
        persisted_during_dispatch
            .iter()
            .filter(|event| event.kind == "TOOL_CALL_START")
            .count(),
        1,
        "START must commit before the fenced external side effect begins"
    );

    let cancel_response = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        lifecycle_request(
            &fixture,
            "POST",
            &format!("/api/runs/{run_id}/cancel"),
            None,
        ),
    )
    .await
    .expect("cancellation must commit without waiting for the external operation");
    assert_eq!(cancel_response.status(), StatusCode::OK);
    let cancel_body = response_json(cancel_response).await;
    assert_eq!(cancel_body["status"], "cancelling");
    drop(cancel_body);

    let (cancel_status, cancel_requested_at): (String, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as(
            "SELECT status, cancel_requested_at
             FROM agent_runs
             WHERE id = $1",
        )
        .bind(run_id)
        .fetch_one(fixture.store.pool())
        .await
        .expect("load durable cancellation marker after the client response");
    assert_eq!(cancel_status, "cancelling");
    assert!(
        cancel_requested_at.is_some(),
        "the cancellation request must remain durable after client disconnect"
    );

    sqlx::query(
        "UPDATE agent_runs
         SET lease_expires_at = NOW() - INTERVAL '1 second'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("simulate abrupt lease expiry during fenced dispatch");
    let replacement = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "replacement-fence-owner",
        std::time::Duration::from_secs(30),
    );
    let replacement_claim_worker = replacement.clone();
    let claim_task = tokio::spawn(async move { replacement_claim_worker.claim_next().await });
    let stale_terminal_store = fixture.store.clone();
    let stale_terminal_scope = scope.clone();
    let stale_terminal_task = tokio::spawn(async move {
        stale_terminal_store
            .finalize_owned(
                run_id,
                &stale_terminal_scope,
                owner_id,
                pacgate_api::RunStatus::Failed,
                Some("tool_error"),
                None,
            )
            .await
    });
    let stale_sink =
        pacgate_api::RunEventSink::owned(run_id, fixture.store.clone(), owner_id.to_string());
    let stale_end_event = pacgate_agent::AgentEventEnvelope {
        engine_event_id: format!("{run_id}:fenced-edit-call:end"),
        matter_id: claimed.matter_id.clone(),
        round_id: "round-fence".to_string(),
        tool_call_id: Some("fenced-edit-call".to_string()),
        tool_name: Some("edit_document".to_string()),
        operation_id: Some(operation_id),
        argument_digest: Some("fenced-argument-digest".to_string()),
        result_digest: Some("fenced-result-digest".to_string()),
        kind: pacgate_agent::AgentEventKind::ToolEnd { is_error: true },
    };
    let stale_append_task = tokio::spawn(async move {
        pacgate_agent::AgentEventSink::append(&stale_sink, stale_end_event).await
    });

    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(
        claim_task.is_finished(),
        "replacement claims must skip a candidate while its mutating fence is held"
    );
    let blocked_claim = claim_task
        .await
        .expect("fenced replacement claim")
        .expect("blocked replacement claim operation");
    if let Some(claimed) = blocked_claim {
        assert_ne!(
            claimed.run_id, run_id,
            "the one claim attempt must not select the fenced run"
        );
        fixture
            .store
            .release_lease(
                claimed.run_id,
                &claimed.scope(),
                claimed
                    .lease_owner
                    .as_deref()
                    .expect("a claimed run must have an owner"),
            )
            .await
            .expect("release work claimed after the fenced candidate");
    }
    assert!(
        !stale_terminal_task.is_finished(),
        "terminalization must wait for the mutating fence"
    );
    assert!(
        !stale_append_task.is_finished(),
        "owned event append must wait for the mutating fence"
    );
    assert_eq!(
        edits.load(Ordering::SeqCst),
        0,
        "the controlled external operation is still in flight"
    );

    resume.notify_one();
    let dispatch_result = dispatch_task
        .await
        .expect("fenced dispatch task")
        .expect("fenced dispatch API");
    assert!(dispatch_result.is_error);
    assert_eq!(edits.load(Ordering::SeqCst), 1);

    assert!(matches!(
        stale_terminal_task.await.expect("stale terminal task"),
        Err(pacgate_api::RunStoreError::LeaseLost)
    ));
    assert!(
        stale_append_task
            .await
            .expect("stale owned append task")
            .is_err(),
        "the original owner cannot journal after expiry or replacement"
    );
    let replacement_claim = replacement
        .claim_next()
        .await
        .expect("claim after fence release")
        .expect("replacement must claim on a new attempt after the fence releases");
    assert_eq!(replacement_claim.run_id, run_id);
    assert_eq!(
        replacement_claim.lease_owner.as_deref(),
        Some("replacement-fence-owner")
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn dropped_dispatch_fence_acquisition_does_not_leave_a_session_lock() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "dropped-fence-acquisition",
        "pacgate",
        worker_input("acquire the dispatch fence"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let owner_id = "dropped-fence-owner";
    let owner = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        owner_id,
        std::time::Duration::from_secs(30),
    );
    assert_eq!(
        owner
            .claim_next()
            .await
            .expect("claim dropped-acquisition run")
            .expect("dropped-acquisition run")
            .run_id,
        run_id
    );

    sqlx::query(
        "CREATE OR REPLACE FUNCTION public.pg_try_advisory_lock(key bigint)
         RETURNS boolean
         LANGUAGE plpgsql
         AS $$
         DECLARE
             acquired boolean;
         BEGIN
             acquired := pg_catalog.pg_try_advisory_lock(key);
             IF acquired THEN
                 PERFORM pg_sleep(0.5);
             END IF;
             RETURN acquired;
         END
         $$",
    )
    .execute(fixture.store.pool())
    .await
    .expect("install delayed session-lock probe");

    let application_name = format!("run-plane-dropped-fence-{}", Uuid::new_v4());
    let delayed_pool = delayed_fence_pool(application_name.clone()).await;
    let delayed_store = Arc::new(pacgate_api::RunStore::new(delayed_pool.clone()));
    let scope = fixture.primary_scope(fixture.matter_a);
    let events = vec![pacgate_api::RunEventDraft {
        run_id,
        scope,
        kind: "TOOL_CALL_START".to_string(),
        payload: serde_json::json!({
            "runId": run_id,
            "toolCallId": "dropped-fence-call",
            "toolCallName": "edit_document",
            "operationId": "dropped-fence-operation"
        }),
        engine_event_id: Some(format!("{run_id}:dropped-fence-call:start")),
        operation_id: Some("dropped-fence-operation".to_string()),
        event_source: pacgate_api::RunEventSource::Engine,
        redaction_class: pacgate_api::RunEventRedaction::Safe,
    }];
    let acquisition_task = tokio::spawn(async move {
        delayed_store
            .append_batch_and_dispatch_owned(events, owner_id, || async {})
            .await
    });

    let mut observer = fixture
        .store
        .pool()
        .acquire()
        .await
        .expect("acquire session-lock observer");
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let available: bool =
                sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1::text, 0))")
                    .bind(run_id.to_string())
                    .fetch_one(&mut *observer)
                    .await
                    .expect("observe dispatch-fence acquisition");
            if !available {
                break;
            }
            let unlocked: bool =
                sqlx::query_scalar("SELECT pg_advisory_unlock(hashtextextended($1::text, 0))")
                    .bind(run_id.to_string())
                    .fetch_one(&mut *observer)
                    .await
                    .expect("release probe of dispatch fence");
            assert!(unlocked, "the observer must own its probe lock");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Postgres must acquire the dispatch lock before returning its reply");

    acquisition_task.abort();
    assert!(
        acquisition_task
            .await
            .expect_err("aborted acquisition must not finish")
            .is_cancelled(),
        "the acquisition future must be dropped at the ambiguous reply window"
    );

    let released = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let acquired: bool =
                sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1::text, 0))")
                    .bind(run_id.to_string())
                    .fetch_one(&mut *observer)
                    .await
                    .expect("probe released dispatch fence");
            if acquired {
                let unlocked: bool =
                    sqlx::query_scalar("SELECT pg_advisory_unlock(hashtextextended($1::text, 0))")
                        .bind(run_id.to_string())
                        .fetch_one(&mut *observer)
                        .await
                        .expect("release post-drop probe lock");
                assert!(unlocked, "the observer must own its post-drop probe lock");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok();

    sqlx::query(
        "SELECT pg_terminate_backend(pid)
         FROM pg_stat_activity
         WHERE application_name = $1",
    )
    .bind(&application_name)
    .execute(fixture.store.pool())
    .await
    .expect("terminate any stale delayed-fence backend");
    delayed_pool.close().await;
    sqlx::query("DROP FUNCTION public.pg_try_advisory_lock(bigint)")
        .execute(fixture.store.pool())
        .await
        .expect("remove delayed session-lock probe");
    drop(observer);

    assert!(
        released,
        "dropping an unconfirmed acquisition must close the physical connection"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn claim_next_skips_a_fenced_run_and_claims_later_work() {
    let fixture = run_plane_fixture().await;
    let older_id = create_worker_run(
        &fixture,
        "older-fenced-run",
        "pacgate",
        worker_input("stay fenced"),
    )
    .await;
    let later_id = create_worker_run(
        &fixture,
        "later-claimable-run",
        "pacgate",
        worker_input("claim this despite the older fence"),
    )
    .await;
    sqlx::query(
        "UPDATE agent_runs
         SET created_at = CASE
             WHEN id = $1 THEN TIMESTAMPTZ '1900-01-01 00:00:00+00'
             ELSE TIMESTAMPTZ '1900-01-02 00:00:00+00'
         END
         WHERE id IN ($1, $2)",
    )
    .bind(older_id)
    .bind(later_id)
    .execute(fixture.store.pool())
    .await
    .expect("order fenced and later runs");

    let mut older_fence = fixture
        .store
        .pool()
        .acquire()
        .await
        .expect("acquire older run fence");
    sqlx::query("SELECT pg_advisory_lock(hashtextextended($1::text, 0))")
        .bind(older_id.to_string())
        .execute(&mut *older_fence)
        .await
        .expect("hold older dispatch fence");

    let worker_id = "later-work-claim-worker";
    let claim = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        fixture
            .store
            .claim_next(worker_id, std::time::Duration::from_secs(30)),
    )
    .await;
    let unlocked: bool =
        sqlx::query_scalar("SELECT pg_advisory_unlock(hashtextextended($1::text, 0))")
            .bind(older_id.to_string())
            .fetch_one(&mut *older_fence)
            .await
            .expect("release older dispatch fence");
    assert!(unlocked, "the test connection must own the older fence");
    drop(older_fence);

    let claimed = claim
        .expect("claim must not spin forever on the older fenced run")
        .expect("claim later queued work")
        .expect("later queued work");
    assert_eq!(
        claimed.run_id, later_id,
        "one claim attempt must skip the fenced candidate and return later work"
    );
    assert_eq!(claimed.lease_owner.as_deref(), Some(worker_id));

    let scope = fixture.primary_scope(fixture.matter_a);
    let older = fixture
        .store
        .get_scoped(older_id, &scope)
        .await
        .expect("load older fenced run");
    assert_eq!(older.status, pacgate_api::RunStatus::Queued);
    assert_eq!(older.lease_owner, None);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn bounded_pool_contention_keeps_heartbeat_live_while_fence_waiters_retry() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "bounded-pool-fence-waiters",
        "pacgate",
        worker_input("hold the mutating fence"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let scope = fixture.primary_scope(fixture.matter_a);
    let pool = migrated_pool_with_connections(2).await;
    let store = Arc::new(pacgate_api::RunStore::new(pool));
    let owner_id = "bounded-pool-owner";
    let claimed = store
        .claim_next(owner_id, std::time::Duration::from_secs(30))
        .await
        .expect("claim bounded pool run")
        .expect("bounded pool run available");
    assert_eq!(claimed.run_id, run_id);

    let events = vec![
        pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "TOOL_CALL_START".to_string(),
            payload: serde_json::json!({
                "runId": run_id,
                "toolCallId": "bounded-pool-call",
                "toolCallName": "edit_document",
                "operationId": "bounded-pool-operation"
            }),
            engine_event_id: Some(format!("{run_id}:bounded-pool-call:start")),
            operation_id: Some("bounded-pool-operation".to_string()),
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        },
        pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "TOOL_CALL_ARGS".to_string(),
            payload: serde_json::json!({
                "runId": run_id,
                "toolCallId": "bounded-pool-call",
                "toolCallName": "edit_document",
                "operationId": "bounded-pool-operation",
                "delta": "{\"argumentDigest\":\"bounded-digest\",\"argumentsRedacted\":true}"
            }),
            engine_event_id: Some(format!("{run_id}:bounded-pool-call")),
            operation_id: Some("bounded-pool-operation".to_string()),
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        },
    ];
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let fence_task = {
        let store = store.clone();
        let entered = entered.clone();
        let resume = resume.clone();
        tokio::spawn(async move {
            store
                .append_batch_and_dispatch_owned(events, owner_id, || async move {
                    entered.notify_one();
                    resume.notified().await;
                })
                .await
        })
    };
    entered.notified().await;

    let actor = pacgate_api::RunActor {
        principal_id: fixture.user_id.to_string(),
        principal_kind: "user".to_string(),
        actor_user_id: Some(pacgate_core::UserId(fixture.user_id)),
        subject: fixture.user_id.to_string(),
        role: "attorney".to_string(),
    };
    let mut cancel_tasks = Vec::new();
    for _ in 0..3 {
        let store = store.clone();
        let scope = scope.clone();
        let actor = actor.clone();
        cancel_tasks.push(tokio::spawn(async move {
            store
                .request_cancel(pacgate_api::CancelRun {
                    run_id,
                    scope,
                    actor,
                })
                .await
        }));
    }

    let heartbeat = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        store.heartbeat(run_id, &scope, owner_id, std::time::Duration::from_secs(30)),
    )
    .await
    .expect("heartbeat must obtain the only retry connection")
    .expect("heartbeat query");
    assert!(heartbeat, "owner heartbeat must renew during contention");
    assert!(
        cancel_tasks.iter().all(|task| !task.is_finished()),
        "more cancel contenders than free pool capacity must remain waiting"
    );

    sqlx::query(
        "UPDATE agent_runs
         SET lease_expires_at = NOW() - INTERVAL '1 second'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("expire lease while the fence is held");

    let mut claim_tasks = Vec::new();
    for worker_number in 0..2 {
        let store = store.clone();
        let worker_id = format!("bounded-replacement-{worker_number}");
        claim_tasks.push(tokio::spawn(async move {
            store
                .claim_next(&worker_id, std::time::Duration::from_secs(30))
                .await
        }));
    }
    let stale_append = {
        let store = store.clone();
        let scope = scope.clone();
        tokio::spawn(async move {
            store
                .append_batch_owned(
                    vec![pacgate_api::RunEventDraft {
                        run_id,
                        scope,
                        kind: "TOOL_CALL_END".to_string(),
                        payload: serde_json::json!({
                            "runId": run_id,
                            "toolCallId": "bounded-pool-call",
                            "toolCallName": "edit_document",
                            "operationId": "bounded-pool-operation",
                            "result": { "ok": true, "resultDigest": "bounded-result" }
                        }),
                        engine_event_id: Some(format!("{run_id}:bounded-pool-call:end")),
                        operation_id: Some("bounded-pool-operation".to_string()),
                        event_source: pacgate_api::RunEventSource::Engine,
                        redaction_class: pacgate_api::RunEventRedaction::Safe,
                    }],
                    owner_id,
                )
                .await
        })
    };

    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        claim_tasks.iter().all(|task| task.is_finished()) && !stale_append.is_finished(),
        "claims must skip the fenced candidate while owned append still waits without a pool connection"
    );
    let second_heartbeat = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        store.heartbeat(run_id, &scope, owner_id, std::time::Duration::from_secs(30)),
    )
    .await
    .expect("heartbeat must remain pool-available with more than two waiters")
    .expect("second heartbeat query");
    assert!(
        second_heartbeat,
        "the retrying owner heartbeat must still update the expired lease"
    );
    sqlx::query(
        "UPDATE agent_runs
         SET lease_expires_at = NOW() - INTERVAL '1 second'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("leave the lease expired after proving heartbeat pool access");

    resume.notify_one();
    fence_task
        .await
        .expect("bounded fence task")
        .expect("bounded fence dispatch");
    for task in cancel_tasks {
        task.await
            .expect("cancel contention task")
            .expect("cancel after fence release");
    }
    for task in claim_tasks {
        let claim = task
            .await
            .expect("replacement claim contention task")
            .expect("replacement claim operation");
        if let Some(claimed) = claim {
            assert_ne!(
                claimed.run_id, run_id,
                "a replacement attempt must not claim the fenced run"
            );
            store
                .release_lease(
                    claimed.run_id,
                    &claimed.scope(),
                    claimed
                        .lease_owner
                        .as_deref()
                        .expect("a claimed run must have an owner"),
                )
                .await
                .expect("release unrelated work claimed past the fenced candidate");
        }
    }
    assert!(
        stale_append
            .await
            .expect("stale append contention task")
            .is_err(),
        "an expired/cancelled owner cannot append after the fence releases"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn cancellation_before_start_append_blocks_journal_and_dispatch() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "cancel-before-start-append",
        "pacgate",
        worker_input("list documents after the safe boundary"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let worker_id = "start-boundary-worker";
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        worker_id,
        std::time::Duration::from_secs(30),
    );
    let claimed = worker
        .claim_next()
        .await
        .expect("claim boundary run")
        .expect("boundary run available");
    assert_eq!(claimed.run_id, run_id);

    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let sink = GatedToolStartSink {
        inner: pacgate_api::RunEventSink::owned(run_id, fixture.store.clone(), worker_id),
        entered: entered.clone(),
        resume: resume.clone(),
    };
    let dispatches = Arc::new(AtomicUsize::new(0));
    let dispatcher_store = Arc::new(BoundaryDispatchStore {
        dispatches: dispatches.clone(),
    });
    let dispatcher = Arc::new(pacgate_agent::ToolDispatcher::new(
        dispatcher_store.clone(),
        dispatcher_store.clone(),
        dispatcher_store,
    ));
    let (base_url, server) = spawn_boundary_tool_calling_server(fixture.matter_a);
    let router = Arc::new(boundary_test_router(&base_url));
    let agent_loop = Arc::new(pacgate_agent::AgentLoop::new(router.clone(), dispatcher));
    let context = pacgate_agent::AgentRunContext {
        run_id,
        matter_id: claimed.matter_id.clone(),
    };
    let cancellation =
        pacgate_api::RunStoreCancellation::new(fixture.store.clone(), &claimed, worker_id);
    let agent_task = tokio::spawn(async move {
        agent_loop
            .run_with_router_and_control(
                &router,
                Vec::new(),
                "list the documents",
                None,
                &context,
                &sink,
                &cancellation,
            )
            .await
    });
    entered.notified().await;

    let scope = fixture.primary_scope(fixture.matter_a);
    fixture
        .store
        .request_cancel(pacgate_api::CancelRun {
            run_id,
            scope: scope.clone(),
            actor: pacgate_api::RunActor {
                principal_id: fixture.user_id.to_string(),
                principal_kind: "user".to_string(),
                actor_user_id: Some(pacgate_core::UserId(fixture.user_id)),
                subject: fixture.user_id.to_string(),
                role: "attorney".to_string(),
            },
        })
        .await
        .expect("cancel between the activity check and START append");
    resume.notify_one();
    let error = agent_task
        .await
        .expect("agent task")
        .expect_err("owned START append must reject cancellation");
    server.join().expect("boundary model server");
    assert!(
        error.to_string().contains("cancell"),
        "the sink error must preserve the cancellation cause: {error}"
    );
    assert_eq!(
        dispatches.load(Ordering::SeqCst),
        0,
        "the tool must not dispatch after the START append is rejected"
    );
    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list boundary events");
    assert!(
        events.iter().all(|event| event.kind != "TOOL_CALL_START"),
        "a cancelling owner cannot commit a START"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn cancellation_after_start_append_still_blocks_dispatch() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "cancel-after-start-append",
        "pacgate",
        worker_input("list documents after the committed boundary"),
    )
    .await;
    isolate_claimable_run(&fixture, run_id).await;
    let worker_id = "post-start-boundary-worker";
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        worker_id,
        std::time::Duration::from_secs(30),
    );
    let claimed = worker
        .claim_next()
        .await
        .expect("claim post-start boundary run")
        .expect("post-start run available");
    assert_eq!(claimed.run_id, run_id);

    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let sink = GatedAfterToolStartSink {
        inner: pacgate_api::RunEventSink::owned(run_id, fixture.store.clone(), worker_id),
        entered: entered.clone(),
        resume: resume.clone(),
    };
    let dispatches = Arc::new(AtomicUsize::new(0));
    let dispatcher_store = Arc::new(BoundaryDispatchStore {
        dispatches: dispatches.clone(),
    });
    let dispatcher = Arc::new(pacgate_agent::ToolDispatcher::new(
        dispatcher_store.clone(),
        dispatcher_store.clone(),
        dispatcher_store,
    ));
    let (base_url, server) = spawn_boundary_tool_calling_server(fixture.matter_a);
    let router = Arc::new(boundary_test_router(&base_url));
    let agent_loop = Arc::new(pacgate_agent::AgentLoop::new(router.clone(), dispatcher));
    let context = pacgate_agent::AgentRunContext {
        run_id,
        matter_id: claimed.matter_id.clone(),
    };
    let cancellation =
        pacgate_api::RunStoreCancellation::new(fixture.store.clone(), &claimed, worker_id);
    let agent_task = tokio::spawn(async move {
        agent_loop
            .run_with_router_and_control(
                &router,
                Vec::new(),
                "list the documents",
                None,
                &context,
                &sink,
                &cancellation,
            )
            .await
    });
    entered.notified().await;

    let scope = fixture.primary_scope(fixture.matter_a);
    fixture
        .store
        .request_cancel(pacgate_api::CancelRun {
            run_id,
            scope: scope.clone(),
            actor: pacgate_api::RunActor {
                principal_id: fixture.user_id.to_string(),
                principal_kind: "user".to_string(),
                actor_user_id: Some(pacgate_core::UserId(fixture.user_id)),
                subject: fixture.user_id.to_string(),
                role: "attorney".to_string(),
            },
        })
        .await
        .expect("cancel after START commit but before dispatch");
    resume.notify_one();
    let error = agent_task
        .await
        .expect("agent task")
        .expect_err("post-START activity check must reject cancellation");
    server.join().expect("post-start model server");
    assert!(
        error.to_string().contains("cancel"),
        "post-append boundary error must name cancellation: {error}"
    );
    assert_eq!(
        dispatches.load(Ordering::SeqCst),
        0,
        "the post-START ensure_run_active must still prevent dispatch"
    );
    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list post-start events");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "TOOL_CALL_START")
            .count(),
        1,
        "the START batch committed before cancellation and stays journaled"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn cancel_requested_before_next_round_marks_cancelled() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "boundary-cancel",
        "pacgate",
        worker_input("do the next safe step"),
    )
    .await;
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let dispatches = Arc::new(AtomicUsize::new(0));
    let worker = Arc::new(
        pacgate_api::RunWorker::new(
            fixture.state.clone(),
            "cancellation-worker",
            std::time::Duration::from_secs(30),
        )
        .with_executor(Arc::new(CancelBeforeToolExecutor {
            entered: entered.clone(),
            resume: resume.clone(),
            dispatches: dispatches.clone(),
        })),
    );
    isolate_claimable_run(&fixture, run_id).await;
    let worker_task = {
        let worker = worker.clone();
        tokio::spawn(async move { worker.run_once().await })
    };
    entered.notified().await;

    let scope = fixture.primary_scope(fixture.matter_a);
    fixture
        .store
        .request_cancel(pacgate_api::CancelRun {
            run_id,
            scope: scope.clone(),
            actor: pacgate_api::RunActor {
                principal_id: fixture.user_id.to_string(),
                principal_kind: "user".to_string(),
                actor_user_id: Some(pacgate_core::UserId(fixture.user_id)),
                subject: fixture.user_id.to_string(),
                role: "attorney".to_string(),
            },
        })
        .await
        .expect("request cancellation at the next round");
    resume.notify_one();
    assert!(
        worker_task
            .await
            .expect("worker task")
            .expect("worker executes"),
        "the test worker must claim the oldest run"
    );
    assert_eq!(
        dispatches.load(Ordering::SeqCst),
        0,
        "cancellation must stop before the next tool is dispatched"
    );
    let cancelled = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load cancelled run");
    assert_eq!(cancelled.status, pacgate_api::RunStatus::Cancelled);
    assert_eq!(cancelled.error_code.as_deref(), Some("cancelled"));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn lease_owner_fence_cannot_write_terminal_state() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "terminal-owner-fence",
        "pacgate",
        worker_input("write terminal state"),
    )
    .await;
    expire_worker_run(&fixture, run_id).await;
    let owner = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "current-worker",
        std::time::Duration::from_secs(30),
    );
    isolate_claimable_run(&fixture, run_id).await;
    let claimed = owner
        .claim_next()
        .await
        .expect("claim owner-fence run")
        .expect("an expired run must be claimed");
    assert_eq!(claimed.run_id, run_id);
    let scope = fixture.primary_scope(fixture.matter_a);
    let context = pacgate_agent::AgentRunContext {
        run_id,
        matter_id: claimed.matter_id.clone(),
    };
    let sink = pacgate_api::RunEventSink::owned(run_id, fixture.store.clone(), "current-worker");
    let (_, final_event) = final_agent_event(&context, "final text before terminal state");
    pacgate_agent::AgentEventSink::append(&sink, final_event)
        .await
        .expect("persist final text evidence");

    let fenced = fixture
        .store
        .finalize_owned(
            run_id,
            &scope,
            "stale-worker",
            pacgate_api::RunStatus::Completed,
            None,
            None,
        )
        .await;
    assert!(matches!(fenced, Err(pacgate_api::RunStoreError::LeaseLost)));
    let unchanged = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load fenced run");
    assert_eq!(unchanged.status, pacgate_api::RunStatus::Running);
    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list fenced events");
    assert!(
        events
            .iter()
            .all(|event| event.kind != "RUN_FINISHED" && event.kind != "RUN_ERROR"),
        "a non-owner cannot publish a terminal event"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn stale_worker_cannot_append_end_after_lease_takeover() {
    let fixture = run_plane_fixture().await;
    let run_id = create_worker_run(
        &fixture,
        "stale-end-takeover",
        "pacgate",
        worker_input("take over this run"),
    )
    .await;
    expire_worker_run(&fixture, run_id).await;
    isolate_claimable_run(&fixture, run_id).await;
    let original = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "original-event-owner",
        std::time::Duration::from_secs(30),
    );
    let claimed = original
        .claim_next()
        .await
        .expect("claim original owner")
        .expect("original lease");
    assert_eq!(claimed.run_id, run_id);
    let scope = fixture.primary_scope(fixture.matter_a);
    let context = pacgate_agent::AgentRunContext {
        run_id,
        matter_id: claimed.matter_id.clone(),
    };
    let stale_sink =
        pacgate_api::RunEventSink::owned(run_id, fixture.store.clone(), "original-event-owner");
    pacgate_agent::AgentEventSink::append(
        &stale_sink,
        mutating_tool_event(&context, pacgate_agent::AgentEventKind::ToolStart),
    )
    .await
    .expect("persist original START");

    sqlx::query(
        "UPDATE agent_runs
         SET lease_expires_at = NOW() - INTERVAL '1 second'
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("expire original owner");
    let replacement = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "replacement-event-owner",
        std::time::Duration::from_secs(30),
    );
    let takeover = replacement
        .claim_next()
        .await
        .expect("take stale lease")
        .expect("replacement lease");
    assert_eq!(takeover.run_id, run_id);

    let stale_end = pacgate_agent::AgentEventSink::append(
        &stale_sink,
        mutating_tool_event(
            &context,
            pacgate_agent::AgentEventKind::ToolEnd { is_error: false },
        ),
    )
    .await;
    assert!(stale_end.is_err(), "a stale owner must not append TOOL_END");
    let stale_terminal = fixture
        .store
        .finalize_owned(
            run_id,
            &scope,
            "original-event-owner",
            pacgate_api::RunStatus::Failed,
            Some("tool_error"),
            None,
        )
        .await;
    assert!(matches!(
        stale_terminal,
        Err(pacgate_api::RunStoreError::LeaseLost)
    ));
    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list takeover events");
    assert!(
        events.iter().all(|event| event.kind != "TOOL_CALL_END"),
        "stale END data must not commit"
    );
    assert!(
        events
            .iter()
            .all(|event| event.kind != "RUN_FINISHED" && event.kind != "RUN_ERROR"),
        "stale terminal data must not commit"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn terminal_events_use_persisted_status_and_message() {
    let fixture = run_plane_fixture().await;
    let scope = fixture.primary_scope(fixture.matter_a);

    let completed_id = create_worker_run(
        &fixture,
        "terminal-finished-event",
        "pacgate",
        worker_input("complete this run"),
    )
    .await;
    let completed_worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "completed-terminal-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(CompletingExecutor {
        executions: Arc::new(AtomicUsize::new(0)),
    }));
    isolate_claimable_run(&fixture, completed_id).await;
    assert!(completed_worker
        .run_once()
        .await
        .expect("complete durable run"));
    let completed = fixture
        .store
        .get_scoped(completed_id, &scope)
        .await
        .expect("load completed record");
    let completed_events = fixture
        .store
        .list_events(completed_id, &scope, 0)
        .await
        .expect("list completed events");
    let finished = completed_events
        .iter()
        .find(|event| event.kind == "RUN_FINISHED")
        .expect("completed terminal event");
    assert_eq!(finished.payload["status"], completed.status.as_str());
    assert_eq!(completed.error_code, None);
    assert_eq!(completed.error_message, None);
    assert!(finished.payload["code"].is_null());
    assert!(finished.payload["message"].is_null());

    let failed_id = create_worker_run(
        &fixture,
        "terminal-error-event",
        "pacgate",
        worker_input("fail this run"),
    )
    .await;
    let failed_worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "failed-terminal-worker",
        std::time::Duration::from_secs(30),
    )
    .with_executor(Arc::new(FailingExecutor));
    isolate_claimable_run(&fixture, failed_id).await;
    assert!(failed_worker.run_once().await.expect("fail durable run"));
    let failed = fixture
        .store
        .get_scoped(failed_id, &scope)
        .await
        .expect("load failed record");
    assert_eq!(failed.status, pacgate_api::RunStatus::Failed);
    assert_eq!(failed.error_code.as_deref(), Some("model_error"));
    let failed_events = fixture
        .store
        .list_events(failed_id, &scope, 0)
        .await
        .expect("list failed events");
    let error = failed_events
        .iter()
        .find(|event| event.kind == "RUN_ERROR")
        .expect("failed terminal event");
    assert_eq!(error.payload["status"], failed.status.as_str());
    assert_eq!(error.payload["code"].as_str(), failed.error_code.as_deref());
    assert_eq!(
        error.payload["message"].as_str(),
        failed.error_message.as_deref()
    );
    assert!(!serde_json::to_string(&error.payload)
        .expect("terminal payload JSON")
        .contains("secret-provider-token"));

    cleanup_fixture(&fixture).await;
}

async fn insert_retention_run(
    fixture: &RunPlaneFixture,
    label: &str,
    status: &str,
    finished_at: Option<chrono::DateTime<chrono::Utc>>,
    event_kinds: &[&str],
) -> Uuid {
    let run_id = Uuid::new_v4();
    let event_count = i64::try_from(event_kinds.len()).expect("retention event count fits i64");
    let created_at = finished_at.unwrap_or_else(chrono::Utc::now) - chrono::Duration::hours(1);
    let error_code = (status == "failed").then_some("model_error");
    let error_message =
        (status == "failed").then_some("The model provider could not complete the run.");

    sqlx::query(
        "INSERT INTO agent_runs (
            id,
            tenant_id,
            matter_id,
            principal_kind,
            principal_id,
            actor_user_id,
            thread_id,
            client_run_key,
            engine,
            engine_run_id,
            engine_checkpoint_id,
            authority_source,
            status,
            engine_status,
            model_id,
            input_event_id,
            input_payload,
            dispatch_context,
            last_event_sequence,
            error_code,
            error_message,
            created_at,
            started_at,
            finished_at,
            updated_at
        ) VALUES (
            $1, $2, $3, 'user', $4, $5,
            $6, $7, 'pacgate', $8, $9, 'pacgate',
            $10, $11, 'retention-model', $12, $13, $14,
            $15, $16, $17, $18, $18, $19, $18
        )",
    )
    .bind(run_id)
    .bind(fixture.tenant_id)
    .bind(fixture.matter_a)
    .bind(fixture.user_id.to_string())
    .bind(fixture.user_id)
    .bind(format!("retention-thread-{label}-{run_id}"))
    .bind(format!("retention-key-{label}-{run_id}"))
    .bind(format!("engine-run-{label}-{run_id}"))
    .bind(format!("checkpoint-{label}-{run_id}"))
    .bind(status)
    .bind(format!("engine-{status}"))
    .bind(format!("input-event-{label}-{run_id}"))
    .bind(serde_json::json!({
        "prompt": format!("retention input {label}"),
        "mustRemainPrivate": true
    }))
    .bind(serde_json::json!({
        "tenantId": fixture.tenant_id,
        "matterId": fixture.matter_a,
        "retentionMarker": label
    }))
    .bind(event_count)
    .bind(error_code)
    .bind(error_message)
    .bind(created_at)
    .bind(finished_at)
    .execute(fixture.store.pool())
    .await
    .expect("insert retention run");

    for (index, kind) in event_kinds.iter().enumerate() {
        let sequence = i64::try_from(index + 1).expect("retention sequence fits i64");
        sqlx::query(
            "INSERT INTO agent_run_events (
                run_id,
                tenant_id,
                matter_id,
                sequence,
                type,
                payload,
                created_at,
                engine_event_id,
                event_source,
                redaction_class
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'run_plane', 'safe')",
        )
        .bind(run_id)
        .bind(fixture.tenant_id)
        .bind(fixture.matter_a)
        .bind(sequence)
        .bind(kind)
        .bind(serde_json::json!({
            "runId": run_id,
            "retentionMarker": label,
            "sequence": sequence
        }))
        .bind(created_at + chrono::Duration::milliseconds(sequence))
        .bind(format!("{run_id}:retention:{sequence}"))
        .execute(fixture.store.pool())
        .await
        .expect("insert retention event");
    }

    run_id
}

async fn retention_event_count(fixture: &RunPlaneFixture, run_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_one(fixture.store.pool())
    .await
    .expect("count retention events")
}

async fn mark_retention_run_as_legacy_pruned(
    fixture: &RunPlaneFixture,
    run_id: Uuid,
    last_event_sequence: i64,
    watermark: i64,
) {
    let updated = sqlx::query(
        "UPDATE agent_runs
         SET events_pruned_at = NOW(),
             last_event_sequence = $2,
             events_pruned_through_sequence = $3
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(last_event_sequence)
    .bind(watermark)
    .execute(fixture.store.pool())
    .await
    .expect("mark retention run as legacy pruned");
    assert_eq!(updated.rows_affected(), 1);
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_migration_backfills_legacy_pruned_run_without_events() {
    let fixture = run_plane_fixture().await;
    let run_id = insert_retention_run(
        &fixture,
        "legacy-pruned-empty",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(45)),
        &[],
    )
    .await;
    let last_event_sequence = 5;
    mark_retention_run_as_legacy_pruned(&fixture, run_id, last_event_sequence, 0).await;
    sqlx::query(
        "DELETE FROM pacgate_core_migrations
         WHERE migration_id = '011_agent_run_plane_destructive_v1'",
    )
    .execute(fixture.store.pool())
    .await
    .expect("make versioned repair eligible for isolated test");

    pacgate_tenant::run_migrations(fixture.store.pool())
        .await
        .expect("backfill legacy pruned run without retained events");

    let scope = fixture.primary_scope(fixture.matter_a);
    let record = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load backfilled legacy pruned run");
    assert_eq!(record.last_event_sequence, last_event_sequence);
    assert_eq!(record.events_pruned_through_sequence, last_event_sequence);
    let subsequent = fixture
        .store
        .prune_terminal_events(chrono::Utc::now() - chrono::Duration::days(30))
        .await
        .expect("subsequent prune after watermark backfill");
    assert_eq!(subsequent.runs_examined, 0);
    assert_eq!(subsequent.events_deleted, 0);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_migration_backfills_legacy_pruned_run_with_retained_audit() {
    let fixture = run_plane_fixture().await;
    let scope = fixture.primary_scope(fixture.matter_a);
    let cutoff = chrono::Utc::now() - chrono::Duration::days(30);
    let run_id = insert_retention_run(
        &fixture,
        "legacy-pruned-retained-audit",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(45)),
        &["RUN_STARTED", "RUN_FINISHED"],
    )
    .await;
    let initial_prune = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("create legacy marked run with no retained events");
    assert_eq!(initial_prune.runs_examined, 1);
    assert_eq!(initial_prune.events_deleted, 2);
    let audit = fixture
        .store
        .append_replay_audit(run_id, &scope, "legacy-retained-audit")
        .await
        .expect("append audit after the legacy prune");
    let retained_sequence = audit.sequence;
    assert!(retained_sequence > 1);
    let legacy = sqlx::query(
        "UPDATE agent_runs
         SET events_pruned_through_sequence = 0
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(fixture.store.pool())
    .await
    .expect("emulate migration 011's initial zero watermark");
    assert_eq!(legacy.rows_affected(), 1);
    sqlx::query(
        "DELETE FROM pacgate_core_migrations
         WHERE migration_id = '011_agent_run_plane_destructive_v1'",
    )
    .execute(fixture.store.pool())
    .await
    .expect("make retained-audit repair eligible for isolated test");

    pacgate_tenant::run_migrations(fixture.store.pool())
        .await
        .expect("backfill legacy pruned run with retained audit");

    let backfilled = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load legacy run with retained audit");
    assert_eq!(
        backfilled.events_pruned_through_sequence,
        retained_sequence - 1
    );
    assert_eq!(retention_event_count(&fixture, run_id).await, 1);

    let prune = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("prune retained audit after watermark backfill");
    assert_eq!(prune.runs_examined, 1);
    assert_eq!(prune.events_deleted, 1);
    assert_eq!(retention_event_count(&fixture, run_id).await, 0);
    let pruned = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load run after retained audit pruning");
    assert_eq!(pruned.events_pruned_through_sequence, retained_sequence);

    let subsequent = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("later prune after retained audit deletion");
    assert_eq!(subsequent.runs_examined, 0);
    assert_eq!(subsequent.events_deleted, 0);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_migration_backfill_is_idempotent_and_preserves_positive_watermark() {
    let fixture = run_plane_fixture().await;
    let backfilled_run = insert_retention_run(
        &fixture,
        "legacy-pruned-idempotent",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(45)),
        &[],
    )
    .await;
    let positive_run = insert_retention_run(
        &fixture,
        "positive-watermark",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(45)),
        &[],
    )
    .await;
    mark_retention_run_as_legacy_pruned(&fixture, backfilled_run, 4, 0).await;
    mark_retention_run_as_legacy_pruned(&fixture, positive_run, 4, 2).await;
    sqlx::query(
        "DELETE FROM pacgate_core_migrations
         WHERE migration_id = '011_agent_run_plane_destructive_v1'",
    )
    .execute(fixture.store.pool())
    .await
    .expect("make idempotent repair eligible for isolated test");

    pacgate_tenant::run_migrations(fixture.store.pool())
        .await
        .expect("first retention watermark migration rerun");
    let scope = fixture.primary_scope(fixture.matter_a);
    let first_backfilled = fixture
        .store
        .get_scoped(backfilled_run, &scope)
        .await
        .expect("load backfilled run after first migration rerun");
    assert_eq!(first_backfilled.events_pruned_through_sequence, 4);
    let first_positive = fixture
        .store
        .get_scoped(positive_run, &scope)
        .await
        .expect("load positive-watermark run after first migration rerun");
    assert_eq!(first_positive.last_event_sequence, 4);
    assert_eq!(first_positive.events_pruned_through_sequence, 2);
    assert!(first_positive.events_pruned_at.is_some());

    pacgate_tenant::run_migrations(fixture.store.pool())
        .await
        .expect("second retention watermark migration rerun");
    let second_backfilled = fixture
        .store
        .get_scoped(backfilled_run, &scope)
        .await
        .expect("load backfilled run after second migration rerun");
    assert_eq!(second_backfilled.events_pruned_through_sequence, 4);
    let second_positive = fixture
        .store
        .get_scoped(positive_run, &scope)
        .await
        .expect("load positive-watermark run after second migration rerun");
    assert_eq!(second_positive.last_event_sequence, 4);
    assert_eq!(second_positive.events_pruned_through_sequence, 2);
    assert_eq!(
        second_positive.events_pruned_at,
        first_positive.events_pruned_at
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn active_run_events_are_never_pruned() {
    let fixture = run_plane_fixture().await;
    let finished_at = Some(chrono::Utc::now() - chrono::Duration::days(90));
    let mut run_ids = Vec::new();
    for status in ["queued", "running", "cancelling"] {
        run_ids.push(
            insert_retention_run(
                &fixture,
                status,
                status,
                finished_at,
                &["RUN_STARTED", "TEXT_MESSAGE_CONTENT"],
            )
            .await,
        );
    }

    let result = fixture
        .store
        .prune_terminal_events(chrono::Utc::now() - chrono::Duration::days(30))
        .await
        .expect("prune terminal events");

    assert_eq!(result.runs_examined, 0);
    assert_eq!(result.events_deleted, 0);
    for run_id in run_ids {
        assert_eq!(
            retention_event_count(&fixture, run_id).await,
            2,
            "active run {run_id} lost replay data"
        );
    }

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn terminal_events_older_than_30_days_are_pruned() {
    let fixture = run_plane_fixture().await;
    let run_id = insert_retention_run(
        &fixture,
        "old-completed",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(31)),
        &["RUN_STARTED", "RUN_FINISHED"],
    )
    .await;
    let before = chrono::Utc::now() - chrono::Duration::days(30);

    let result = fixture
        .store
        .prune_terminal_events(before)
        .await
        .expect("prune old terminal run events");

    assert_eq!(result.runs_examined, 1);
    assert_eq!(result.events_deleted, 2);
    assert_eq!(retention_event_count(&fixture, run_id).await, 0);
    let record = fixture
        .store
        .get_scoped(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("terminal run authority remains queryable");
    assert_eq!(record.status, pacgate_api::RunStatus::Completed);
    assert_eq!(record.last_event_sequence, 2);
    assert_eq!(record.events_pruned_through_sequence, 2);
    assert!(record.events_pruned_at.is_some());

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_preserves_status_and_artifact_references() {
    let fixture = run_plane_fixture().await;
    let scope = fixture.primary_scope(fixture.matter_a);
    let run_id = insert_retention_run(
        &fixture,
        "authority",
        "failed",
        Some(chrono::Utc::now() - chrono::Duration::days(45)),
        &["RUN_STARTED", "RUN_ERROR"],
    )
    .await;
    let artifact_uri = format!("s3://pacgate-retention/{run_id}/result.pdf");
    sqlx::query(
        "INSERT INTO agent_run_artifacts (
            run_id,
            tenant_id,
            matter_id,
            source_ref_id,
            artifact_uri,
            purpose,
            state,
            lineage
        ) VALUES ($1, $2, $3, $4, $5, 'output', 'completed', $6::jsonb)",
    )
    .bind(run_id)
    .bind(fixture.tenant_id)
    .bind(fixture.matter_a)
    .bind(format!("retention-artifact-{run_id}"))
    .bind(&artifact_uri)
    .bind(serde_json::json!({
        "engine": "pacgate",
        "source": "retention-test"
    }))
    .execute(fixture.store.pool())
    .await
    .expect("insert authoritative artifact reference");
    let before = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load run before retention");
    assert!(before.events_pruned_at.is_none());

    let result = fixture
        .store
        .prune_terminal_events(chrono::Utc::now() - chrono::Duration::days(30))
        .await
        .expect("prune terminal replay rows");

    assert_eq!(result.runs_examined, 1);
    assert_eq!(result.events_deleted, 2);
    let after = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load run after retention");
    assert_eq!(after.status, before.status);
    assert_eq!(after.finished_at, before.finished_at);
    assert_eq!(after.last_event_sequence, before.last_event_sequence);
    assert_eq!(
        after.events_pruned_through_sequence,
        after.last_event_sequence
    );
    assert_eq!(after.input_event_id, before.input_event_id);
    assert_eq!(after.input_payload, before.input_payload);
    assert_eq!(after.dispatch_context, before.dispatch_context);
    assert_eq!(after.authority_source, before.authority_source);
    assert_eq!(after.engine_run_id, before.engine_run_id);
    assert_eq!(after.engine_checkpoint_id, before.engine_checkpoint_id);
    assert_eq!(after.scope(), before.scope());
    assert!(after.events_pruned_at.is_some());

    let artifact: (
        Option<String>,
        Option<String>,
        String,
        String,
        serde_json::Value,
    ) = sqlx::query_as(
        "SELECT source_ref_id, artifact_uri, purpose, state, lineage
             FROM agent_run_artifacts
             WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_one(fixture.store.pool())
    .await
    .expect("artifact reference remains queryable");
    assert_eq!(
        artifact,
        (
            Some(format!("retention-artifact-{run_id}")),
            Some(artifact_uri),
            "output".to_string(),
            "completed".to_string(),
            serde_json::json!({
                "engine": "pacgate",
                "source": "retention-test"
            })
        )
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn worker_retention_cycle_catches_up_past_one_batch() {
    let fixture = run_plane_fixture().await;
    let run_limit = pacgate_api::run_store::RUN_EVENT_RETENTION_BATCH_RUNS;
    let mut run_ids = Vec::with_capacity(run_limit + 1);
    for index in 0..=run_limit {
        run_ids.push(
            insert_retention_run(
                &fixture,
                &format!("worker-catch-up-{index}"),
                "completed",
                Some(chrono::Utc::now() - chrono::Duration::days(60)),
                &["RUN_FINISHED"],
            )
            .await,
        );
    }
    let worker = pacgate_api::RunWorker::new(
        fixture.state.clone(),
        "retention-catch-up-worker",
        std::time::Duration::from_secs(30),
    )
    .with_poll_interval(std::time::Duration::from_millis(10));
    let (shutdown, receiver) = watch::channel(false);
    let worker_task = tokio::spawn(async move { worker.run_until_shutdown(receiver).await });
    let started = std::time::Instant::now();
    let drained = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let remaining: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)
                 FROM agent_run_events
                 WHERE run_id = ANY($1::uuid[])",
            )
            .bind(&run_ids)
            .fetch_one(fixture.store.pool())
            .await
            .expect("count worker retention backlog");
            if remaining == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await;
    shutdown.send(true).expect("stop retention worker");
    worker_task
        .await
        .expect("join retention worker")
        .expect("retention worker clean shutdown");

    drained.expect("one worker retention cycle must drain a bounded multi-batch backlog");
    assert!(
        started.elapsed() <= std::time::Duration::from_secs(5),
        "worker retention cycle exceeded its finite catch-up budget"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_batch_is_capped_by_run_limit() {
    let fixture = run_plane_fixture().await;
    let run_limit = pacgate_api::run_store::RUN_EVENT_RETENTION_BATCH_RUNS;
    let mut run_ids = Vec::with_capacity(run_limit + 1);
    for index in 0..=run_limit {
        run_ids.push(
            insert_retention_run(
                &fixture,
                &format!("batch-{index}"),
                "completed",
                Some(chrono::Utc::now() - chrono::Duration::days(60)),
                &["RUN_FINISHED"],
            )
            .await,
        );
    }

    let first = fixture
        .store
        .prune_terminal_events(chrono::Utc::now() - chrono::Duration::days(30))
        .await
        .expect("first bounded retention pass");

    assert_eq!(first.runs_examined, run_limit as u64);
    assert_eq!(first.events_deleted, run_limit as u64);
    let remaining: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = ANY($1::uuid[])",
    )
    .bind(&run_ids)
    .fetch_one(fixture.store.pool())
    .await
    .expect("count events after capped pass");
    assert_eq!(
        remaining, 1,
        "one pass must never select more than the fixed run-ID batch"
    );

    let second = fixture
        .store
        .prune_terminal_events(chrono::Utc::now() - chrono::Duration::days(30))
        .await
        .expect("second bounded retention pass");
    assert_eq!(second.runs_examined, 1);
    assert_eq!(second.events_deleted, 1);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_is_idempotent() {
    let fixture = run_plane_fixture().await;
    let run_id = insert_retention_run(
        &fixture,
        "idempotent",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(60)),
        &["RUN_STARTED", "TEXT_MESSAGE_END", "RUN_FINISHED"],
    )
    .await;
    let cutoff = chrono::Utc::now() - chrono::Duration::days(30);

    let first = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("initial retention pass");
    assert_eq!(first.runs_examined, 1);
    assert_eq!(first.events_deleted, 3);
    let pruned = fixture
        .store
        .get_scoped(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("load pruning watermark");
    assert_eq!(pruned.events_pruned_through_sequence, 3);
    let second = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("idempotent retention pass");
    assert_eq!(second.runs_examined, 0);
    assert_eq!(second.events_deleted, 0);
    assert_eq!(retention_event_count(&fixture, run_id).await, 0);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_handles_mixed_old_new_and_active_runs() {
    let fixture = run_plane_fixture().await;
    let old_terminal = [
        ("completed", "RUN_FINISHED"),
        ("failed", "RUN_ERROR"),
        ("cancelled", "RUN_ERROR"),
        ("interrupted_unknown", "RUN_ERROR"),
    ];
    let mut expired = Vec::new();
    for (status, terminal_kind) in old_terminal {
        expired.push(
            insert_retention_run(
                &fixture,
                &format!("mixed-old-{status}"),
                status,
                Some(chrono::Utc::now() - chrono::Duration::days(45)),
                &["RUN_STARTED", terminal_kind],
            )
            .await,
        );
    }

    let recent_terminal = insert_retention_run(
        &fixture,
        "mixed-new-terminal",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(29)),
        &["RUN_STARTED", "RUN_FINISHED"],
    )
    .await;
    let mut active = Vec::new();
    for status in ["queued", "running", "cancelling"] {
        active.push(
            insert_retention_run(
                &fixture,
                &format!("mixed-active-{status}"),
                status,
                Some(chrono::Utc::now() - chrono::Duration::days(90)),
                &["RUN_STARTED", "TEXT_MESSAGE_CONTENT"],
            )
            .await,
        );
    }

    let result = fixture
        .store
        .prune_terminal_events(chrono::Utc::now() - chrono::Duration::days(30))
        .await
        .expect("mixed retention pass");

    assert_eq!(result.runs_examined, expired.len() as u64);
    assert_eq!(result.events_deleted, (expired.len() * 2) as u64);
    for run_id in expired {
        assert_eq!(retention_event_count(&fixture, run_id).await, 0);
    }
    for run_id in active.into_iter().chain([recent_terminal]) {
        assert_eq!(
            retention_event_count(&fixture, run_id).await,
            2,
            "new terminal and active replay must remain before/without terminal eligibility"
        );
    }
    let recent = fixture
        .store
        .list_events(recent_terminal, &fixture.primary_scope(fixture.matter_a), 0)
        .await
        .expect("list recent terminal replay");
    assert!(
        recent.iter().any(|event| event.kind == "RUN_FINISHED"),
        "the terminal event must remain intact for the retention window"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_skips_zero_event_terminal_authority() {
    let fixture = run_plane_fixture().await;
    let run_id = insert_retention_run(
        &fixture,
        "zero-event-authority",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(45)),
        &[],
    )
    .await;
    let cutoff = chrono::Utc::now() - chrono::Duration::days(30);

    let first = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("skip zero-event terminal authority");
    assert_eq!(first.runs_examined, 0);
    assert_eq!(first.events_deleted, 0);
    let record = fixture
        .store
        .get_scoped(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("load marked zero-event authority");
    assert!(record.events_pruned_at.is_none());
    assert_eq!(record.events_pruned_through_sequence, 0);

    let second = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("already-marked authority must be skipped");
    assert_eq!(second.runs_examined, 0);
    assert_eq!(second.events_deleted, 0);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_migration_marker_and_partial_index_survive_rerun() {
    let fixture = run_plane_fixture().await;
    pacgate_tenant::run_migrations(fixture.store.pool())
        .await
        .expect("rerun run-plane migration once");
    pacgate_tenant::run_migrations(fixture.store.pool())
        .await
        .expect("rerun run-plane migration twice");

    let marker_type: Option<String> = sqlx::query_scalar(
        "SELECT data_type
         FROM information_schema.columns
         WHERE table_schema = 'public'
           AND table_name = 'agent_runs'
           AND column_name = 'events_pruned_at'",
    )
    .fetch_optional(fixture.store.pool())
    .await
    .expect("inspect retention marker column");
    assert_eq!(marker_type.as_deref(), Some("timestamp with time zone"));

    let watermark: Option<(String, String)> = sqlx::query_as(
        "SELECT data_type, is_nullable
         FROM information_schema.columns
         WHERE table_schema = 'public'
           AND table_name = 'agent_runs'
           AND column_name = 'events_pruned_through_sequence'",
    )
    .fetch_optional(fixture.store.pool())
    .await
    .expect("inspect retention watermark column");
    assert_eq!(
        watermark.as_ref().map(|(kind, _)| kind.as_str()),
        Some("bigint")
    );
    assert_eq!(
        watermark.as_ref().map(|(_, nullable)| nullable.as_str()),
        Some("NO")
    );

    let index_definition: Option<String> = sqlx::query_scalar(
        "SELECT indexdef
         FROM pg_indexes
         WHERE schemaname = 'public'
           AND tablename = 'agent_runs'
           AND indexname = 'idx_agent_runs_terminal_event_retention'",
    )
    .fetch_optional(fixture.store.pool())
    .await
    .expect("inspect retention partial index");
    let index_definition = index_definition.expect("retention partial index");
    assert!(
        index_definition.contains("(finished_at, id)"),
        "retention order index is missing: {index_definition}"
    );
    assert!(
        index_definition.contains("events_pruned_through_sequence < last_event_sequence"),
        "retention watermark is absent from the predicate: {index_definition}"
    );

    let mut transaction = fixture
        .store
        .pool()
        .begin()
        .await
        .expect("begin retention plan transaction");
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *transaction)
        .await
        .expect("force indexed retention plan");
    sqlx::query("SET LOCAL enable_bitmapscan = off")
        .execute(&mut *transaction)
        .await
        .expect("force ordinary index scan in retention plan");
    let plan: serde_json::Value = sqlx::query_scalar(
        "EXPLAIN (FORMAT JSON)
         SELECT id, tenant_id, matter_id
         FROM agent_runs
         WHERE status IN (
                 'completed',
                 'failed',
                 'cancelled',
                 'interrupted_unknown'
               )
           AND finished_at < $1
               AND events_pruned_through_sequence < last_event_sequence
         ORDER BY finished_at, id
         LIMIT $2
         FOR UPDATE SKIP LOCKED",
    )
    .bind(chrono::Utc::now() - chrono::Duration::days(30))
    .bind(i64::try_from(pacgate_api::run_store::RUN_EVENT_RETENTION_BATCH_RUNS).unwrap())
    .fetch_one(&mut *transaction)
    .await
    .expect("explain bounded retention candidate query");
    let plan = plan.to_string();
    assert!(
        plan.contains("idx_agent_runs_terminal_event_retention"),
        "retention candidate query did not use the partial index: {plan}"
    );
    transaction
        .rollback()
        .await
        .expect("roll back retention plan transaction");

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn retention_prunes_replay_audit_added_after_first_pass() {
    let fixture = run_plane_fixture().await;
    let scope = fixture.primary_scope(fixture.matter_a);
    let run_id = insert_retention_run(
        &fixture,
        "post-prune-audit",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(45)),
        &["RUN_STARTED", "RUN_FINISHED"],
    )
    .await;
    let cutoff = chrono::Utc::now() - chrono::Duration::days(30);

    let first = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("initial terminal pruning");
    assert_eq!(first.runs_examined, 1);
    assert_eq!(first.events_deleted, 2);
    let after_first = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load run after initial pruning");
    assert_eq!(after_first.last_event_sequence, 2);
    assert_eq!(after_first.events_pruned_through_sequence, 2);
    assert!(after_first.events_pruned_at.is_some());

    let audit = fixture
        .store
        .append_replay_audit(run_id, &scope, "post-prune-audit-replay")
        .await
        .expect("append replay audit after pruning");
    assert_eq!(audit.sequence, 3);

    let second = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("prune replay audit with advanced sequence");
    assert_eq!(second.runs_examined, 1);
    assert_eq!(second.events_deleted, 1);
    assert_eq!(retention_event_count(&fixture, run_id).await, 0);
    let after_second = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load run after replay audit pruning");
    assert_eq!(after_second.last_event_sequence, 3);
    assert_eq!(after_second.events_pruned_through_sequence, 3);
    assert!(after_second.events_pruned_at.is_some());

    let third = fixture
        .store
        .prune_terminal_events(cutoff)
        .await
        .expect("third pass has no new event sequence");
    assert_eq!(third.runs_examined, 0);
    assert_eq!(third.events_deleted, 0);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn pruned_terminal_reconnect_finishes_after_replay_audit() {
    let _enabled = AguiEnabledGuard::set("1");
    let fixture = run_plane_fixture().await;
    let run_id = insert_retention_run(
        &fixture,
        "pruned-reconnect",
        "completed",
        Some(chrono::Utc::now() - chrono::Duration::days(45)),
        &["RUN_STARTED", "RUN_FINISHED"],
    )
    .await;
    let pruned = fixture
        .store
        .prune_terminal_events(chrono::Utc::now() - chrono::Duration::days(30))
        .await
        .expect("prune terminal replay history");
    assert_eq!(pruned.runs_examined, 1);
    assert_eq!(pruned.events_deleted, 2);

    let uri = format!("/api/runs/{run_id}/events");
    let replay_id = "retention-authority-reconnect";
    let reconnect = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &uri,
        None,
        &[
            (header::ACCEPT.as_str(), "text/event-stream"),
            ("last-event-id", "2"),
            ("x-pacgate-replay-id", replay_id),
        ],
    )
    .await;
    assert_eq!(reconnect.status(), StatusCode::OK);
    let body = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        axum::body::to_bytes(reconnect.into_body(), usize::MAX),
    )
    .await
    .expect("pruned terminal SSE must finish rather than wait forever")
    .expect("read pruned terminal reconnect");
    let text = sse_text(&body);
    assert_eq!(
        sse_event_ids(&body),
        [3],
        "the reconnect audit may be delivered once after pruning: {text}"
    );
    assert!(text.contains("\"action\":\"replay\""));
    assert!(!text.contains("RUN_FINISHED"));
    assert!(!text.contains("RUN_ERROR"));

    let repeated = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &uri,
        None,
        &[
            (header::ACCEPT.as_str(), "text/event-stream"),
            ("last-event-id", "3"),
            ("x-pacgate-replay-id", replay_id),
        ],
    )
    .await;
    assert_eq!(repeated.status(), StatusCode::OK);
    let repeated_body = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        axum::body::to_bytes(repeated.into_body(), usize::MAX),
    )
    .await
    .expect("idempotent reconnect to pruned authority must finish")
    .expect("read idempotent pruned reconnect");
    assert!(sse_event_ids(&repeated_body).is_empty());

    let replay_audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1
           AND event_source = 'run_plane'
           AND payload #>> '{value,action}' = 'replay'",
    )
    .bind(run_id)
    .fetch_one(fixture.store.pool())
    .await
    .expect("count retained reconnect audit");
    assert_eq!(replay_audit_count, 1);

    let second_prune = fixture
        .store
        .prune_terminal_events(chrono::Utc::now() - chrono::Duration::days(30))
        .await
        .expect("prune replay audit after reconnect");
    assert_eq!(second_prune.runs_examined, 1);
    assert_eq!(second_prune.events_deleted, 1);
    let record = fixture
        .store
        .get_scoped(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("load authority after replay-audit pruning");
    assert!(record.events_pruned_at.is_some());
    assert_eq!(record.events_pruned_through_sequence, 3);

    let after_second_prune = lifecycle_request_with_headers(
        &fixture,
        &fixture.token,
        "GET",
        &uri,
        None,
        &[
            (header::ACCEPT.as_str(), "text/event-stream"),
            ("last-event-id", "3"),
        ],
    )
    .await;
    assert_eq!(after_second_prune.status(), StatusCode::OK);
    let after_second_prune_body = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        axum::body::to_bytes(after_second_prune.into_body(), usize::MAX),
    )
    .await
    .expect("pruned authority must still end SSE after a second pass")
    .expect("read SSE after second retention pass");
    assert!(sse_event_ids(&after_second_prune_body).is_empty());

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_registration_is_idempotent_and_server_owned() {
    let fixture = run_plane_fixture().await;
    let body = deerflow_engine_registration_body(fixture.matter_a, "deerflow-run-123");

    let created = lifecycle_request(&fixture, "POST", "/api/runs/engine", Some(body.clone())).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = response_json(created).await;
    let run_id =
        Uuid::parse_str(created["runId"].as_str().expect("public run id")).expect("run UUID");
    assert_eq!(created["engine"], "deerflow");
    assert_eq!(created["engineRunId"], "deerflow-run-123");
    assert_eq!(created["authoritySource"], "deerflow");
    assert_eq!(created["status"], "running");

    let wrong_actor = lifecycle_request_with_token(
        &fixture,
        &fixture.second_human_token,
        "POST",
        "/api/runs/engine",
        Some(body.clone()),
    )
    .await;
    assert_eq!(wrong_actor.status(), StatusCode::NOT_FOUND);

    let recovered = lifecycle_request(&fixture, "POST", "/api/runs/engine", Some(body)).await;
    assert_eq!(recovered.status(), StatusCode::OK);
    let recovered = response_json(recovered).await;
    assert_eq!(recovered, created);

    let lookup = lifecycle_request(
        &fixture,
        "GET",
        &format!(
            "/api/runs/by-engine/deerflow/deerflow-run-123?matter_id={}",
            fixture.matter_a
        ),
        None,
    )
    .await;
    assert_eq!(lookup.status(), StatusCode::OK);
    let lookup = response_json(lookup).await;
    assert_eq!(lookup, created);

    let stored = fixture
        .store
        .get_scoped(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("load projected engine run");
    assert_eq!(stored.run_id, run_id);
    assert_eq!(stored.engine, "deerflow");
    assert_eq!(stored.engine_run_id.as_deref(), Some("deerflow-run-123"));
    assert_eq!(stored.authority_source, "deerflow");
    assert_eq!(stored.status, pacgate_api::RunStatus::Running);
    assert!(stored.started_at.is_some());
    assert!(stored.client_run_key.is_none());
    assert_eq!(
        stored.engine_checkpoint_id.as_deref(),
        Some("checkpoint-before-registration")
    );

    let run_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_runs
         WHERE engine = 'deerflow'
           AND engine_run_id = 'deerflow-run-123'",
    )
    .fetch_one(fixture.store.pool())
    .await
    .expect("count source-bound public runs");
    assert_eq!(run_count, 1);
    let events = fixture
        .store
        .list_events(run_id, &fixture.primary_scope(fixture.matter_a), 0)
        .await
        .expect("list registration events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "RUN_STARTED");
    assert_eq!(events[0].event_source, pacgate_api::RunEventSource::Engine);
    let expected_registration_event_id = format!("run-plane:engine-registration:{run_id}");
    assert_eq!(
        events[0].engine_event_id.as_deref(),
        Some(expected_registration_event_id.as_str())
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_registration_rejects_unknown_contract_fields() {
    let fixture = run_plane_fixture().await;

    let mut unknown_engine =
        deerflow_engine_registration_body(fixture.matter_a, "deerflow-unknown-engine");
    unknown_engine["engine"] = serde_json::json!("other-engine");
    let rejected =
        lifecycle_request(&fixture, "POST", "/api/runs/engine", Some(unknown_engine)).await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);

    let mut unknown_metadata =
        deerflow_engine_registration_body(fixture.matter_a, "deerflow-unknown-metadata");
    unknown_metadata["metadata"]["rawPrompt"] =
        serde_json::json!("must never be accepted as source metadata");
    let rejected =
        lifecycle_request(&fixture, "POST", "/api/runs/engine", Some(unknown_metadata)).await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);

    let mut client_owned_id =
        deerflow_engine_registration_body(fixture.matter_a, "deerflow-client-run-id");
    client_owned_id["runId"] = serde_json::json!(Uuid::new_v4());
    let rejected =
        lifecycle_request(&fixture, "POST", "/api/runs/engine", Some(client_owned_id)).await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_events_allocate_sequences_and_deduplicate_by_source() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-events-1",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id =
        Uuid::parse_str(registered["runId"].as_str().expect("public run id")).expect("run UUID");
    let notifier = fixture.store.subscribe_run_events(run_id);
    let notified = notifier.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();

    let batch = serde_json::json!({
        "events": [
            {
                "engineEventId": "step-1",
                "type": "STEP_STARTED",
                "payload": { "runId": run_id, "stepName": "research" }
            },
            {
                "engineEventId": "step-2",
                "type": "STEP_FINISHED",
                "payload": {
                    "runId": run_id,
                    "stepName": "research",
                    "toolCallCount": 1,
                    "hadError": false
                },
                "operationId": "deerflow-operation-2"
            }
        ]
    });
    let accepted = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-events?matter_id={}",
            fixture.matter_a
        ),
        Some(batch.clone()),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);
    tokio::time::timeout(std::time::Duration::from_secs(1), notified)
        .await
        .expect("event append must notify replay subscribers");

    let repeated = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-events?matter_id={}",
            fixture.matter_a
        ),
        Some(batch),
    )
    .await;
    assert_eq!(repeated.status(), StatusCode::OK);

    let events = fixture
        .store
        .list_events(run_id, &fixture.primary_scope(fixture.matter_a), 0)
        .await
        .expect("list source events");
    assert_eq!(
        events.len(),
        3,
        "registration plus two unique source events"
    );
    assert_eq!(
        events
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert!(events.iter().all(|event| {
        event.event_source == pacgate_api::RunEventSource::Engine
            && event.redaction_class == pacgate_api::RunEventRedaction::Safe
    }));
    assert_eq!(
        events[1].engine_event_id.as_deref(),
        Some("engine:deerflow:step-1")
    );
    assert_eq!(
        events[2].engine_event_id.as_deref(),
        Some("engine:deerflow:step-2")
    );

    let rejected = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-events?matter_id={}",
            fixture.matter_a
        ),
        Some(serde_json::json!({
            "events": [{
                "engineEventId": "forged-sequence",
                "type": "CUSTOM",
                "payload": { "name": "evidence_gap", "value": { "reason": "forged" } },
                "sequence": 1
            }]
        })),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_event_contract_accepts_canonical_replay_types() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-event-contract",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id =
        Uuid::parse_str(registered["runId"].as_str().expect("public run id")).expect("run UUID");
    let digest = format!("sha256:{}", "a".repeat(64));
    let safe_tool_args = serde_json::to_string(&serde_json::json!({
        "argumentDigest": digest,
        "argumentsRedacted": true
    }))
    .expect("serialize safe tool args projection");
    let batch = serde_json::json!({
        "events": [
            {
                "engineEventId": "contract-run-started",
                "type": "RUN_STARTED",
                "payload": {
                    "runId": run_id,
                    "threadId": "deerflow-thread-123",
                    "protocolVersion": "1.0"
                }
            },
            {
                "engineEventId": "contract-step-started",
                "type": "STEP_STARTED",
                "payload": {
                    "runId": run_id,
                    "stepName": "research",
                    "round": 1
                }
            },
            {
                "engineEventId": "contract-step-finished",
                "type": "STEP_FINISHED",
                "payload": {
                    "runId": run_id,
                    "stepName": "research",
                    "toolCallCount": 1,
                    "hadError": false
                }
            },
            {
                "engineEventId": "contract-state-snapshot",
                "type": "STATE_SNAPSHOT",
                "payload": {
                    "runId": run_id,
                    "snapshot": { "checkpointId": "checkpoint-1" }
                }
            },
            {
                "engineEventId": "contract-state-delta",
                "type": "STATE_DELTA",
                "payload": {
                    "runId": run_id,
                    "delta": [{ "op": "replace", "path": "/status", "value": "running" }]
                }
            },
            {
                "engineEventId": "contract-tool-start",
                "type": "TOOL_CALL_START",
                "payload": {
                    "runId": run_id,
                    "toolCallId": "tool-call-1",
                    "toolCallName": "search",
                    "operationId": "operation-1"
                },
                "operationId": "operation-1"
            },
            {
                "engineEventId": "contract-tool-args",
                "type": "TOOL_CALL_ARGS",
                "payload": {
                    "runId": run_id,
                    "toolCallId": "tool-call-1",
                    "toolCallName": "search",
                    "operationId": "operation-1",
                    "delta": safe_tool_args
                },
                "operationId": "operation-1"
            },
            {
                "engineEventId": "contract-tool-end",
                "type": "TOOL_CALL_END",
                "payload": {
                    "runId": run_id,
                    "toolCallId": "tool-call-1",
                    "toolCallName": "search",
                    "operationId": "operation-1",
                    "result": { "ok": true, "resultDigest": format!("sha256:{}", "b".repeat(64)) }
                },
                "operationId": "operation-1"
            },
            {
                "engineEventId": "contract-text-start",
                "type": "TEXT_MESSAGE_START",
                "payload": {
                    "runId": run_id,
                    "messageId": "message-1",
                    "role": "assistant"
                }
            },
            {
                "engineEventId": "contract-text-content",
                "type": "TEXT_MESSAGE_CONTENT",
                "payload": {
                    "runId": run_id,
                    "messageId": "message-1",
                    "delta": "bounded text"
                }
            },
            {
                "engineEventId": "contract-text-end",
                "type": "TEXT_MESSAGE_END",
                "payload": {
                    "runId": run_id,
                    "messageId": "message-1"
                }
            },
            {
                "engineEventId": "contract-custom-openui",
                "type": "CUSTOM",
                "payload": {
                    "runId": run_id,
                    "name": "openui",
                    "value": { "source": "openui replay-safe source" }
                }
            },
            {
                "engineEventId": "contract-custom-gap",
                "type": "CUSTOM",
                "payload": {
                    "name": "evidence_gap",
                    "value": { "reason": "unobserved source range" }
                }
            }
        ]
    });
    let accepted = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-events?matter_id={}",
            fixture.matter_a
        ),
        Some(batch.clone()),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);
    let accepted = response_json(accepted).await;
    assert_eq!(
        accepted.as_array().expect("engine event response").len(),
        13
    );
    assert!(accepted
        .as_array()
        .expect("engine event response")
        .iter()
        .all(|event| event["engineEventId"]
            .as_str()
            .is_some_and(|id| id.starts_with("engine:deerflow:"))));

    let repeated = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-events?matter_id={}",
            fixture.matter_a
        ),
        Some(batch),
    )
    .await;
    assert_eq!(repeated.status(), StatusCode::OK);
    let repeated = response_json(repeated).await;
    assert_eq!(
        repeated, accepted,
        "identical retries return persisted events"
    );

    let event_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_run_events WHERE run_id = $1")
            .bind(run_id)
            .fetch_one(fixture.store.pool())
            .await
            .expect("count canonical engine events");
    assert_eq!(event_count, 14, "registration plus thirteen unique events");

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_nested_payload_schemas_accept_safe_references() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-nested-safe",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id =
        Uuid::parse_str(registered["runId"].as_str().expect("public run id")).expect("run UUID");
    let nested_document = insert_lifecycle_document(&fixture, "engine-nested-ref.docx", 1).await;
    let document_id = nested_document.id.0;
    let digest = format!("sha256:{}", "c".repeat(64));
    let safe_args = serde_json::to_string(&serde_json::json!({
        "argumentDigest": digest,
        "argumentsRedacted": true
    }))
    .expect("safe digest-only tool args");
    let large_openui_source = format!("# OpenUI\n{}", "component".repeat(1_024));
    assert!(
        large_openui_source.len() > 8 * 1024,
        "openui source must exercise its explicit larger string cap"
    );

    let accepted = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-events?matter_id={}",
            fixture.matter_a
        ),
        Some(serde_json::json!({
            "events": [
                {
                    "engineEventId": "safe-nested-snapshot",
                    "type": "STATE_SNAPSHOT",
                    "payload": {
                        "runId": run_id,
                        "snapshot": {
                            "matter": {
                                "matterId": fixture.matter_a,
                                "name": "Matter A",
                                "description": "Safe matter summary",
                                "externalKey": "SAFE-REF-1"
                            },
                            "status": "running",
                            "threadId": "deerflow-thread-123",
                            "checkpointReference": "checkpoint-safe-1",
                            "artifactRefs": [{
                                "sourceRefId": "receipt-safe-1:artifact-1",
                                "documentId": document_id,
                                "purpose": "output",
                                "state": "completed"
                            }]
                        }
                    }
                },
                {
                    "engineEventId": "safe-nested-delta",
                    "type": "STATE_DELTA",
                    "payload": {
                        "runId": run_id,
                        "delta": [
                            {
                                "op": "replace",
                                "path": "/checkpointReference",
                                "value": "checkpoint-safe-2"
                            },
                            {
                                "op": "add",
                                "path": "/artifactRefs/0",
                                "value": {
                                    "sourceRefId": "receipt-safe-2:artifact-1",
                                    "documentId": document_id,
                                    "purpose": "output",
                                    "state": "completed"
                                }
                            }
                        ]
                    }
                },
                {
                    "engineEventId": "safe-digest-args",
                    "type": "TOOL_CALL_ARGS",
                    "payload": {
                        "runId": run_id,
                        "toolCallId": "tool-safe-args",
                        "toolCallName": "search",
                        "operationId": "operation-safe-args",
                        "delta": safe_args
                    },
                    "operationId": "operation-safe-args"
                },
                {
                    "engineEventId": "safe-digest-result",
                    "type": "TOOL_CALL_END",
                    "payload": {
                        "runId": run_id,
                        "toolCallId": "tool-safe-end",
                        "toolCallName": "search",
                        "operationId": "operation-safe-end",
                        "result": {
                            "ok": true,
                            "resultDigest": format!("sha256:{}", "d".repeat(64))
                        }
                    },
                    "operationId": "operation-safe-end"
                },
                {
                    "engineEventId": "safe-custom-openui",
                    "type": "CUSTOM",
                    "payload": {
                        "name": "openui",
                        "value": {
                            "source": large_openui_source,
                            "threadId": "deerflow-thread-123",
                            "matterId": fixture.matter_a
                        }
                    }
                },
                {
                    "engineEventId": "safe-custom-status",
                    "type": "CUSTOM",
                    "payload": {
                        "name": "run_status",
                        "value": {
                            "status": "running",
                            "checkpointId": "checkpoint-safe-2"
                        }
                    }
                },
                {
                    "engineEventId": "safe-custom-artifact",
                    "type": "CUSTOM",
                    "payload": {
                        "name": "artifact",
                        "value": {
                            "sourceRefId": "receipt-safe-2:artifact-1",
                            "documentId": document_id,
                            "artifactUri": "virtual://safe-receipt/artifact-1",
                            "purpose": "output",
                            "state": "completed"
                        }
                    }
                },
                {
                    "engineEventId": "safe-custom-audit",
                    "type": "CUSTOM",
                    "payload": {
                        "name": "audit_ref",
                        "value": { "auditRef": "audit-safe-1" }
                    }
                },
                {
                    "engineEventId": "safe-custom-mismatch",
                    "type": "CUSTOM",
                    "payload": {
                        "name": "source_mismatch",
                        "value": {
                            "engineStatus": "running",
                            "publicStatus": "queued",
                            "checkpointId": "checkpoint-safe-2",
                            "reason": "projection lag"
                        }
                    }
                },
                {
                    "engineEventId": "safe-custom-gap",
                    "type": "CUSTOM",
                    "payload": {
                        "name": "evidence_gap",
                        "value": {
                            "fromSourceEventId": "journal-4",
                            "toSourceEventId": "journal-8",
                            "reason": "projection unavailable"
                        }
                    }
                }
            ]
        })),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);
    let accepted = response_json(accepted).await;
    assert_eq!(
        accepted.as_array().expect("nested schema response").len(),
        10
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_nested_payload_schemas_reject_untrusted_shapes() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-nested-unsafe",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id =
        Uuid::parse_str(registered["runId"].as_str().expect("public run id")).expect("run UUID");
    let uri = format!(
        "/api/runs/{run_id}/engine-events?matter_id={}",
        fixture.matter_a
    );
    let digest = format!("sha256:{}", "e".repeat(64));
    let deep_value = (0..14).fold(
        serde_json::json!("leaf"),
        |value, _| serde_json::json!({ "nested": value }),
    );
    let rejected_events = vec![
        serde_json::json!({
            "engineEventId": "snapshot-hidden-messages",
            "type": "STATE_SNAPSHOT",
            "payload": {
                "snapshot": {
                    "messages": [{ "role": "user", "content": "hidden prompt" }]
                }
            }
        }),
        serde_json::json!({
            "engineEventId": "snapshot-arbitrary-matter",
            "type": "STATE_SNAPSHOT",
            "payload": {
                "snapshot": {
                    "matter": {
                        "matterId": fixture.matter_a,
                        "name": "Matter A",
                        "prompt": "hidden"
                    }
                }
            }
        }),
        serde_json::json!({
            "engineEventId": "args-raw-json",
            "type": "TOOL_CALL_ARGS",
            "payload": {
                "toolCallId": "tool-raw-args",
                "toolCallName": "search",
                "delta": "{\"query\":\"private raw argument\"}"
            }
        }),
        serde_json::json!({
            "engineEventId": "args-extra-key",
            "type": "TOOL_CALL_ARGS",
            "payload": {
                "toolCallId": "tool-extra-args",
                "delta": serde_json::to_string(&serde_json::json!({
                    "argumentDigest": digest,
                    "argumentsRedacted": true,
                    "arguments": { "query": "private" }
                })).expect("serialize extra args")
            }
        }),
        serde_json::json!({
            "engineEventId": "args-not-redacted",
            "type": "TOOL_CALL_ARGS",
            "payload": {
                "toolCallId": "tool-unredacted-args",
                "delta": serde_json::to_string(&serde_json::json!({
                    "argumentDigest": digest,
                    "argumentsRedacted": false
                })).expect("serialize unredacted args")
            }
        }),
        serde_json::json!({
            "engineEventId": "result-arbitrary",
            "type": "TOOL_CALL_END",
            "payload": {
                "toolCallId": "tool-arbitrary-result",
                "result": { "ok": true, "content": "raw provider result" }
            }
        }),
        serde_json::json!({
            "engineEventId": "result-extra-key",
            "type": "TOOL_CALL_END",
            "payload": {
                "toolCallId": "tool-result-extra",
                "result": {
                    "ok": true,
                    "resultDigest": digest,
                    "raw": "not allowed"
                }
            }
        }),
        serde_json::json!({
            "engineEventId": "delta-hidden-message-path",
            "type": "STATE_DELTA",
            "payload": {
                "delta": [{
                    "op": "add",
                    "path": "/messages/-",
                    "value": { "role": "user", "content": "hidden" }
                }]
            }
        }),
        serde_json::json!({
            "engineEventId": "delta-extra-operation-key",
            "type": "STATE_DELTA",
            "payload": {
                "delta": [{
                    "op": "replace",
                    "path": "/status",
                    "value": "running",
                    "provider": "raw"
                }]
            }
        }),
        serde_json::json!({
            "engineEventId": "custom-openui-extra-key",
            "type": "CUSTOM",
            "payload": {
                "name": "openui",
                "value": {
                    "source": "safe source",
                    "prompt": "hidden prompt"
                }
            }
        }),
        serde_json::json!({
            "engineEventId": "custom-status-extra-key",
            "type": "CUSTOM",
            "payload": {
                "name": "run_status",
                "value": {
                    "status": "running",
                    "messages": []
                }
            }
        }),
        serde_json::json!({
            "engineEventId": "custom-artifact-http-uri",
            "type": "CUSTOM",
            "payload": {
                "name": "artifact",
                "value": {
                    "artifactUri": "https://example.test/private?token=secret#fragment",
                    "purpose": "output",
                    "state": "completed"
                }
            }
        }),
        serde_json::json!({
            "engineEventId": "custom-mismatch-extra-key",
            "type": "CUSTOM",
            "payload": {
                "name": "source_mismatch",
                "value": {
                    "engineStatus": "success",
                    "publicStatus": "completed",
                    "rawState": deep_value
                }
            }
        }),
        serde_json::json!({
            "engineEventId": "custom-gap-missing-reason",
            "type": "CUSTOM",
            "payload": {
                "name": "evidence_gap",
                "value": { "fromSourceEventId": "journal-1" }
            }
        }),
    ];

    for event in rejected_events {
        let response = lifecycle_request(
            &fixture,
            "POST",
            &uri,
            Some(serde_json::json!({ "events": [event] })),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "nested untrusted engine payload must be rejected"
        );
    }

    let too_deep = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "events": [{
                "engineEventId": "snapshot-too-deep",
                "type": "STATE_SNAPSHOT",
                "payload": { "snapshot": { "checkpointReference": deep_value } }
            }]
        })),
    )
    .await;
    assert_eq!(too_deep.status(), StatusCode::BAD_REQUEST);

    let event_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_run_events WHERE run_id = $1")
            .bind(run_id)
            .fetch_one(fixture.store.pool())
            .await
            .expect("count events after nested payload rejection");
    assert_eq!(
        event_count, 1,
        "unsafe nested payloads must not be persisted"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_event_contract_rejects_unsafe_payloads_and_terminal_lifecycle() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-event-validation",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id =
        Uuid::parse_str(registered["runId"].as_str().expect("public run id")).expect("run UUID");
    let uri = format!(
        "/api/runs/{run_id}/engine-events?matter_id={}",
        fixture.matter_a
    );

    let terminal = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "events": [{
                "engineEventId": "raw-run-finished",
                "type": "RUN_FINISHED",
                "payload": { "runId": run_id, "result": { "source": "deerflow" } }
            }]
        })),
    )
    .await;
    assert_eq!(terminal.status(), StatusCode::BAD_REQUEST);
    let terminal = response_json(terminal).await;
    assert_eq!(
        terminal["error"]["message"],
        "invalid engine event type for this phase"
    );

    let mut oversized_custom_value = serde_json::Map::new();
    for index in 0..12 {
        oversized_custom_value.insert(format!("field{index}"), serde_json::json!("x".repeat(6000)));
    }
    let rejected_events = vec![
        serde_json::json!({
            "engineEventId": "raw-run-error",
            "type": "RUN_ERROR",
            "payload": { "runId": run_id, "message": "raw terminal" }
        }),
        serde_json::json!({
            "engineEventId": "unknown-event-kind",
            "type": "RAW_PROVIDER_EVENT",
            "payload": {}
        }),
        serde_json::json!({
            "engineEventId": "non-object-payload",
            "type": "STEP_STARTED",
            "payload": "not-an-object"
        }),
        serde_json::json!({
            "engineEventId": "unsupported-payload-field",
            "type": "STEP_STARTED",
            "payload": { "stepName": "research", "rawProvider": { "secret": true } }
        }),
        serde_json::json!({
            "engineEventId": "missing-step-name",
            "type": "STEP_STARTED",
            "payload": { "runId": run_id }
        }),
        serde_json::json!({
            "engineEventId": "missing-message-id",
            "type": "TEXT_MESSAGE_CONTENT",
            "payload": { "delta": "text without an identity" }
        }),
        serde_json::json!({
            "engineEventId": "missing-tool-id",
            "type": "TOOL_CALL_START",
            "payload": { "toolCallName": "search" }
        }),
        serde_json::json!({
            "engineEventId": "unapproved-custom",
            "type": "CUSTOM",
            "payload": { "name": "raw_provider", "value": {} }
        }),
        serde_json::json!({
            "engineEventId": "custom-non-object-value",
            "type": "CUSTOM",
            "payload": { "name": "evidence_gap", "value": "not-an-object" }
        }),
        serde_json::json!({
            "engineEventId": "oversized-string",
            "type": "TEXT_MESSAGE_CONTENT",
            "payload": {
                "messageId": "message-oversized",
                "delta": "z".repeat(8193)
            }
        }),
        serde_json::json!({
            "engineEventId": "oversized-payload",
            "type": "CUSTOM",
            "payload": {
                "name": "evidence_gap",
                "value": oversized_custom_value
            }
        }),
    ];
    for event in rejected_events {
        let response = lifecycle_request(
            &fixture,
            "POST",
            &uri,
            Some(serde_json::json!({ "events": [event] })),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "unsafe engine event must be rejected"
        );
    }

    let too_long_id = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "events": [{
                "engineEventId": "x".repeat(481),
                "type": "STEP_STARTED",
                "payload": { "stepName": "bounded-id" }
            }]
        })),
    )
    .await;
    assert_eq!(too_long_id.status(), StatusCode::BAD_REQUEST);

    let event_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_run_events WHERE run_id = $1")
            .bind(run_id)
            .fetch_one(fixture.store.pool())
            .await
            .expect("count events after rejected input");
    assert_eq!(event_count, 1, "invalid input may not enter the journal");

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_event_ids_are_namespaced_and_changed_retries_conflict() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-event-identity",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id =
        Uuid::parse_str(registered["runId"].as_str().expect("public run id")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);
    let terminal_like_raw_id = format!("run-plane:terminal:completed:{run_id}");
    fixture
        .store
        .append(pacgate_api::RunEventDraft {
            run_id,
            scope: scope.clone(),
            kind: "CUSTOM".to_string(),
            payload: serde_json::json!({
                "name": "run_status",
                "value": { "status": "running" }
            }),
            engine_event_id: Some(terminal_like_raw_id.clone()),
            operation_id: None,
            event_source: pacgate_api::RunEventSource::Engine,
            redaction_class: pacgate_api::RunEventRedaction::Safe,
        })
        .await
        .expect("seed a server-owned terminal-like identity");

    let collision = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-events?matter_id={}",
            fixture.matter_a
        ),
        Some(serde_json::json!({
            "events": [{
                "engineEventId": terminal_like_raw_id,
                "type": "STEP_STARTED",
                "payload": { "runId": run_id, "stepName": "external-event" }
            }]
        })),
    )
    .await;
    assert_eq!(collision.status(), StatusCode::OK);
    let collision = response_json(collision).await;
    assert_eq!(
        collision[0]["engineEventId"],
        format!("engine:deerflow:run-plane:terminal:completed:{run_id}")
    );
    assert_eq!(collision[0]["type"], "STEP_STARTED");

    let retry_body = serde_json::json!({
        "events": [{
            "engineEventId": "changed-retry",
            "type": "STEP_STARTED",
            "payload": { "runId": run_id, "stepName": "first-shape" },
            "operationId": "operation-1"
        }]
    });
    let first = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-events?matter_id={}",
            fixture.matter_a
        ),
        Some(retry_body.clone()),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let first = response_json(first).await;

    let identical = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-events?matter_id={}",
            fixture.matter_a
        ),
        Some(retry_body),
    )
    .await;
    assert_eq!(identical.status(), StatusCode::OK);
    let identical = response_json(identical).await;
    assert_eq!(identical, first);

    for changed in [
        serde_json::json!({
            "events": [{
                "engineEventId": "changed-retry",
                "type": "STEP_STARTED",
                "payload": { "runId": run_id, "stepName": "different-shape" },
                "operationId": "operation-1"
            }]
        }),
        serde_json::json!({
            "events": [{
                "engineEventId": "changed-retry",
                "type": "STEP_STARTED",
                "payload": { "runId": run_id, "stepName": "first-shape" },
                "operationId": "operation-2"
            }]
        }),
    ] {
        let conflict = lifecycle_request(
            &fixture,
            "POST",
            &format!(
                "/api/runs/{run_id}/engine-events?matter_id={}",
                fixture.matter_a
            ),
            Some(changed),
        )
        .await;
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
    }

    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list namespaced engine events");
    assert_eq!(events.len(), 4);
    assert!(events
        .iter()
        .any(|event| event.engine_event_id.as_deref() == Some("engine:deerflow:changed-retry")));

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_dtos_require_canonical_fields() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-canonical-dtos",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id = registered["runId"].as_str().expect("public run id");
    let event_uri = format!(
        "/api/runs/{run_id}/engine-events?matter_id={}",
        fixture.matter_a
    );

    for event in [
        serde_json::json!({
            "eventId": "legacy-event-id",
            "type": "STEP_STARTED",
            "payload": { "stepName": "research" }
        }),
        serde_json::json!({
            "id": "legacy-id",
            "type": "STEP_STARTED",
            "payload": { "stepName": "research" }
        }),
        serde_json::json!({
            "engineEventId": "legacy-event-type",
            "eventType": "STEP_STARTED",
            "payload": { "stepName": "research" }
        }),
        serde_json::json!({
            "engineEventId": "legacy-kind",
            "kind": "STEP_STARTED",
            "payload": { "stepName": "research" }
        }),
    ] {
        let rejected = lifecycle_request(
            &fixture,
            "POST",
            &event_uri,
            Some(serde_json::json!({ "events": [event] })),
        )
        .await;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    }

    let state_alias = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-state?matter_id={}",
            fixture.matter_a
        ),
        Some(serde_json::json!({
            "outcome": "cancelled",
            "checkpointId": "checkpoint-alias"
        })),
    )
    .await;
    assert_eq!(state_alias.status(), StatusCode::BAD_REQUEST);

    let cancel_alias = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-cancel-ack?matter_id={}",
            fixture.matter_a
        ),
        Some(serde_json::json!({ "outcome": "cancelled" })),
    )
    .await;
    assert_eq!(cancel_alias.status(), StatusCode::BAD_REQUEST);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_state_and_cancel_ack_only_project_source_observations() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-state-1",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id =
        Uuid::parse_str(registered["runId"].as_str().expect("public run id")).expect("run UUID");
    let uri = format!(
        "/api/runs/{run_id}/engine-state?matter_id={}",
        fixture.matter_a
    );

    let state_body = serde_json::json!({
        "status": "running",
        "checkpointId": "checkpoint-live",
        "leaseOwner": "deerflow-worker-7",
        "receiptId": "receipt-live"
    });
    let state = lifecycle_request(&fixture, "POST", &uri, Some(state_body.clone())).await;
    assert_eq!(state.status(), StatusCode::OK);
    let state = response_json(state).await;
    assert_eq!(state["publicStatus"], "running");
    assert_eq!(state["engineStatus"], "running");
    assert_eq!(state["checkpointId"], "checkpoint-live");
    assert_eq!(state["mismatchRecorded"], false);

    let repeated = lifecycle_request(&fixture, "POST", &uri, Some(state_body)).await;
    assert_eq!(repeated.status(), StatusCode::OK);

    let acknowledged = lifecycle_request(
        &fixture,
        "POST",
        &format!(
            "/api/runs/{run_id}/engine-cancel-ack?matter_id={}",
            fixture.matter_a
        ),
        Some(serde_json::json!({
            "status": "cancelled",
            "checkpointId": "checkpoint-cancelled",
            "receiptId": "cancel-receipt-1"
        })),
    )
    .await;
    assert_eq!(acknowledged.status(), StatusCode::OK);
    let acknowledged = response_json(acknowledged).await;
    assert_eq!(acknowledged["publicStatus"], "running");
    assert_eq!(acknowledged["engineStatus"], "cancelled");
    assert_eq!(acknowledged["mismatchRecorded"], false);

    let stored = fixture
        .store
        .get_scoped(run_id, &fixture.primary_scope(fixture.matter_a))
        .await
        .expect("load observed engine state");
    assert_eq!(
        stored.status,
        pacgate_api::RunStatus::Running,
        "Task 1 records source acknowledgement without terminating the run"
    );
    assert_eq!(stored.engine_status.as_deref(), Some("cancelled"));
    assert_eq!(
        stored.engine_checkpoint_id.as_deref(),
        Some("checkpoint-cancelled")
    );
    let events = fixture
        .store
        .list_events(run_id, &fixture.primary_scope(fixture.matter_a), 0)
        .await
        .expect("list source state events");
    assert_eq!(events.len(), 3);
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "RUN_FINISHED" || event.kind == "RUN_ERROR"),
        "cancel acknowledgement must not replay or infer a terminal Pacgate event"
    );
    assert!(events.iter().any(|event| {
        event.kind == "CUSTOM"
            && event.payload["name"] == "engine_cancel_ack"
            && event.event_source == pacgate_api::RunEventSource::Engine
    }));
    assert_eq!(
        events[0]
            .engine_event_id
            .as_deref()
            .expect("registration event id"),
        format!("run-plane:engine-registration:{run_id}")
    );
    assert!(events
        .iter()
        .skip(1)
        .filter(|event| event.kind == "STATE_SNAPSHOT")
        .all(|event| event
            .engine_event_id
            .as_deref()
            .is_some_and(|id| id.starts_with("run-plane:engine-state:"))));
    assert!(events.iter().any(|event| event.kind == "CUSTOM"
        && event
            .engine_event_id
            .as_deref()
            .is_some_and(|id| id.starts_with("run-plane:engine-cancel-ack:"))));

    cleanup_fixture(&fixture).await;
}

fn assert_event_type(events: &[pacgate_api::StoredRunEvent], kind: &str) -> bool {
    events.iter().any(|event| event.kind == kind)
}

fn assert_event_name(events: &[pacgate_api::StoredRunEvent], name: &str) -> bool {
    events
        .iter()
        .any(|event| event.kind == "CUSTOM" && event.payload["name"] == name)
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_terminal_status_wins_as_authority() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-terminal-authority",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id =
        Uuid::parse_str(registered["runId"].as_str().expect("public run id")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);
    let uri = format!(
        "/api/runs/{run_id}/engine-state?matter_id={}",
        fixture.matter_a
    );

    let checkpoint_id = "checkpoint-terminal-1";
    let terminal_body = serde_json::json!({
        "status": "success",
        "checkpointId": checkpoint_id,
        "receiptId": "receipt-terminal-1",
        "errorCode": null,
        "errorMessage": null
    });
    let response = lifecycle_request(&fixture, "POST", &uri, Some(terminal_body.clone())).await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = response_json(response).await;
    assert_eq!(response["publicStatus"], "completed");
    assert_eq!(response["engineStatus"], "success");
    assert_eq!(response["checkpointId"], checkpoint_id);
    assert_eq!(response["mismatchRecorded"], true);

    let stored = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load terminal source state");
    assert_eq!(stored.status, pacgate_api::RunStatus::Completed);
    assert_eq!(stored.engine_status.as_deref(), Some("success"));
    assert_eq!(
        stored.engine_checkpoint_id.as_deref(),
        Some(checkpoint_id)
    );
    assert!(stored.finished_at.is_some());
    assert_eq!(stored.engine_receipt_id.as_deref(), Some("receipt-terminal-1"));

    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list terminal source events");
    assert!(assert_event_type(&events, "CUSTOM"));
    assert!(assert_event_name(&events, "source_mismatch"));
    let mismatch = events
        .iter()
        .find(|event| event.kind == "CUSTOM" && event.payload["name"] == "source_mismatch")
        .expect("source_mismatch event");
    assert_eq!(mismatch.payload["value"]["engineStatus"], "success");
    assert_eq!(mismatch.payload["value"]["publicStatus"], "running");
    assert_eq!(
        mismatch.payload["value"]["checkpointId"],
        checkpoint_id
    );

    // A repeated identical terminal snapshot is an idempotent no-op that returns
    // the same projection without appending a second mismatch event.
    let repeated = lifecycle_request(&fixture, "POST", &uri, Some(terminal_body)).await;
    assert_eq!(repeated.status(), StatusCode::OK);
    let repeated = response_json(repeated).await;
    assert_eq!(repeated["publicStatus"], "completed");
    assert_eq!(repeated["engineStatus"], "success");
    assert_eq!(repeated["checkpointId"], checkpoint_id);
    assert_eq!(repeated["mismatchRecorded"], false);
    let repeated_events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list terminal source events after replay");
    assert_eq!(repeated_events.len(), events.len());

    // The engine's checkpoint identity is never rewritten by Pacgate.
    let overwrite = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "status": "success",
            "checkpointId": "checkpoint-terminal-2",
            "receiptId": "receipt-terminal-1"
        })),
    )
    .await;
    assert_eq!(overwrite.status(), StatusCode::OK);
    let overwritten = response_json(overwrite).await;
    assert_eq!(overwritten["checkpointId"], checkpoint_id);
    let stored = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("reload terminal source state");
    assert_eq!(
        stored.engine_checkpoint_id.as_deref(),
        Some(checkpoint_id),
        "Pacgate must not overwrite the DeerFlow checkpoint identity"
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn stale_pacgate_state_records_source_mismatch() {
    let fixture = run_plane_fixture().await;
    let registered = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-stale-pacgate",
        )),
    )
    .await;
    let registered = response_json(registered).await;
    let run_id =
        Uuid::parse_str(registered["runId"].as_str().expect("public run id")).expect("run UUID");
    let scope = fixture.primary_scope(fixture.matter_a);
    let uri = format!(
        "/api/runs/{run_id}/engine-state?matter_id={}",
        fixture.matter_a
    );

    // Pacgate still believes the run is running while DeerFlow reports a terminal
    // failure. The projection must adopt the source state and record a mismatch.
    let response = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "status": "error",
            "checkpointId": "checkpoint-failed-1",
            "receiptId": "receipt-failed-1",
            "errorCode": "tool_error",
            "errorMessage": "raw provider payload that must not be persisted"
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = response_json(response).await;
    assert_eq!(response["publicStatus"], "failed");
    assert_eq!(response["engineStatus"], "error");
    assert_eq!(response["checkpointId"], "checkpoint-failed-1");
    assert_eq!(response["mismatchRecorded"], true);

    let stored = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("load failed source state");
    assert_eq!(stored.status, pacgate_api::RunStatus::Failed);
    assert_eq!(stored.engine_status.as_deref(), Some("error"));
    assert_eq!(stored.error_code.as_deref(), Some("tool_error"));
    assert_eq!(
        stored.error_message.as_deref(),
        Some("A tool could not complete the run.")
    );
    assert!(stored.finished_at.is_some());
    assert_eq!(
        stored.engine_receipt_id.as_deref(),
        Some("receipt-failed-1")
    );

    let events = fixture
        .store
        .list_events(run_id, &scope, 0)
        .await
        .expect("list failed source events");
    assert!(assert_event_name(&events, "source_mismatch"));
    let mismatch = events
        .iter()
        .find(|event| event.kind == "CUSTOM" && event.payload["name"] == "source_mismatch")
        .expect("source_mismatch event");
    assert_eq!(mismatch.payload["value"]["engineStatus"], "error");
    assert_eq!(mismatch.payload["value"]["publicStatus"], "running");
    assert_ne!(
        mismatch.payload["value"]["publicStatus"],
        serde_json::json!("failed"),
        "the mismatch records the Pacgate observation, not the source outcome"
    );
    let serialized = serde_json::to_string(&events).expect("serialize events");
    assert!(!serialized.contains("raw provider payload"));

    // Unknown native statuses are rejected rather than guessed.
    let rejected = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "status": "mystery_state",
            "checkpointId": "checkpoint-failed-2"
        })),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);

    // A stale Pacgate terminal row that DeerFlow later reports as interrupted is
    // reconciled rather than preserved.
    let interrupted = lifecycle_request(
        &fixture,
        "POST",
        &uri,
        Some(serde_json::json!({
            "status": "interrupted",
            "checkpointId": "checkpoint-interrupted-1",
            "receiptId": "receipt-interrupted-1"
        })),
    )
    .await;
    assert_eq!(interrupted.status(), StatusCode::OK);
    let interrupted = response_json(interrupted).await;
    assert_eq!(interrupted["publicStatus"], "cancelled");
    assert_eq!(interrupted["engineStatus"], "interrupted");
    assert_eq!(interrupted["mismatchRecorded"], true);

    let stored = fixture
        .store
        .get_scoped(run_id, &scope)
        .await
        .expect("reload interrupted source state");
    assert_eq!(stored.status, pacgate_api::RunStatus::Cancelled);
    assert_eq!(
        stored.engine_checkpoint_id.as_deref(),
        Some("checkpoint-interrupted-1")
    );

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_source_routes_hide_wrong_scope() {
    let fixture = run_plane_fixture().await;
    let registration = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-scoped-1",
        )),
    )
    .await;
    let registration = response_json(registration).await;
    let run_id = registration["runId"].as_str().expect("public run id");

    let wrong_matter_lookup = lifecycle_request(
        &fixture,
        "GET",
        &format!(
            "/api/runs/by-engine/deerflow/deerflow-scoped-1?matter_id={}",
            fixture.matter_b
        ),
        None,
    )
    .await;
    assert_eq!(wrong_matter_lookup.status(), StatusCode::NOT_FOUND);

    let wrong_actor_lookup = lifecycle_request_with_token(
        &fixture,
        &fixture.second_human_token,
        "GET",
        &format!(
            "/api/runs/by-engine/deerflow/deerflow-scoped-1?matter_id={}",
            fixture.matter_a
        ),
        None,
    )
    .await;
    assert_eq!(wrong_actor_lookup.status(), StatusCode::NOT_FOUND);

    let source_routes = [
        (
            format!(
                "/api/runs/{run_id}/engine-events?matter_id={}",
                fixture.matter_a
            ),
            serde_json::json!({
                "events": [{
                    "engineEventId": "forbidden:event",
                    "type": "CUSTOM",
                    "payload": {
                        "name": "evidence_gap",
                        "value": { "reason": "scope probe" }
                    }
                }]
            }),
        ),
        (
            format!(
                "/api/runs/{run_id}/engine-state?matter_id={}",
                fixture.matter_a
            ),
            serde_json::json!({ "status": "running" }),
        ),
        (
            format!(
                "/api/runs/{run_id}/engine-cancel-ack?matter_id={}",
                fixture.matter_a
            ),
            serde_json::json!({ "status": "cancelled" }),
        ),
    ];
    for (uri, body) in source_routes {
        for token in [&fixture.second_human_token, &fixture.second_service_token] {
            let refused =
                lifecycle_request_with_token(&fixture, token, "POST", &uri, Some(body.clone()))
                    .await;
            assert_eq!(
                refused.status(),
                StatusCode::NOT_FOUND,
                "wrong actor must not discover source route {uri}"
            );
        }
        let wrong_matter = lifecycle_request(
            &fixture,
            "POST",
            &uri.replace(&fixture.matter_a.to_string(), &fixture.matter_b.to_string()),
            Some(body),
        )
        .await;
        assert_eq!(wrong_matter.status(), StatusCode::NOT_FOUND);
    }

    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM agent_run_events
         WHERE run_id = $1",
    )
    .bind(Uuid::parse_str(run_id).expect("run UUID"))
    .fetch_one(fixture.store.pool())
    .await
    .expect("count source events after refused requests");
    assert_eq!(event_count, 1);

    cleanup_fixture(&fixture).await;
}

#[tokio::test]
#[ignore = "requires a migrated Postgres test database"]
async fn deerflow_engine_migration_enforces_global_source_binding_idempotently() {
    let pool = migrated_pool().await;
    pacgate_tenant::run_migrations(&pool)
        .await
        .expect("migration 012 rerun must be idempotent");

    let index_definition: String = sqlx::query_scalar(
        "SELECT indexdef
         FROM pg_indexes
         WHERE schemaname = 'public'
           AND indexname = 'agent_runs_unique_engine_run'",
    )
    .fetch_one(&pool)
    .await
    .expect("source binding unique index");
    assert!(index_definition.contains("ON public.agent_runs USING btree (engine, engine_run_id)"));
    assert!(index_definition.contains("WHERE (engine_run_id IS NOT NULL)"));

    let fixture = run_plane_fixture().await;
    let first = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_a,
            "deerflow-global-binding",
        )),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);

    let collision = lifecycle_request(
        &fixture,
        "POST",
        "/api/runs/engine",
        Some(deerflow_engine_registration_body(
            fixture.matter_b,
            "deerflow-global-binding",
        )),
    )
    .await;
    assert_eq!(
        collision.status(),
        StatusCode::NOT_FOUND,
        "the global binding must not reveal a row outside the caller's requested scope"
    );
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_runs
         WHERE engine = 'deerflow' AND engine_run_id = 'deerflow-global-binding'",
    )
    .fetch_one(fixture.store.pool())
    .await
    .expect("count globally unique engine binding");
    assert_eq!(rows, 1);

    cleanup_fixture(&fixture).await;
}
