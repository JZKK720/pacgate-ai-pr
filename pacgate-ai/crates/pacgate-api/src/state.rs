use std::sync::Arc;

use pacgate_agent::{AgentLoop, ToolDispatcher};
use pacgate_auth::AuthService;
use pacgate_docx::FsDocumentStore;
use pacgate_llm::LlmRouter;
use pacgate_rag::RagStore;
use pacgate_search::SearchRouter;
use pacgate_tenant::{MatterStore, TenantStore};

use crate::run_store::RunStore;
use crate::RunWorker;

pub(crate) const DEFAULT_RUN_EVENT_RETENTION_DAYS: u64 = 30;
pub(crate) const MAX_RUN_EVENT_RETENTION_DAYS: u64 = 3_650;
const RUN_EVENT_RETENTION_DAYS_ENV: &str = "PACGATE_RUN_EVENT_RETENTION_DAYS";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RunEventRetentionConfig {
    days: u64,
}

#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub(crate) enum RunEventRetentionConfigError {
    #[error("{RUN_EVENT_RETENTION_DAYS_ENV} must be valid Unicode")]
    InvalidUnicode,
    #[error("{RUN_EVENT_RETENTION_DAYS_ENV} must be an integer")]
    InvalidInteger,
    #[error("{RUN_EVENT_RETENTION_DAYS_ENV} must be greater than zero")]
    NonPositive,
    #[error("{RUN_EVENT_RETENTION_DAYS_ENV} must not exceed {MAX_RUN_EVENT_RETENTION_DAYS} days")]
    Unreasonable,
}

impl RunEventRetentionConfig {
    pub(crate) fn parse(value: Option<&str>) -> Result<Self, RunEventRetentionConfigError> {
        let Some(value) = value else {
            return Ok(Self::default());
        };
        let days = value
            .trim()
            .parse::<u64>()
            .map_err(|_| RunEventRetentionConfigError::InvalidInteger)?;
        if days == 0 {
            return Err(RunEventRetentionConfigError::NonPositive);
        }
        if days > MAX_RUN_EVENT_RETENTION_DAYS {
            return Err(RunEventRetentionConfigError::Unreasonable);
        }
        Ok(Self { days })
    }

    pub(crate) fn from_env() -> Result<Self, RunEventRetentionConfigError> {
        match std::env::var(RUN_EVENT_RETENTION_DAYS_ENV) {
            Ok(value) => Self::parse(Some(&value)),
            Err(std::env::VarError::NotPresent) => Ok(Self::default()),
            Err(std::env::VarError::NotUnicode(_)) => {
                Err(RunEventRetentionConfigError::InvalidUnicode)
            }
        }
    }

    pub(crate) const fn days(self) -> u64 {
        self.days
    }
}

impl Default for RunEventRetentionConfig {
    fn default() -> Self {
        Self {
            days: DEFAULT_RUN_EVENT_RETENTION_DAYS,
        }
    }
}

/// How many sanitize jobs may hold a detector set at once.
///
/// A sanitize job builds its own detector set, and with NER enabled that is a
/// 393 MiB allocation of resident F32 weights (measured 2026-09-27). Without a
/// bound, concurrency equals the Tokio worker count - 32 on the client hardware,
/// which has no CPU cap in compose - so the worst case is 32 x 393 MiB = 12.6 GiB
/// and an out-of-memory kill.
///
/// 2 keeps the detector peak near 786 MiB. This endpoint is a document job, not a
/// latency-critical one, so queueing beats allocating a larger peak.
pub const SANITIZE_MAX_CONCURRENT: usize = 2;

/// Shared application state injected into all Axum handlers via `State<AppState>`.
#[derive(Clone)]
pub struct AppState {
    pub agent_loop: Arc<AgentLoop>,
    pub router: Arc<LlmRouter>,
    pub dispatcher: Arc<ToolDispatcher>,
    pub config: Arc<AppConfig>,
    pub doc_store: Arc<FsDocumentStore>,
    pub matter_store: Arc<MatterStore>,
    pub tenant_store: Arc<TenantStore>,
    pub auth: Arc<AuthService>,
    pub search: Arc<SearchRouter>,
    /// Optional RAG store — only available when Postgres is connected.
    /// When None, the `/api/kb/search` endpoint returns 503.
    pub rag: Option<Arc<RagStore>>,
    /// Embedding service for ingesting extracted OCR text as pending chunks.
    pub embedding: pacgate_rag::EmbeddingService,
    /// Durable run lifecycle, event journal, leases, and artifact references.
    pub run_store: Arc<RunStore>,
    pub db: sqlx::PgPool,
    /// Admission control for sanitize jobs. See `SANITIZE_MAX_CONCURRENT`.
    /// Held for the duration of the detector build and the sanitize call.
    pub sanitize_slots: Arc<tokio::sync::Semaphore>,
}

impl AppState {
    /// Construct the process-owned worker from this exact dependency graph.
    ///
    /// The worker is started by `main`, not by a route, so durable execution does
    /// not depend on AG-UI enablement or an HTTP/SSE receiver remaining alive.
    pub fn run_worker(&self) -> RunWorker {
        RunWorker::from_env(self.clone())
    }

    /// Resolve the LLM router for a tenant. If the tenant's
    /// `config_json.model_overrides` is non-empty, build a router from those
    /// overrides; otherwise fall back to the shared default router.
    pub async fn router_for_tenant(
        &self,
        tenant_id: &pacgate_core::TenantId,
    ) -> Result<Arc<LlmRouter>, pacgate_core::PacgateError> {
        let tenant = self
            .tenant_store
            .get(tenant_id)
            .await
            .map_err(|e| {
                pacgate_core::PacgateError::ValidationError(format!(
                    "tenant lookup failed: {e}"
                ))
            })?;

        if tenant.config.model_overrides.is_empty() {
            return Ok(self.router.clone());
        }

        Ok(Arc::new(LlmRouter::new(
            tenant.config.model_overrides.clone(),
            std::collections::HashMap::new(),
        )))
    }

    /// Take a sanitize slot, or `None` when both are in use.
    ///
    /// Non-blocking on purpose: the caller decides what to do, and returns 503.
    /// Failing closed means a *rejected* job, never a silently skipped one - if a
    /// job were dropped instead, its document would stay `pending` and
    /// unsearchable while the caller believed the sanitize had succeeded.
    pub fn try_acquire_sanitize_slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.sanitize_slots.clone().try_acquire_owned().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_admission_bound_is_small_deliberately_and_documented() {
        // The tripwire on the number. Raising the constant without redoing the
        // arithmetic below should require deleting an assertion that says why.
        assert_eq!(
            SANITIZE_MAX_CONCURRENT, 2,
            "changing this changes peak memory: 393 MiB per concurrent sanitize \
             job, measured 2026-09-27. Re-measure before raising it."
        );
        const {
            assert!(
                SANITIZE_MAX_CONCURRENT * 393 < 1024,
                "keep the detector-memory peak under 1 GiB"
            );
        }
    }

    #[test]
    fn retention_config_defaults_to_30_days_and_rejects_zero() {
        assert_eq!(
            RunEventRetentionConfig::parse(None)
                .expect("missing retention config uses the default")
                .days(),
            DEFAULT_RUN_EVENT_RETENTION_DAYS
        );
        assert!(RunEventRetentionConfig::parse(Some("0")).is_err());
        assert!(RunEventRetentionConfig::parse(Some(" 0 ")).is_err());
    }

    #[test]
    fn retention_config_rejects_invalid_and_unreasonable_values() {
        for value in ["", "-1", "not-a-number", "3651", "18446744073709551616"] {
            assert!(
                RunEventRetentionConfig::parse(Some(value)).is_err(),
                "invalid retention value {value:?} must fail"
            );
        }
        assert_eq!(
            RunEventRetentionConfig::parse(Some("3650"))
                .expect("the maximum supported horizon is valid")
                .days(),
            MAX_RUN_EVENT_RETENTION_DAYS
        );
    }
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub data_dir: std::path::PathBuf,
    pub max_upload_mb: u64,
    /// JWT secret for auth tokens
    pub jwt_secret: String,
    /// Default tenant ID for single-tenant pilot deployments
    pub default_tenant: String,
    /// Directory containing YAML workflow templates (optional).
    /// When set, the API merges built-in + YAML workflows.
    pub workflows_dir: Option<std::path::PathBuf>,
    /// Directory containing the bundled read-only skill seeds (optional).
    /// `deploy/client-bundle/deer-flow-skills`, mounted at
    /// `PACGATE_SKILLS_DIR`; served by `GET /api/skills` (plan 043).
    pub skills_dir: Option<std::path::PathBuf>,
    /// Base URL of ocr-service, e.g. http://ocr-service:8100. None disables
    /// extraction (fail closed: extract_document errors rather than guessing).
    pub ocr_service_url: Option<String>,
    /// Directory with the local NER weights (config.json, model.safetensors,
    /// vocab.txt). None runs Tier-1 rules only; Some-but-broken fails the job.
    pub ner_model_dir: Option<String>,
    /// Whether `POST /api/auth/register` may create an account unauthenticated.
    ///
    /// This route had NO gate at all: it was reachable through nginx on the LAN
    /// and created a working `attorney` account in the default tenant, from which
    /// `GET /api/matters` returns the tenant's matter list. On a legal-matter
    /// system that is client-identifying data reachable by anyone on the network.
    ///
    /// Mirrors the name deer-flow already uses (`auth.local.allow_registration`)
    /// so one concept does not carry two names across the two services.
    ///
    /// Defaults to **true** so an un-bumped deployment behaves exactly as before -
    /// compose sets `PACGATE_ALLOW_REGISTRATION=false` on the client stack, which
    /// is what actually closes the door. Flipping the default would silently
    /// change behaviour for any existing caller that relies on open registration.
    pub allow_registration: bool,
    /// Secret the sanitizer derives its identifier tokens from.
    ///
    /// MEASURED 2026-11-03: the tokens used to be stamped with the job's ALLOCATION
    /// INDEX, so the same person got a different token in every document and a
    /// matter's corpus could not be joined on the number. The tag is now
    /// HMAC-SHA256(matter key, class | normalized value), which only produces a
    /// stable answer if every job in a matter uses the SAME key.
    ///
    /// Read from `PACGATE_SANITIZER_KEY`. Two consequences a deployment must know:
    ///
    ///   * Losing or changing it does not destroy data - the mapping that resolves a
    ///     token to its original is stored server-side per job - but tokens minted
    ///     before and after the change will not agree, so cross-document correlation
    ///     is lost for material spanning the change.
    ///   * It must be set per deployment and must not be shared between client sites,
    ///     or two sites' corpora could be joined on a person if ever merged.
    ///
    /// `None` means "no key configured": the sanitizer falls back to a per-process
    /// random key, which is safe but gives up cross-document correlation. That is the
    /// honest default - inventing a constant would be worse than an obvious gap.
    pub sanitizer_key: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            data_dir: std::path::PathBuf::from("./data"),
            max_upload_mb: 50,
            jwt_secret: "change-me-in-production".to_string(),
            default_tenant: "default-firm".to_string(),
            workflows_dir: None,
            skills_dir: None,
            ocr_service_url: None,
            ner_model_dir: None,
            allow_registration: true,
            sanitizer_key: None,
        }
    }
}
