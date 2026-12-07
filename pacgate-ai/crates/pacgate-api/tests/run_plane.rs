#![cfg(test)]

use sqlx::{Postgres, Transaction};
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
