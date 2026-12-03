-- Seed the org base model for the pacgate QM deployment.
-- Idempotent: upsert on the org scope id.
-- 2026-12-03: glm-5.3-flash:cloud retired; the qm base model is now the custom-provider id
-- written by register-ollama-provider.ps1 (custom/<providerId>/<bareModelId>), matching the
-- live row in base_model_configs and PI_MODEL in compose.qm.yaml / qm.config.jsonc.
-- Do NOT put the bare tag here - qm resolves custom providers only through the custom/ prefix.
INSERT INTO base_model_configs (id, json)
VALUES ('org:pacgate', '{"modelId":"custom/ollama/minimax-m3.1-flash:cloud"}'::jsonb)
ON CONFLICT (id) DO UPDATE SET json = EXCLUDED.json;
SELECT id, json FROM base_model_configs;