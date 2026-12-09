-- DeerFlow remains authoritative for native execution state. This migration
-- only adds the global lookup identity for Pacgate's public projection row.

CREATE UNIQUE INDEX IF NOT EXISTS agent_runs_unique_engine_run
    ON agent_runs (engine, engine_run_id)
    WHERE engine_run_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_agent_runs_engine_lookup
    ON agent_runs (tenant_id, matter_id, engine, engine_run_id);
