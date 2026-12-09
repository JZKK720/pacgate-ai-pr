-- Engine-published artifacts (deer-flow worker) are identified only by a
-- sourceRefId: the worker never materializes a document in the Pacgate store on
-- the delivery path, and its artifact reference is
-- (run_id, source_ref_id) derived from the output path digest.
--
-- Migration 011 required document_id or artifact_uri, which rejected
-- sourceRefId-only references, so /api/runs/:id/engine-events accepted the
-- CUSTOM artifact event but the reference had nowhere to land.
--
-- The rewrite is guarded: it runs only while the constraint still demands a
-- document or URI. Fresh databases fix the definition once; later startups see
-- the expected definition and skip the ACCESS EXCLUSIVE rewrite entirely.

DO $migration_014$
BEGIN
    IF EXISTS (
        SELECT 1
          FROM pg_constraint
         WHERE conrelid = 'agent_run_artifacts'::regclass
           AND conname = 'agent_run_artifacts_reference_check'
           AND pg_get_constraintdef(oid) NOT LIKE '%source_ref_id%'
    ) THEN
        ALTER TABLE agent_run_artifacts
            DROP CONSTRAINT agent_run_artifacts_reference_check;
        ALTER TABLE agent_run_artifacts
            ADD CONSTRAINT agent_run_artifacts_reference_check CHECK (
                document_id IS NOT NULL
                OR artifact_uri IS NOT NULL
                OR source_ref_id IS NOT NULL
            );
    END IF;
END
$migration_014$;