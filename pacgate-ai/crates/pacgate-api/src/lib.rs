//! pacgate-api — Axum HTTP server with SSE streaming, REST endpoints, and middleware.

mod agui;
mod auth;
mod chat;
mod documents;
mod egress;
mod error;
mod extract;
mod matters;
mod memory_scope;
mod principal;
pub mod run_events;
pub mod run_store;
pub mod run_types;
pub mod run_worker;
mod runs;
mod sanitize;
mod search;
mod skills;
mod state;
mod text_extract;
mod workflows;
mod workspace;

pub use egress::{admit, assert_readable, BodySource, ReadAdmission, ReadContext, ReadPurpose};
pub use error::ApiError;
pub use memory_scope::{check_memory_scope, MemoryScopeViolation, MEMORY_MAX_BYTES};
pub use run_events::RunEventSink;
pub use run_store::{RunStore, RunStoreError};
pub use run_types::{
    transition_run_status, AgentEngine, CancelRun, CancelRunResponse, ContinueRun,
    ContinueRunInput, CreateRun, CreateRunArtifact, CreateRunInput, CreateRunResponse,
    EngineEventBatch, EngineEventInput, EngineRunRegistration, EngineRunResponse, EngineStateInput,
    EngineStateResponse, RunActor, RunEventDraft, RunEventRedaction,
    RunEventSource, RunRecord, RunScope, RunStatus, RunTransitionError, StoredRunEvent,
    EngineStateProjection,
};
pub use run_worker::{
    PacgateRunInput, RunExecutionOutcome, RunStoreCancellation, RunWorker, RunWorkerExecutor,
    DEFAULT_RUN_WORKER_LEASE_TTL, DEFAULT_RUN_WORKER_POLL_MS,
};
pub use state::{AppConfig, AppState, SANITIZE_MAX_CONCURRENT};
// Re-exported rather than left module-private so the extractor's public surface is
// reachable from outside the crate. `mod text_extract;` is private like its
// neighbours, and an unused private module would warn as dead code until Task 4
// wires it into `extract.rs`; a facade re-export is the honest fix rather than an
// `#[allow(dead_code)]` that would hide real dead code later.
pub use text_extract::{extract_text_native, TextExtraction};

use axum::{
    extract::DefaultBodyLimit,
    middleware,
    routing::{delete, get, patch, post, put},
    Router,
};
use tower::ServiceBuilder;
use tower_http::{
    cors::{Any, CorsLayer},
    trace::TraceLayer,
};

/// Build the main Axum router with all API routes.
pub fn build_router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_headers(Any)
        .allow_methods(Any);

    // Protected routes — require JWT auth + SOUL resolver
    let protected = Router::new()
        // Chat / agent
        .route("/api/chat", post(chat::chat_handler))
        .route("/api/chat/stream", post(chat::chat_stream_handler))
        .route("/api/agui/run", post(agui::run))
        // Durable run lifecycle remains separate from PACGATE_AGUI_ENABLED.
        .route("/api/runs", post(runs::create_run))
        .route("/api/runs/engine", post(runs::register_engine_run))
        .route(
            "/api/runs/by-engine/:engine/:engine_run_id",
            get(runs::get_engine_run),
        )
        .route("/api/runs/:id", get(runs::get_run))
        .route("/api/runs/:id/events", get(runs::list_run_events))
        .route(
            "/api/runs/:id/engine-events",
            post(runs::append_engine_events),
        )
        .route(
            "/api/runs/:id/engine-state",
            post(runs::update_engine_state),
        )
        .route(
            "/api/runs/:id/engine-cancel-ack",
            post(runs::acknowledge_engine_cancel),
        )
        .route("/api/runs/:id/cancel", post(runs::cancel_run))
        .route("/api/runs/:id/continue", post(runs::continue_run))
        .route(
            "/api/runs/:id/actions/open-url",
            post(runs::open_url_action),
        )
        .route(
            "/api/runs/:id/actions/openui",
            post(runs::open_ui_action),
        )
        // Documents
        .route("/api/documents", post(documents::upload_document))
        .route("/api/documents/:id", get(documents::get_document))
        .route("/api/documents/:id", delete(documents::delete_document))
        .route("/api/documents/:id/versions", get(documents::list_versions))
        .route(
            "/api/documents/:id/download",
            get(documents::download_document),
        )
        .route("/api/documents/:id/edit", put(documents::edit_document))
        // Render a redline between two documents as a tracked-change .docx.
        //
        // Added 2026-11-30 so the review loop can CLOSE. `redline_compare` in
        // pacgate-mcp produces text, because pacgate-api never releases the
        // original package of a sanitized document - the egress gate refuses it by
        // design and no route sets the `never` decision that would. Rather than
        // weaken that gate, this builds the redline HERE, from the redacted text
        // both documents are already permitted to expose.
        //
        // The result is a plain document carrying `w:ins`/`w:del`, NOT a copy of
        // the original: whatever is in it was already safe to read. Accepting every
        // revision yields the revised text; rejecting every revision yields the
        // base text. Each document is admitted through `egress::assert_readable`
        // before it is read, so this route cannot become a second exit.
        .route(
            "/api/documents/:id/redline/:other_id",
            get(documents::redline_documents),
        )
        // Resolve a redline's tracked changes and return the resulting TEXT.
        //
        // Added 2026-11-30 because the render route alone could not close the
        // review loop: `GET /download` serves the redacted TEXT for a docx-format
        // document (the 2026-11-03 P0 fix), so `pacgate_redline_accept` received
        // markdown and Docxodus reported "File contains corrupted data". Resolving
        // server-side answers the question the caller actually has - "what does it
        // say if I accept / reject?" - and stays text, so it cannot become a binary
        // exit.
        .route(
            "/api/documents/:id/redline/:other_id/resolve/:mode",
            post(documents::resolve_redline_documents),
        )
        .route(
            "/api/documents/lineage",
            post(documents::link_document_lineage),
        )
        .route(
            "/api/documents/:id/extract",
            post(documents::extract_document_handler),
        )
        .route(
            "/api/documents/:id/sanitize",
            post(sanitize::sanitize_document_handler),
        )
        .route(
            "/api/documents/:id/restore",
            post(sanitize::restore_document_handler),
        )
        // The human half of the T4 contract: release a document that policy
        // refused to auto-pass. Admin/partner only, and never for a Block.
        .route(
            "/api/documents/:id/approve",
            post(sanitize::approve_document_handler),
        )
        .route(
            "/api/documents/:id/sanitize-status",
            get(sanitize::sanitize_status_handler),
        )
        // Residue rescan: re-examine the TEXT THAT IS STORED rather than trusting
        // a ledger verdict from before the verifier was made independent
        // (2026-11-02). Read-only; rules only; reports the surviving value.
        .route(
            "/api/documents/:id/sanitize-rescan",
            post(sanitize::rescan_residue_handler),
        )
        // Un-publish a document that was labelled 'sanitized' while still holding
        // an identifier, so a re-run actually replaces its chunks. Admin/partner
        // only: it makes client text un-retrievable for the duration.
        .route(
            "/api/documents/:id/sanitize-reset",
            patch(sanitize::reset_sanitized_handler),
        )
        .route("/api/documents/:id/accept", post(documents::accept_changes))
        // Matters
        .route("/api/matters", post(matters::create_matter))
        .route("/api/matters", get(matters::list_matters))
        .route("/api/matters/:id", get(matters::get_matter))
        .route("/api/matters/:id", delete(matters::delete_matter))
        // Set or clear a matter's cross-machine identity. Added 2026-10-19:
        // external_key was write-once (creation only), so matters created before
        // the column existed could never be repaired and cross-machine import
        // had to match on a non-unique name. Admin-only; 409 on a duplicate key.
        .route("/api/matters/:id", patch(matters::patch_matter))
        .route("/api/matters/:id/memory", get(matters::get_matter_memory))
        .route("/api/matters/:id/memory", post(matters::save_matter_memory))
        .route(
            "/api/matters/:id/documents",
            get(matters::list_matter_documents),
        )
        // Matter workspace — one aggregated view of a matter's documents,
        // extraction records, and RAG/sanitizer chunk status (design-gap fix
        // 2026-10-05; see workspace.rs for why this exists).
        .route(
            "/api/matters/:id/workspace",
            get(workspace::get_matter_workspace),
        )
        // Workflows
        .route("/api/workflows", get(workflows::list_workflows))
        .route(
            "/api/workflows/categories",
            get(workflows::list_workflow_categories),
        )
        .route("/api/workflows/:id", get(workflows::get_workflow))
        .route(
            "/api/workflows/:id/execute",
            post(workflows::execute_workflow),
        )
        // Tabular review
        .route("/api/tabular", post(documents::start_tabular_review))
        .route("/api/tabular/:id", get(documents::get_tabular_results))
        // Legal search — query external databases via SearchRouter
        // Bundled default legal skills (plan 043): read-only seed catalog.
        // Protected like every other route, so only authenticated callers see it.
        .route("/api/skills", get(skills::list_skills))
        .route("/api/skills/:name", get(skills::get_skill))
        .route("/api/search", get(search::search))
        .route("/api/search/connectors", get(search::list_connectors))
        .route("/api/search/health", get(search::search_health))
        .route("/api/search/registry", get(search::list_registry))
        // Knowledge base search — query internal RAG store with T1-T4 data level filtering
        .route("/api/kb/search", get(search::kb_search))
        // DD agent configs — 9 Chinese-law due diligence agent personas
        .route("/api/dd-configs", get(search::list_dd_configs))
        // Auth-protected user info
        .route("/api/auth/me", get(auth::me))
        // Auth-protected account provisioning. This is the counterpart the
        // register route's 403 message promises ("An administrator must create
        // further accounts") - without it, first-user-only would have removed the
        // ONLY way to create an account and broken the documented qm bridge
        // install step. Requires a verified admin JWT: unlike /api/auth/register
        // it sits on the protected router, below the auth middleware.
        .route("/api/auth/users", post(auth::create_user))
        // Mint a SCOPED, short-lived token for a non-human caller (a qm worker).
        //
        // ON THE PROTECTED ROUTER, beside /api/auth/users, and that placement is the
        // whole security property. Measured the hard way on 0.3.2: registered on the
        // PUBLIC router instead, this handler received no `Extension<Claims>` and
        // axum answered `Missing request extension: Extension of type Claims` as a
        // HTTP 500 - not a 401. A 500 for an unauthenticated request is a defect in
        // its own right (it leaks that a route exists and skips the middleware that
        // was supposed to guard it), and every other guarded route returns 401.
        .route("/api/auth/service-tokens", post(auth::create_service_token))
        // Apply auth middleware (verifies JWT, injects Claims)
        // then SOUL resolver (resolves soul_id → SoulPersona, injects into extensions)
        .layer(middleware::from_fn_with_state(
            (*state.auth).clone(),
            pacgate_auth::auth_middleware,
        ))
        .layer(middleware::from_fn(pacgate_auth::soul_resolver_middleware))
        // Transport-level body cap. Axum's silent default is 2 MB, which
        // aborts oversized multipart uploads with a broken pipe BEFORE the
        // in-handler check (max_upload_mb, 50 MB) ever runs - the handler
        // never sees the request. Raise the transport cap above the
        // handler's own limit so the deliberate 50 MB check governs.
        // 64 MB = 50 MB file + multipart overhead headroom.
        .layer(DefaultBodyLimit::max(
            ((state.config.max_upload_mb + 14) * 1024 * 1024) as usize,
        ));

    Router::new()
        // Health (no auth)
        .route("/health", get(|| async { "ok" }))
        // Version (no auth) — what release is actually running.
        //
        // Deliberately NOT the image tag, the compose pin, or a build arg: all
        // of those are things that were DEPLOYED, and the whole point of a
        // staleness marker is to catch the case where the deployed artifact and
        // the running process disagree. CARGO_PKG_VERSION is compiled into the
        // binary, so it can only be right about the process that is serving.
        //
        // Reported by the binary rather than by nginx so it cannot drift from
        // the runtime. nginx proxies this at the public /version route.
        //
        // The revision comes from an optional build arg (see the Dockerfile);
        // when it is absent this is "unknown" rather than a wrong value.
        //
        // This route lives on the PUBLIC router (below), which carries no auth
        // middleware, so it is reachable without a token. Verified against the
        // published 0.1.13 image: GET /build-info returns 200. See
        // scripts/test-version-marker-against-image.ps1.
        .route(
            "/build-info",
            get(|| async {
                axum::Json(serde_json::json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "revision": option_env!("PAC_SOURCE_REVISION").unwrap_or("unknown"),
                }))
            }),
        )
        // Auth endpoints (no auth required for login/register)
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/register", post(auth::register))
        // Merge protected routes
        .merge(protected)
        .layer(
            ServiceBuilder::new()
                .layer(TraceLayer::new_for_http())
                .layer(cors),
        )
        .with_state(state)
        .layer(middleware::from_fn(runs::no_store_run_responses))
}

#[cfg(test)]
mod router_placement_tests {
    //! A route on the PUBLIC router never receives `Extension<Claims>`, so any
    //! handler that asks for it fails at the axum extractor with
    //! `Missing request extension ... Claims`, which surfaces as **HTTP 500** - not
    //! 401. Measured on 0.3.2: `/api/auth/service-tokens` was registered on the
    //! public router and answered 500 for an unauthenticated POST while every other
    //! guarded route answered 401.
    //!
    //! That failure mode is invisible to a compile check and to the unit tests of the
    //! handler itself, so it is pinned here by reading the assembled router source.
    //! A source assertion is crude, but it is the only way to catch "the handler is
    //! correct and the route is in the wrong layer".

    const SRC: &str = include_str!("lib.rs");

    /// The `build_router` function body ONLY.
    ///
    /// Scoped to the function on purpose: the first version of these tests counted
    /// occurrences in the whole file and matched its own string literals, reporting
    /// 4 registrations of a route that appears once. A gate that counts its own
    /// text is a gate that measures nothing.
    fn router_fn() -> &'static str {
        let start = SRC.find("pub fn build_router").expect("build_router");
        let rest = &SRC[start..];
        let end = rest.find("#[cfg(test)]").unwrap_or(rest.len());
        &rest[..end]
    }

    /// The PROTECTED router's own body: from `let protected = Router::new()` to the
    /// layer that installs the auth middleware. Everything registered here gets
    /// `Extension<Claims>`; anything outside it does not.
    fn protected_router_routes() -> &'static str {
        let router = router_fn();
        let start = router
            .find("let protected = Router::new()")
            .expect("protected router");
        let rest = &router[start..];
        let end = rest
            .find("pacgate_auth::auth_middleware")
            .expect("auth middleware must be installed on the protected router");
        &rest[..end]
    }

    #[test]
    fn the_service_token_route_is_registered_once_on_the_protected_router() {
        let router = router_fn();
        let occurrences = router.matches("\"/api/auth/service-tokens\"").count();
        assert_eq!(
            occurrences, 1,
            "the route must be registered exactly once, found {occurrences}"
        );
        assert!(
            protected_router_routes().contains("/api/auth/service-tokens"),
            "a Claims-taking handler on the public router answers 500, not 401; \
             the route belongs beside /api/auth/users on the protected router"
        );
    }

    #[test]
    fn the_document_lineage_route_is_registered_once_on_the_protected_router() {
        let router = router_fn();
        assert_eq!(
            router.matches("\"/api/documents/lineage\"").count(),
            1,
            "document lineage must be registered exactly once"
        );
        assert!(
            protected_router_routes().contains("/api/documents/lineage"),
            "document lineage writes must stay behind auth"
        );
    }

    #[test]
    fn the_skills_catalog_routes_are_registered_once_on_the_protected_router() {
        let router = router_fn();
        assert_eq!(
            router.matches("\"/api/skills\"").count(),
            1,
            "the bundled skills catalog must be registered exactly once"
        );
        assert_eq!(
            router.matches("\"/api/skills/:name\"").count(),
            1,
            "the single-skill read route must be registered exactly once"
        );
        assert!(
            protected_router_routes().contains("/api/skills"),
            "the skills catalog must stay behind auth — it names the deployment's legal skills"
        );
    }

    #[test]
    fn login_and_register_stay_public() {
        // The counterpart mistake: moving these onto the protected router would make
        // logging in require being logged in. Asserted so a future sweep that
        // "protects everything" fails here rather than at the client.
        let router = router_fn();
        assert!(router.contains("\"/api/auth/login\""));
        assert!(router.contains("\"/api/auth/register\""));
        assert!(
            !protected_router_routes().contains("/api/auth/login"),
            "login must stay on the public router, or it needs a token to obtain one"
        );
    }

    #[test]
    fn every_route_taking_claims_is_after_the_middleware() {
        // Any handler that names `Claims` must live inside the protected body, or the
        // extractor fails and axum answers 500.
        let protected = protected_router_routes();
        for handler in [
            "auth::me",
            "auth::create_user",
            "auth::create_service_token",
        ] {
            assert!(
                protected.contains(handler),
                "{handler} takes Claims and must be routed on the protected layer"
            );
        }
    }
}
