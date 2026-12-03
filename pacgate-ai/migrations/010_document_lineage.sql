-- Pacgate document lineage and supersession.
--
-- Documents can be separate files or versions of one named document family.
-- Retrieval must know which side is current. This table records explicit
-- base/revised relationships without asking an embedding model to infer them.

CREATE TABLE IF NOT EXISTS document_lineage (
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    matter_id UUID NOT NULL REFERENCES matters(id) ON DELETE CASCADE,
    base_document_id UUID NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    revised_document_id UUID NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    relation_type TEXT NOT NULL CHECK (relation_type = 'supersedes'),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, matter_id, base_document_id, revised_document_id),
    CONSTRAINT document_lineage_distinct_documents CHECK (
        base_document_id <> revised_document_id
    )
);

CREATE INDEX IF NOT EXISTS idx_document_lineage_revised
    ON document_lineage (tenant_id, matter_id, revised_document_id);
CREATE INDEX IF NOT EXISTS idx_document_lineage_base
    ON document_lineage (tenant_id, matter_id, base_document_id);

-- A lineage pair is valid only when both document rows belong to the same
-- tenant and matter as the relation itself. PostgreSQL cannot express a
-- tenant/matter pair from two foreign keys with a single simple constraint,
-- so the application/API write points enforce this invariant at insertion.

CREATE TABLE IF NOT EXISTS entity_links (
    tenant_id UUID NOT NULL,
    matter_id UUID NOT NULL,
    token TEXT NOT NULL,
    document_id UUID NOT NULL,
    chunk_id UUID NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, matter_id, token, chunk_id),
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE,
    FOREIGN KEY (matter_id) REFERENCES matters(id) ON DELETE CASCADE,
    FOREIGN KEY (document_id) REFERENCES documents(id) ON DELETE CASCADE,
    FOREIGN KEY (chunk_id) REFERENCES kb_chunks(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_entity_links_token
    ON entity_links (tenant_id, matter_id, token);

CREATE TABLE IF NOT EXISTS pacgate_data_migrations (
    name TEXT PRIMARY KEY,
    applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Migration 010 originally created the two tables without reconciling existing
-- client data. New uploads and new sanitization runs populated them, but rows
-- already present at upgrade time stayed invisible to both retrieval paths.
-- This block runs once and remains retryable: PostgreSQL rolls back the whole DO
-- statement if either insert fails, so the marker is written only after all data
-- is present. The conflict clauses also make concurrent API starts harmless.
DO $migration$
BEGIN
    IF NOT EXISTS (
        SELECT 1
          FROM pacgate_data_migrations
         WHERE name = '010-lineage-entity-backfill-v1'
    ) THEN
        WITH versioned_documents AS (
            SELECT tenant_id,
                   matter_id,
                   id AS base_document_id,
                   LEAD(id) OVER (
                       PARTITION BY tenant_id, matter_id, name
                       ORDER BY version, created_at, id
                   ) AS revised_document_id
              FROM documents
        )
        INSERT INTO document_lineage (
            tenant_id,
            matter_id,
            base_document_id,
            revised_document_id,
            relation_type
        )
        SELECT tenant_id,
               matter_id,
               base_document_id,
               revised_document_id,
               'supersedes'
          FROM versioned_documents
         WHERE revised_document_id IS NOT NULL
        ON CONFLICT DO NOTHING;

        INSERT INTO entity_links (
            tenant_id,
            matter_id,
            token,
            document_id,
            chunk_id
        )
        SELECT DISTINCT chunk.tenant_id,
                        chunk.matter_id,
                        (match.capture)[1],
                        chunk.document_id,
                        chunk.id
          FROM kb_chunks chunk
          CROSS JOIN LATERAL regexp_matches(
              chunk.content,
              '(\[[A-Z][A-Z0-9]*(_[A-Z0-9]+)*_[0-9A-F]{16}\])',
              'g'
          ) AS match(capture)
         WHERE chunk.sanitization_state = 'sanitized'
        ON CONFLICT DO NOTHING;

        INSERT INTO pacgate_data_migrations (name)
        VALUES ('010-lineage-entity-backfill-v1')
        ON CONFLICT DO NOTHING;
    END IF;
END
$migration$;
