-- changes/0002_account_frozen_files.sql
-- From OpenViking v0.5.7 (ghcr.io/volcengine/openviking@sha256:2acb732e8b492cafe3ff3da821655f977593b1c0cc4d48e3c5ed8eeb70693e03)
-- path: openviking/server/account_stores/sql/changes/0002_account_frozen_files.sql
--
-- Account authorization metadata: at most ten canonical user file URIs as JSON.
-- Upstream says: "Apply before starting an upgraded MySQL or PostgreSQL
-- account-store runtime."
-- Upstream ships this as a bare ALTER TABLE; we make it idempotent so the
-- provision script can re-run safely.
ALTER TABLE ov_accounts ADD COLUMN IF NOT EXISTS frozen_files TEXT;
