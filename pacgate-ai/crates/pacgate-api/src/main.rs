//! Pacgate-ai API server entry point.
//!
//! Wires the Postgres pool, document store, matter store, tenant store,
//! LLM router, and agent loop into `AppState`, then starts the Axum server.

use std::{future::IntoFuture, sync::Arc};

use pacgate_agent::{AgentLoop, ToolDispatcher};
use pacgate_api::{build_router, AppConfig, AppState, RunStore};
use pacgate_docx::FsDocumentStore;
use pacgate_llm::LlmRouter;
use pacgate_tenant::{run_migrations, MatterStore, TenantStore};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Initialize logging
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    tracing::info!("Pacgate-ai API server starting up");

    // Load config from environment
    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://pacgate:pacgate@localhost:5432/pacgate".to_string());
    let data_dir = std::env::var("DATA_DIR").unwrap_or_else(|_| "./data/tenants".to_string());
    let jwt_secret = std::env::var("PACGATE_JWT_SECRET")
        .unwrap_or_else(|_| "change-me-in-production".to_string());
    let default_tenant =
        std::env::var("PACGATE_DEFAULT_TENANT").unwrap_or_else(|_| "default-firm".to_string());
    let workflows_dir = std::env::var("WORKFLOWS_DIR")
        .map(std::path::PathBuf::from)
        .ok();
    // Bundled read-only legal skill seeds (plan 043). Compose mounts
    // ./deer-flow-skills at /app/skills:ro and sets PACGATE_SKILLS_DIR.
    let skills_dir = std::env::var("PACGATE_SKILLS_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from);
    // Native IMA client for the Rust legal-journey lane (ima_api tool). Same
    // credential files deer-flow's ima-skill reads: pacgate-api mounts
    // ./data/ima at /data/ima; IMA_CONFIG_DIR overrides, HOME/.config/ima is
    // the non-container fallback. Missing files are not an error here - the
    // tool reports the skill's own "未找到 IMA 凭证" message when called.
    let ima_config_dir = std::env::var("IMA_CONFIG_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            let data_ima = std::path::PathBuf::from("/data/ima");
            data_ima.is_dir().then_some(data_ima)
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| std::path::PathBuf::from(home).join(".config/ima"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("/root/.config/ima"));
    let mut ima_config = pacgate_agent::ima::ImaConfig::new(ima_config_dir);
    if let Some(base_url) = std::env::var("IMA_BASE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        ima_config = ima_config.with_base_url(base_url);
    }
    // Ollama base URL used by BOTH the LLM router and the RAG embedding
    // service. In containerized deployments this must be host-reachable
    // (e.g. http://host.docker.internal:11434) — localhost would point at
    // the container itself.
    let ollama_url = std::env::var("OLLAMA_BASE_URL")
        .unwrap_or_else(|_| "http://localhost:11434".to_string());

    let config = Arc::new(AppConfig {
        data_dir: std::path::PathBuf::from(&data_dir),
        max_upload_mb: 50,
        jwt_secret,
        default_tenant,
        ocr_service_url: std::env::var("OCR_SERVICE_URL").ok().filter(|s| !s.is_empty()),
        ner_model_dir: std::env::var("PACGATE_NER_MODEL_DIR").ok().filter(|s| !s.is_empty()),
        workflows_dir,
        skills_dir,
        // Unauthenticated account creation. Compose ships PACGATE_ALLOW_REGISTRATION=false
        // to clients (this closed a real exposure - see auth.rs). The parse is
        // permissive in the SAFE direction: anything other than an explicit
        // true/1/yes leaves registration disabled, so a typo cannot re-open it.
        allow_registration: matches!(
            std::env::var("PACGATE_ALLOW_REGISTRATION")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "true" | "1" | "yes"
        ),
        // Key the sanitizer derives identifier tokens from. Unset means a
        // per-process random key: safe, but cross-document correlation is given
        // up. See `AppConfig::sanitizer_key`.
        sanitizer_key: std::env::var("PACGATE_SANITIZER_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty()),
    });

    // Create Postgres connection pool
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(10)
        .connect(&database_url)
        .await
        .map_err(|e| {
            tracing::error!("Failed to connect to database: {e}");
            anyhow::anyhow!("database connection failed: {e}")
        })?;

    tracing::info!("Connected to database");

    // Run migrations
    run_migrations(&pool).await?;
    tracing::info!("Migrations applied");

    // Run RAG migrations (creates kb_chunks + pgvector/tsvector schema).
    // These were previously never run at startup, so /api/kb/search queried a
    // nonexistent table and document review/generation returned no grounding.
    // If pgvector is unavailable, log and continue so the rest of the API still
    // boots (RAG search will return 503 rather than crash the whole server).
    match pacgate_rag::RagStore::run_migrations(&pool).await {
        Ok(()) => {
            let lineage_sql =
                include_str!("../../../migrations/010_document_lineage.sql");
            sqlx::raw_sql(lineage_sql)
                .execute(&pool)
                .await
                .map_err(|e| anyhow::anyhow!("lineage migration failed after RAG migration: {e}"))?;
            tracing::info!("Lineage and entity-link migrations applied");
        }
        Err(error) => {
            tracing::warn!(%error, "RAG migrations failed; RAG search and lineage entity tables will be unavailable");
        }
    }

    // Create stores
    let doc_store = Arc::new(FsDocumentStore::new(pool.clone(), &config.data_dir));
    let matter_store = Arc::new(MatterStore::with_data_dir(
        pool.clone(),
        config.data_dir.clone(),
    ));
    let tenant_store = Arc::new(TenantStore::new(pool.clone()));
    let auth = Arc::new(pacgate_auth::AuthService::new(
        config.jwt_secret.clone(),
        pool.clone(),
    ));
    let run_store = Arc::new(RunStore::new(pool.clone()));

    // Create LLM router with default local config, honoring OLLAMA_BASE_URL and
    // the per-tier model overrides (PACGATE_MODEL_MAIN / _MID / _LOW).
    //
    // The tier tags are read from the environment because the model roster is a
    // property of the machine, not of this binary. Hardcoding them meant the
    // source and the AIPC disagreed the moment either one changed, and a tag no
    // local Ollama serves returns HTTP 404 with no fallback — so one stale pin
    // failed every `/api/workflows/:id/execute` at once.
    let model_configs = pacgate_core::ModelConfig::from_env(&ollama_url);
    tracing::info!(
        "LLM tiers: {}",
        model_configs
            .iter()
            .map(|c| format!("{:?}={}", c.tier, c.model_name))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let api_keys = std::collections::HashMap::new();
    let router = Arc::new(LlmRouter::new(model_configs, api_keys));

    // Create agent loop and tool dispatcher
    // Wire the real FsDocumentStore into the agent tools so read_document /
    // generate_docx / edit_document operate on actual matter documents.
    use pacgate_core::{KbStore, WorkflowStore};

    // Workflow store backed by the YAML template directory when configured.
    // Falls back to built-in templates when WORKFLOWS_DIR is unset.
    struct YamlWorkflowStore {
        dir: Option<std::path::PathBuf>,
    }
    #[async_trait::async_trait]
    impl WorkflowStore for YamlWorkflowStore {
        async fn get_prompt(&self, workflow_id: &str) -> pacgate_core::Result<String> {
            let id = workflow_id.parse::<pacgate_core::WorkflowId>()
                .map_err(|e| pacgate_core::PacgateError::ValidationError(
                    format!("invalid workflow_id: {e}")))?;
            let workflow = self.dir.as_ref()
                .and_then(|dir| pacgate_workflow::get_workflow_all(&id, Some(dir.as_path())))
                .or_else(|| pacgate_workflow::get_workflow(&id));
            Ok(workflow
                .map(|w| serde_json::to_string(&w).unwrap_or_default())
                .unwrap_or_default())
        }
    }

    // KB store backed by the real RagStore so the agent's `kb_search` tool reads
    // the per-matter knowledge base instead of returning an empty vec.
    struct RagKbStore {
        rag: Arc<pacgate_rag::RagStore>,
        tenant_id: pacgate_core::TenantId,
    }
    #[async_trait::async_trait]
    impl KbStore for RagKbStore {
        /// The redacted rendering of one document, straight from `kb_chunks`.
        ///
        /// `None` when there is no sanitised chunk. The caller must refuse in that
        /// case - returning the original from `storage_path` is the 2026-11-03 leak.
        ///
        /// Delegates to `RagStore::sanitised_text` since 2026-11-09. This body used
        /// to be the only implementation; citation verification needed the same
        /// read, and two copies of "which rows are this document's sanitised body"
        /// is the kind of duplicate that drifts. `self.db` is kept on the struct for
        /// the other query below.
        async fn sanitised_text(
            &self,
            document_id: &pacgate_core::DocumentId,
        ) -> pacgate_core::Result<Option<String>> {
            self.rag
                .sanitised_text(&self.tenant_id, document_id)
                .await
                .map_err(|e| pacgate_core::PacgateError::StorageError(e.to_string()))
        }

        async fn search(
            &self,
            matter_id: &pacgate_core::MatterId,
            query: &str,
            top_k: u32,
        ) -> pacgate_core::Result<Vec<pacgate_core::KbChunk>> {
            let results = self.rag.search(
                &self.tenant_id,
                matter_id,
                query,
                top_k,
                &pacgate_rag::SearchFilter::new(),
            ).await.map_err(|e| pacgate_core::PacgateError::ValidationError(e.to_string()))?;
            Ok(results.into_iter().map(|r| pacgate_core::KbChunk {
                score: r.score,
                // RagStore does not return the document_id; the agent uses text
                // for context. Preserve the doc name as the source label.
                document_id: pacgate_core::DocumentId(uuid::Uuid::nil()),
                page: r.page.unwrap_or(0),
                text: r.content,
            }).collect())
        }
    }

    // Fallback KB store used only when the RAG store is unavailable (e.g. the
    // DB image lacks pgvector). Returns no chunks rather than erroring.
    struct EmptyKbStore;
    #[async_trait::async_trait]
    impl KbStore for EmptyKbStore {
        async fn sanitised_text(
            &self,
            _document_id: &pacgate_core::DocumentId,
        ) -> pacgate_core::Result<Option<String>> {
            // No chunks exist without a working RAG store, so refuse rather than
            // let the caller fall back to the unredacted original.
            Ok(None)
        }

        async fn search(
            &self,
            _matter_id: &pacgate_core::MatterId,
            _query: &str,
            _top_k: u32,
        ) -> pacgate_core::Result<Vec<pacgate_core::KbChunk>> {
            Ok(Vec::new())
        }
    }

    // Create search router with all data source connectors
    let search = Arc::new(pacgate_search::default_router());

    // Create RAG store (optional — requires Ollama embedding service)
    // Reuses `ollama_url` read at config load (shared with the LLM router).
    let embedding_model = std::env::var("OLLAMA_EMBED_MODEL")
        .unwrap_or_else(|_| "nomic-embed-text".to_string());
    let embed_svc = pacgate_rag::EmbeddingService::new(&ollama_url, &embedding_model);
    let rag = {
        tracing::info!(
            "RAG store initialized (ollama={}, model={})",
            ollama_url,
            embedding_model
        );
        Some(Arc::new(pacgate_rag::RagStore::new(pool.clone(), embed_svc.clone())))
    };

    let dispatcher = {
        // Tenant id used by the KB store and the /api/kb/search handler. The
        // default tenant slug is a string (e.g. "default-firm") but kb_search
        // and the RAG store need a UUID TenantId. Resolve it once here from the
        // tenant store by slug, falling back to the literal parse for existing
        // setups that already store a UUID in PACGATE_DEFAULT_TENANT.
        let tenant_id = match tenant_store.get_by_slug(&config.default_tenant).await {
            Ok(t) => t.id,
            Err(_) => config.default_tenant.parse::<uuid::Uuid>()
                .map(pacgate_core::TenantId)
                .unwrap_or(pacgate_core::TenantId(uuid::Uuid::nil())),
        };

        let kb_store: Arc<dyn KbStore> = match &rag {
            Some(rag_store) => Arc::new(RagKbStore {
                rag: rag_store.clone(),
                tenant_id,
            }),
            None => Arc::new(EmptyKbStore),
        };

        // Bundled legal skills + IMA for the in-process agent loop (the Rust
        // legal-journey lane behind /api/chat and /api/workflows/:id/execute).
        // Without these the loop could neither see the 百宸 skills / ima-skill
        // nor call IMA, and answered that they were missing.
        let mut dispatcher = ToolDispatcher::new(
            doc_store.clone(),
            Arc::new(YamlWorkflowStore {
                dir: config.workflows_dir.clone(),
            }),
            kb_store,
        )
        .with_search_router(search.clone())
        .with_ima(ima_config);
        if let Some(skills) = config.skills_dir.clone() {
            dispatcher = dispatcher.with_skills_dir(skills);
        }
        Arc::new(dispatcher)
    };
    let agent_loop = Arc::new(AgentLoop::new(router.clone(), dispatcher.clone()));

    // Build application state
    let state = AppState {
        agent_loop,
        router,
        dispatcher,
        config,
        doc_store,
        matter_store,
        tenant_store,
        auth,
        search,
        rag,
        embedding: embed_svc,
        run_store,
        db: pool,
        // Admission control for the NER detector allocation. Built once and
        // shared by every request through the Arc in AppState. See
        // SANITIZE_MAX_CONCURRENT for the arithmetic behind the count.
        sanitize_slots: Arc::new(tokio::sync::Semaphore::new(
            pacgate_api::SANITIZE_MAX_CONCURRENT,
        )),
    };

    let run_worker = state.run_worker();

    // Build and start the Axum server
    let app = build_router(state);
    // Port is env-overridable so a scratch instance can run beside a live stack.
    let addr = std::env::var("PACGATE_BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
    tracing::info!("Listening on http://{addr}");

    let listener = tokio::net::TcpListener::bind(addr).await?;
    let (shutdown_tx, worker_shutdown) = tokio::sync::watch::channel(false);
    let mut server_shutdown = shutdown_tx.subscribe();

    // Durable execution is process-owned: HTTP disconnect and PACGATE_AGUI_ENABLED
    // only affect transport. PACGATE_RUN_WORKER_POLL_MS controls idle polling
    // (default 250 ms); the worker itself executes one leased Pacgate run at a
    // time and heartbeats throughout model and tool waits. Retain and supervise
    // the handle so controlled shutdown can await lease cleanup.
    let mut worker_handle =
        tokio::spawn(async move { run_worker.run_until_shutdown(worker_shutdown).await });

    let server = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            loop {
                if *server_shutdown.borrow() {
                    break;
                }
                if server_shutdown.changed().await.is_err() {
                    break;
                }
            }
        })
        .into_future();
    tokio::pin!(server);

    let server_result = tokio::select! {
        result = &mut server => {
            let _ = shutdown_tx.send(true);
            worker_handle
                .await
                .map_err(|error| anyhow::anyhow!("run worker join failed: {error}"))??;
            result
        }
        signal = process_shutdown_signal() => {
            signal?;
            let _ = shutdown_tx.send(true);
            let result = server.await;
            worker_handle
                .await
                .map_err(|error| anyhow::anyhow!("run worker join failed: {error}"))??;
            result
        }
        result = &mut worker_handle => {
            let _ = shutdown_tx.send(true);
            let server_result = server.await;
            result
                .map_err(|error| anyhow::anyhow!("run worker join failed: {error}"))??;
            return Err(anyhow::anyhow!(
                "run worker stopped unexpectedly after server shutdown began: {server_result:?}"
            ));
        }
    };
    server_result?;

    Ok(())
}

async fn process_shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }

    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}
