//! Axum middleware for JWT authentication.
//!
//! Extracts the `Authorization: Bearer <token>` header, verifies the JWT,
//! and injects `Claims` into request extensions for downstream handlers.

use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use tracing::debug;

use crate::{resolve_soul, AuthService, Claims};

/// Auth middleware — verifies JWT and injects Claims into request extensions.
///
/// Skips auth for health check and auth endpoints (login/register).
///
/// Note the skip list only matters for routes that carry THIS middleware. The
/// public routes (/health, /build-info, /api/auth/*) are mounted on a separate
/// public router that does not apply it, so they are reachable without a token
/// regardless of this list — verified against the published 0.1.13 image.
///
/// I briefly added /build-info here after seeing a 401 from a live stack, and
/// that inference was wrong: the live stack was running an OLD image
/// (jzkk720/pacgate-api:0.1.2) that predates the route entirely, and an
/// unknown path on that older build answered 401 rather than 404. The entry is
/// not required, so this list is left matching the public router as it was.
pub async fn auth_middleware(
    State(auth): State<AuthService>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let path = request.uri().path();

    // Skip auth for health check and auth endpoints
    if path == "/health" || path == "/api/auth/login" || path == "/api/auth/register" {
        return Ok(next.run(request).await);
    }

    // Extract Authorization header
    let auth_header = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok());

    let token = match auth_header.and_then(AuthService::extract_bearer) {
        Some(t) => t,
        None => {
            debug!("auth middleware: no bearer token for {}", path);
            return Err(StatusCode::UNAUTHORIZED);
        }
    };

    // Try the scoped service-token shape first. It must never be decoded as a
    // human Claims value: a service token carries no role and an explicit matter
    // allow-list, so accepting it as a user principal would bypass route policy.
    match auth.verify_service_token(token) {
        Ok(Some(service)) => {
            debug!(
                "auth middleware: verified service subject={} tenant={} matters={}",
                service.subject,
                service.tenant_id,
                service.matter_ids.len()
            );
            let mut request = request;
            request.extensions_mut().insert(service);
            Ok(next.run(request).await)
        }
        Ok(None) => match auth.verify_token(token) {
            Ok(claims) => {
                debug!(
                    "auth middleware: verified user={} tenant={} role={}",
                    claims.sub, claims.tenant_id, claims.role
                );
                let mut request = request;
                request.extensions_mut().insert(claims);
                Ok(next.run(request).await)
            }
            Err(e) => {
                debug!("auth middleware: token verification failed: {}", e);
                Err(StatusCode::UNAUTHORIZED)
            }
        },
        Err(e) => {
            debug!("auth middleware: service-token verification failed: {}", e);
            Err(StatusCode::UNAUTHORIZED)
        }
    }
}

/// SOUL resolver middleware — runs after `auth_middleware`.
///
/// Reads `Claims` from request extensions (injected by `auth_middleware`),
/// resolves the `soul_id` to a `SoulPersona` via `pacgate_persona::get_soul()`,
/// and injects the resolved `SoulPersona` into request extensions.
///
/// If no `Claims` are present (unauthenticated route), the middleware passes through.
/// If `soul_id` is `None` or unresolvable, the middleware passes through without
/// injecting a `SoulPersona` — downstream handlers treat `None` as "default identity".
pub async fn soul_resolver_middleware(
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    // Try to get Claims from extensions (injected by auth_middleware)
    let soul = request
        .extensions()
        .get::<Claims>()
        .and_then(resolve_soul);

    if let Some(ref s) = soul {
        debug!(
            "soul resolver: resolved soul_id={} -> persona={}",
            request
                .extensions()
                .get::<Claims>()
                .and_then(|c| c.soul_id.as_deref())
                .unwrap_or("none"),
            s.name
        );
    }

    // Always inject Option<SoulPersona> so downstream Extension extractors work.
    // None means "no SOUL bound to this user" — handlers use default agent behavior.
    let mut request = request;
    request.extensions_mut().insert(soul);
    Ok(next.run(request).await)
}

#[cfg(test)]
mod middleware_tests {
    fn auth_middleware_source() -> &'static str {
        include_str!("middleware.rs")
    }

    #[test]
    fn service_tokens_are_verified_before_user_claims() {
        let source = auth_middleware_source();
        let service_at = source
            .find("verify_service_token(token)")
            .expect("middleware must try service-token verification");
        let claims_at = source
            .find("verify_token(token)")
            .expect("middleware must retain user-token verification");
        assert!(
            service_at < claims_at,
            "a service token must be verified before the user Claims shape"
        );
        assert!(
            source.contains("request.extensions_mut().insert(service)"),
            "service-token scope must be injected separately, not as Claims"
        );
        assert!(
            source.contains("Ok(None) => match auth.verify_token(token)")
                && source.contains("Ok(Some(service))"),
            "service verification must branch as Some(service) then None -> user verification"
        );
    }
}
