-- Pacgate records the source-side receipt identity for a DeerFlow terminal
-- snapshot so a repeated snapshot with the same values is a durable no-op.
-- DeerFlow remains authoritative; this column stores a reference, never payload.

ALTER TABLE agent_runs
    ADD COLUMN IF NOT EXISTS engine_receipt_id TEXT;
