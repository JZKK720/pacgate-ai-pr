-- Pacgate durable AG-UI run, event, and artifact-reference plane.
--
-- The run plane is core state. It deliberately has no dependency on pgvector or
-- the RAG schema, so a run can be persisted even when document search is
-- unavailable.

CREATE TABLE IF NOT EXISTS pacgate_core_migrations (
    migration_id TEXT PRIMARY KEY,
    applied_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_matters_scope_identity
    ON matters (id, tenant_id);

CREATE UNIQUE INDEX IF NOT EXISTS idx_users_scope_identity
    ON users (id, tenant_id);

CREATE UNIQUE INDEX IF NOT EXISTS idx_documents_scope_identity
    ON documents (id, tenant_id, matter_id);

CREATE TABLE IF NOT EXISTS agent_runs (
    id                   UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    tenant_id            UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    matter_id            UUID NOT NULL,
    principal_kind       TEXT NOT NULL,
    principal_id         TEXT NOT NULL,
    actor_user_id        UUID,
    thread_id            TEXT NOT NULL,
    parent_run_id        UUID,
    client_run_key       TEXT,
    engine               TEXT NOT NULL,
    engine_run_id        TEXT,
    engine_checkpoint_id TEXT,
    authority_source     TEXT NOT NULL,
    status               TEXT NOT NULL DEFAULT 'queued',
    engine_status        TEXT,
    model_id             TEXT,
    input_event_id       TEXT,
    input_payload        JSONB NOT NULL DEFAULT '{}'::JSONB,
    dispatch_context     JSONB NOT NULL DEFAULT '{}'::JSONB,
    lease_owner          TEXT,
    lease_expires_at     TIMESTAMPTZ,
    cancel_requested_at  TIMESTAMPTZ,
    last_event_sequence  BIGINT NOT NULL DEFAULT 0,
    error_code           TEXT,
    error_message        TEXT,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    started_at           TIMESTAMPTZ,
    finished_at          TIMESTAMPTZ,
    events_pruned_at     TIMESTAMPTZ,
    events_pruned_through_sequence BIGINT NOT NULL DEFAULT 0,
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT agent_runs_status_check CHECK (
        status IN (
            'queued',
            'running',
            'cancelling',
            'completed',
            'failed',
            'cancelled',
            'interrupted_unknown'
        )
    ),
    CONSTRAINT agent_runs_last_event_sequence_check CHECK (
        last_event_sequence >= 0
    ),
    CONSTRAINT agent_runs_events_pruned_through_sequence_check CHECK (
        events_pruned_through_sequence >= 0
        AND events_pruned_through_sequence <= last_event_sequence
    ),
    CONSTRAINT agent_runs_matter_scope_fk
        FOREIGN KEY (matter_id, tenant_id)
        REFERENCES matters(id, tenant_id)
        ON DELETE CASCADE,
    CONSTRAINT agent_runs_parent_fk
        FOREIGN KEY (parent_run_id)
        REFERENCES agent_runs(id)
        ON DELETE SET NULL,
    CONSTRAINT agent_runs_scope_unique
        UNIQUE (id, tenant_id, matter_id)
);

ALTER TABLE agent_runs
    ADD COLUMN IF NOT EXISTS events_pruned_at TIMESTAMPTZ;
ALTER TABLE agent_runs
    ADD COLUMN IF NOT EXISTS cancel_requested_at TIMESTAMPTZ;
ALTER TABLE agent_runs
    ADD COLUMN IF NOT EXISTS events_pruned_through_sequence BIGINT NOT NULL DEFAULT 0;

-- The actor FK is declared outside CREATE TABLE so this migration also upgrades
-- a database that applied Task 1's original global-user FK. SET NULL is scoped
-- to actor_user_id; tenant_id must remain immutable and NOT NULL.

-- Client idempotency is namespaced by the complete acting identity. Recreate
-- the original Task 1 index when upgrading so a service subject that acts for
-- two provisioned users is not collapsed into one run.
CREATE UNIQUE INDEX IF NOT EXISTS agent_runs_client_run_key_unique
    ON agent_runs (
        tenant_id,
        matter_id,
        principal_kind,
        principal_id,
        actor_user_id,
        client_run_key
    )
    WHERE client_run_key IS NOT NULL
      AND actor_user_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_agent_runs_scope_status
    ON agent_runs (
        tenant_id,
        matter_id,
        principal_kind,
        principal_id,
        actor_user_id,
        status,
        created_at
    );

-- The partial watermark predicate re-enables bounded retention when a later
-- replay audit advances the immutable last-event sequence.
CREATE INDEX IF NOT EXISTS idx_agent_runs_terminal_event_retention
    ON agent_runs (finished_at, id)
    WHERE status IN (
        'completed',
        'failed',
        'cancelled',
        'interrupted_unknown'
    )
      AND events_pruned_through_sequence < last_event_sequence;

CREATE TABLE IF NOT EXISTS agent_run_events (
    run_id          UUID NOT NULL,
    tenant_id       UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    matter_id       UUID NOT NULL,
    sequence        BIGINT NOT NULL,
    type            TEXT NOT NULL,
    payload         JSONB NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    engine_event_id TEXT,
    operation_id    TEXT,
    event_source    TEXT NOT NULL,
    redaction_class TEXT NOT NULL,

    PRIMARY KEY (run_id, sequence),
    CONSTRAINT agent_run_events_sequence_check CHECK (sequence > 0),
    CONSTRAINT agent_run_events_run_scope_fk
        FOREIGN KEY (run_id, tenant_id, matter_id)
        REFERENCES agent_runs(id, tenant_id, matter_id)
        ON DELETE CASCADE,
    CONSTRAINT agent_run_events_matter_scope_fk
        FOREIGN KEY (matter_id, tenant_id)
        REFERENCES matters(id, tenant_id)
        ON DELETE CASCADE
);

CREATE UNIQUE INDEX IF NOT EXISTS agent_run_events_engine_event_unique
    ON agent_run_events (run_id, event_source, engine_event_id)
    WHERE engine_event_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_agent_run_events_scope_replay
    ON agent_run_events (tenant_id, matter_id, run_id, sequence);

CREATE TABLE IF NOT EXISTS agent_run_artifacts (
    run_id        UUID NOT NULL,
    tenant_id     UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    matter_id     UUID NOT NULL,
    source_ref_id TEXT,
    document_id   UUID,
    artifact_uri  TEXT,
    purpose       TEXT NOT NULL,
    state         TEXT NOT NULL,
    lineage       JSONB NOT NULL DEFAULT '{}'::JSONB,

    CONSTRAINT agent_run_artifacts_reference_check CHECK (
        document_id IS NOT NULL OR artifact_uri IS NOT NULL
    ),
    CONSTRAINT agent_run_artifacts_run_scope_fk
        FOREIGN KEY (run_id, tenant_id, matter_id)
        REFERENCES agent_runs(id, tenant_id, matter_id)
        ON DELETE CASCADE,
    CONSTRAINT agent_run_artifacts_matter_scope_fk
        FOREIGN KEY (matter_id, tenant_id)
        REFERENCES matters(id, tenant_id)
        ON DELETE CASCADE
);

CREATE UNIQUE INDEX IF NOT EXISTS agent_run_artifacts_source_ref_unique
    ON agent_run_artifacts (run_id, source_ref_id)
    WHERE source_ref_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_agent_run_artifacts_run
    ON agent_run_artifacts (tenant_id, matter_id, run_id);

-- The repair portion of migration 011 is destructive and versioned. Every
-- startup still executes the additive IF NOT EXISTS DDL above, but the index
-- and constraint rewrites plus data backfills run exactly once.
DO $migration_011$
BEGIN
    IF EXISTS (
        SELECT 1
          FROM pacgate_core_migrations
         WHERE migration_id = '011_agent_run_plane_destructive_v1'
    ) THEN
        RETURN;
    END IF;

    ALTER TABLE agent_runs
        DROP CONSTRAINT IF EXISTS agent_runs_events_pruned_through_sequence_check;
    ALTER TABLE agent_runs
        ADD CONSTRAINT agent_runs_events_pruned_through_sequence_check CHECK (
            events_pruned_through_sequence >= 0
            AND events_pruned_through_sequence <= last_event_sequence
        );
    ALTER TABLE agent_runs
        DROP CONSTRAINT IF EXISTS agent_runs_actor_user_id_fkey;
    ALTER TABLE agent_runs
        DROP CONSTRAINT IF EXISTS agent_runs_actor_scope_fk;
    ALTER TABLE agent_runs
        ADD CONSTRAINT agent_runs_actor_scope_fk
            FOREIGN KEY (actor_user_id, tenant_id)
            REFERENCES users(id, tenant_id)
            ON DELETE SET NULL (actor_user_id);

    DROP INDEX IF EXISTS agent_runs_client_run_key_unique;
    CREATE UNIQUE INDEX agent_runs_client_run_key_unique
        ON agent_runs (
            tenant_id,
            matter_id,
            principal_kind,
            principal_id,
            actor_user_id,
            client_run_key
        )
        WHERE client_run_key IS NOT NULL
          AND actor_user_id IS NOT NULL;
    DROP INDEX IF EXISTS idx_agent_runs_scope_status;
    CREATE INDEX idx_agent_runs_scope_status
        ON agent_runs (
            tenant_id,
            matter_id,
            principal_kind,
            principal_id,
            actor_user_id,
            status,
            created_at
        );
    DROP INDEX IF EXISTS idx_agent_runs_terminal_event_retention;
    CREATE INDEX idx_agent_runs_terminal_event_retention
        ON agent_runs (finished_at, id)
        WHERE status IN (
            'completed',
            'failed',
            'cancelled',
            'interrupted_unknown'
        )
          AND events_pruned_through_sequence < last_event_sequence;
    DROP INDEX IF EXISTS agent_run_events_engine_event_unique;
    CREATE UNIQUE INDEX agent_run_events_engine_event_unique
        ON agent_run_events (run_id, event_source, engine_event_id)
        WHERE engine_event_id IS NOT NULL;

    ALTER TABLE agent_run_artifacts
        DROP CONSTRAINT IF EXISTS agent_run_artifacts_document_scope_fk;
    ALTER TABLE agent_run_artifacts
        ADD CONSTRAINT agent_run_artifacts_document_scope_fk
            FOREIGN KEY (document_id, tenant_id, matter_id)
            REFERENCES documents(id, tenant_id, matter_id)
            ON DELETE CASCADE;

    WITH legacy_pruned_watermarks AS MATERIALIZED (
        SELECT
            r.id,
            r.tenant_id,
            r.matter_id,
            r.last_event_sequence,
            MIN(e.sequence) AS first_retained_sequence
        FROM agent_runs r
        LEFT JOIN agent_run_events e
          ON e.run_id = r.id
         AND e.tenant_id = r.tenant_id
         AND e.matter_id = r.matter_id
        WHERE r.events_pruned_at IS NOT NULL
          AND r.events_pruned_through_sequence = 0
        GROUP BY r.id, r.tenant_id, r.matter_id, r.last_event_sequence
    ),
    backfilled_watermarks AS (
        SELECT
            id,
            tenant_id,
            matter_id,
            CASE
                WHEN first_retained_sequence IS NULL
                    THEN last_event_sequence
                ELSE GREATEST(
                    0::BIGINT,
                    LEAST(last_event_sequence, first_retained_sequence - 1::BIGINT)
                )
            END AS events_pruned_through_sequence
        FROM legacy_pruned_watermarks
    )
    UPDATE agent_runs r
       SET events_pruned_through_sequence = b.events_pruned_through_sequence
      FROM backfilled_watermarks b
     WHERE r.id = b.id
       AND r.tenant_id = b.tenant_id
       AND r.matter_id = b.matter_id
       AND r.events_pruned_at IS NOT NULL
       AND r.events_pruned_through_sequence = 0
       AND r.events_pruned_through_sequence
           IS DISTINCT FROM b.events_pruned_through_sequence;

    UPDATE agent_runs
       SET error_code = CASE
           WHEN status = 'cancelled' THEN 'cancelled'
           WHEN status = 'interrupted_unknown' THEN 'interrupted_unknown'
           WHEN status = 'failed' AND error_code IN (
               'model_error',
               'tool_error',
               'journal_unavailable',
               'lease_lost',
               'run_timeout',
               'internal_error'
           ) THEN error_code
           WHEN status = 'failed' THEN 'internal_error'
           ELSE NULL
       END,
       error_message = CASE
           WHEN status = 'cancelled'
               THEN 'The run was cancelled.'
           WHEN status = 'interrupted_unknown'
               THEN 'The run was interrupted; the outcome of in-flight work could not be determined.'
           WHEN status = 'failed' AND error_code = 'model_error'
               THEN 'The model provider could not complete the run.'
           WHEN status = 'failed' AND error_code = 'tool_error'
               THEN 'A tool could not complete the run.'
           WHEN status = 'failed' AND error_code = 'journal_unavailable'
               THEN 'The run could not persist required execution state.'
           WHEN status = 'failed' AND error_code = 'lease_lost'
               THEN 'The run worker no longer owns the execution lease.'
           WHEN status = 'failed' AND error_code = 'run_timeout'
               THEN 'The run exceeded its allowed execution time.'
           WHEN status = 'failed'
               THEN 'The run failed.'
           ELSE NULL
       END
     WHERE error_code IS NOT NULL
        OR error_message IS NOT NULL
        OR status IN ('cancelled', 'interrupted_unknown', 'failed');

    INSERT INTO pacgate_core_migrations (migration_id)
    VALUES ('011_agent_run_plane_destructive_v1');
END
$migration_011$;

-- Additive recovery remains safe after the versioned repair marker is present.
DO $migration_011_additive$
BEGIN
    IF NOT EXISTS (
        SELECT 1
          FROM pg_constraint
         WHERE conrelid = 'agent_runs'::regclass
           AND conname = 'agent_runs_events_pruned_through_sequence_check'
    ) THEN
        ALTER TABLE agent_runs
            ADD CONSTRAINT agent_runs_events_pruned_through_sequence_check CHECK (
                events_pruned_through_sequence >= 0
                AND events_pruned_through_sequence <= last_event_sequence
            );
    END IF;
    IF NOT EXISTS (
        SELECT 1
          FROM pg_constraint
         WHERE conrelid = 'agent_runs'::regclass
           AND conname = 'agent_runs_actor_scope_fk'
    ) THEN
        ALTER TABLE agent_runs
            ADD CONSTRAINT agent_runs_actor_scope_fk
                FOREIGN KEY (actor_user_id, tenant_id)
                REFERENCES users(id, tenant_id)
                ON DELETE SET NULL (actor_user_id);
    END IF;
    IF NOT EXISTS (
        SELECT 1
          FROM pg_constraint
         WHERE conrelid = 'agent_run_artifacts'::regclass
           AND conname = 'agent_run_artifacts_document_scope_fk'
    ) THEN
        ALTER TABLE agent_run_artifacts
            ADD CONSTRAINT agent_run_artifacts_document_scope_fk
                FOREIGN KEY (document_id, tenant_id, matter_id)
                REFERENCES documents(id, tenant_id, matter_id)
                ON DELETE CASCADE;
    END IF;
END
$migration_011_additive$;
