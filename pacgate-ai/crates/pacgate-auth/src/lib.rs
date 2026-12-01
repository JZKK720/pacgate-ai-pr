//! pacgate-auth — Authentication and authorization for Pacgate-ai.
//!
//! JWT-based auth with per-tenant identity. Implements:
//! - Password hashing (argon2)
//! - JWT token creation and verification
//! - Per-tenant user management via Postgres
//! - Axum middleware for extracting Claims from requests

use chrono::{Duration, Utc};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use pacgate_core::{TenantId, UserId};
use sqlx::{PgPool, Row};
use tracing::instrument;
use uuid::Uuid;

pub mod error;
pub mod middleware;

pub use error::AuthError;
pub use middleware::auth_middleware;
pub use middleware::soul_resolver_middleware;

use pacgate_core::SoulPersona;

/// Resolve a SOUL persona from the `soul_id` field in `Claims`.
///
/// Returns `None` if:
/// - `Claims.soul_id` is `None` (no SOUL bound to this user)
/// - The `soul_id` is not a valid UUID
/// - No built-in SOUL persona matches the ID
///
/// This is called by `soul_resolver_middleware` after `auth_middleware`
/// has verified the JWT and injected `Claims` into request extensions.
pub fn resolve_soul(claims: &Claims) -> Option<SoulPersona> {
    let soul_id_str = claims.soul_id.as_ref()?;
    let uuid = Uuid::parse_str(soul_id_str).ok()?;
    let persona_id = pacgate_core::PersonaId(uuid);
    pacgate_persona::get_soul(&persona_id)
}

/// JWT claims extracted from a verified token.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Claims {
    /// User ID (UUID string)
    pub sub: String,
    /// Tenant ID (UUID string)
    pub tenant_id: String,
    /// User role within the tenant: admin | attorney | paralegal | partner
    pub role: String,
    /// Platform-level role: admin | user
    pub system_role: String,
    /// SOUL persona ID — which identity overlay to activate
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soul_id: Option<String>,
    /// Expiration time (Unix timestamp seconds)
    pub exp: usize,
}

impl Claims {
    /// Parse this principal's matter scope from a service token.
    ///
    /// Service tokens are not user principals and are not injected through this
    /// struct in the normal middleware path. This remains here for compatibility
    /// with callers that construct a user-shaped projection for legacy handlers.
    pub fn no_matter_scope() -> Option<Vec<String>> {
        None
    }
}

/// Authentication service — JWT creation/verification + user management.
#[derive(Clone)]
pub struct AuthService {
    jwt_secret: String,
    db: PgPool,
}

impl AuthService {
    pub fn new(jwt_secret: impl Into<String>, db: PgPool) -> Self {
        Self {
            jwt_secret: jwt_secret.into(),
            db,
        }
    }

    /// Verify a JWT token and return the claims.
    #[instrument(skip(self, token))]
    pub fn verify_token(&self, token: &str) -> Result<Claims, AuthError> {
        let key = DecodingKey::from_secret(self.jwt_secret.as_bytes());
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = true;

        let token_data = decode::<Claims>(token, &key, &validation)
            .map_err(|e| AuthError::InvalidToken(e.to_string()))?;

        Ok(token_data.claims)
    }

    /// Create a JWT token for a user. Token expires in 24 hours.
    #[instrument(skip(self), fields(user_id = %user_id.as_str(), tenant_id = %tenant_id.as_str()))]
    pub fn create_token(
        &self,
        user_id: &UserId,
        tenant_id: &TenantId,
        role: &str,
        system_role: &str,
        soul_id: Option<&str>,
    ) -> Result<String, AuthError> {
        let exp = (Utc::now() + Duration::hours(24)).timestamp() as usize;

        let claims = Claims {
            sub: user_id.as_str(),
            tenant_id: tenant_id.as_str(),
            role: role.to_string(),
            system_role: system_role.to_string(),
            soul_id: soul_id.map(|s| s.to_string()),
            exp,
        };

        let key = EncodingKey::from_secret(self.jwt_secret.as_bytes());
        let token = encode(&Header::new(Algorithm::HS256), &claims, &key)
            .map_err(|e| AuthError::InvalidToken(e.to_string()))?;

        Ok(token)
    }

    /// Authenticate a user with email + password, return JWT token.
    #[instrument(skip(self, password), fields(email = %email))]
    pub async fn login(
        &self,
        email: &str,
        password: &str,
    ) -> Result<(String, UserId, TenantId, String, Option<String>), AuthError> {
        let row = sqlx::query(
            "SELECT id, tenant_id, password_hash, role, system_role, soul_id FROM users WHERE email = $1",
        )
        .bind(email)
        .fetch_one(&self.db)
        .await
        .map_err(|_| AuthError::AuthenticationFailed("invalid email or password".into()))?;

        let user_id = UserId(row.get::<Uuid, _>("id"));
        let tenant_id = TenantId(row.get::<Uuid, _>("tenant_id"));
        let password_hash: Option<String> = row.get("password_hash");
        let role: String = row.get("role");
        let system_role: String = row.get("system_role");
        let soul_id: Option<String> = row.get("soul_id");

        // Verify password
        let stored_hash = password_hash
            .ok_or_else(|| AuthError::AuthenticationFailed("no password set".into()))?;

        Self::verify_password(password, &stored_hash)?;

        let token = self.create_token(
            &user_id,
            &tenant_id,
            &role,
            &system_role,
            soul_id.as_deref(),
        )?;
        Ok((token, user_id, tenant_id, role, soul_id))
    }

    /// Number of users in the database.
    ///
    /// Used by the registration gate: self-registration may only create the very
    /// FIRST account. That is what lets `install.ps1` bootstrap an admin on a fresh
    /// machine while keeping the route closed everywhere else — the same shape
    /// deer-flow's `/initialize` uses (`admin_count > 0`).
    #[instrument(skip(self))]
    pub async fn count_users(&self) -> Result<i64, AuthError> {
        let row = sqlx::query("SELECT count(*) AS n FROM users")
            .fetch_one(&self.db)
            .await
            .map_err(|e| AuthError::Database(e.to_string()))?;
        Ok(row.get::<i64, _>("n"))
    }

    /// Register a new user within a tenant.
    ///
    /// `system_role` is the PLATFORM-level role (`admin` | `user`), not the
    /// within-tenant `role`. It is a parameter because it was previously left to
    /// the column default, and the column default is `'user'` — which meant no
    /// route could create a platform admin AT ALL:
    ///
    ///   * `install.ps1` step 6a calls the register route to bootstrap "the
    ///     admin" and got an account whose `role` was hardcoded `'attorney'` and
    ///     whose `system_role` was `'user'`. The dev box shows exactly this:
    ///     every one of its four accounts has `system_role='user'`, including
    ///     the one the installer called admin.
    ///   * So the installer promised an administrator and produced an attorney,
    ///     and any authorization check keyed on `system_role == "admin"` (such as
    ///     the account-provisioning route) was unreachable by every principal
    ///     that could exist.
    ///
    /// Making it explicit means the bootstrap path and the admin-provisioning
    /// path can each set the value they actually intend, instead of both
    /// inheriting a default that grants nothing.
    #[instrument(skip(self, password), fields(email = %email, tenant_id = %tenant_id.as_str(), system_role = %system_role))]
    pub async fn register(
        &self,
        tenant_id: &TenantId,
        email: &str,
        password: &str,
        role: &str,
        system_role: &str,
        display_name: Option<&str>,
    ) -> Result<UserId, AuthError> {
        if email.trim().is_empty() || password.is_empty() {
            return Err(AuthError::Validation("email and password required".into()));
        }

        let password_hash = Self::hash_password(password)?;

        let row = sqlx::query(
            "INSERT INTO users (tenant_id, email, password_hash, role, system_role, display_name)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id",
        )
        .bind(tenant_id.0)
        .bind(email)
        .bind(&password_hash)
        .bind(role)
        .bind(system_role)
        .bind(display_name)
        .fetch_one(&self.db)
        .await
        .map_err(|e| AuthError::Database(e.to_string()))?;

        Ok(UserId(row.get::<Uuid, _>("id")))
    }

    /// Hash a password using argon2.
    fn hash_password(password: &str) -> Result<String, AuthError> {
        use argon2::{
            password_hash::{rand_core::OsRng, PasswordHasher, SaltString},
            Argon2,
        };

        let salt = SaltString::generate(&mut OsRng);
        let argon2 = Argon2::default();
        let hash = argon2
            .hash_password(password.as_bytes(), &salt)
            .map_err(|e| AuthError::PasswordHash(e.to_string()))?
            .to_string();

        Ok(hash)
    }

    /// Verify a password against a stored argon2 hash.
    fn verify_password(password: &str, stored_hash: &str) -> Result<(), AuthError> {
        use argon2::{
            password_hash::{PasswordHash, PasswordVerifier},
            Argon2,
        };

        let parsed =
            PasswordHash::new(stored_hash).map_err(|e| AuthError::PasswordHash(e.to_string()))?;

        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .map_err(|_| AuthError::AuthenticationFailed("invalid email or password".into()))
    }

    /// Extract the bearer token from an Authorization header.
    pub fn extract_bearer(auth_header: &str) -> Option<&str> {
        auth_header.strip_prefix("Bearer ")
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Scoped service tokens
// ─────────────────────────────────────────────────────────────────────────────
//
// WHY THESE EXIST (design note 2026-12-01, section 1).
//
// qm runs a team of workers. The obvious way to let them act is to give each one a
// pacgate-api password and have pacgate-mcp log in as them. That is wrong for three
// reasons: it puts N passwords in one env var, it makes every worker a FULL attorney
// principal with no scope, and there is no revocation short of a password change.
//
// The measured starting point is that the mechanism was inert in the safe
// direction - `x-qm-actor` is emitted by qm but UNSIGNED, and
// `PACGATE_MCP_ACTOR_CREDENTIALS` is unset, so `_actor_credential` resolves nobody
// and the MCP tool raises `ActorUnresolved` rather than falling back to the service
// account. Nothing is exploitable today only because qm and pacgate-mcp sit on
// separate docker networks.
//
// A service token is authority WITHOUT a password:
//   - `sub`   the human the work is attributed to (audit), not a login
//   - `scope` the matters this token may touch, as an explicit allow-list
//   - `exp`   short-lived, because a token that outlives its job is a liability
//
// It is deliberately NOT a `Claims`: it can never be accepted where a user token is
// expected, and it carries no `role`, so it cannot reach an admin route by accident.

/// What a service token is allowed to do.
#[derive(Clone, Debug)]
pub struct ServiceToken {
    /// The subject the work is attributed to. Audit only - it grants nothing.
    pub subject: String,
    /// The provisioned Pacgate user ID this token represents.
    pub user_id: Option<String>,
    /// Matters this token may touch. An explicit allow-list, never a wildcard.
    pub matter_ids: Vec<String>,
    /// Tenant the subject belongs to.
    pub tenant_id: String,
    /// Expiry, seconds since the epoch.
    pub exp: usize,
}

impl ServiceToken {
    /// Whether this token covers `matter_id`.
    ///
    /// Exact match only. There is no ``*`` and no prefix matching: a scope rule that
    /// can be over-matched is a scope rule that will be, and the failure is silent
    /// disclosure rather than an error.
    pub fn permits_matter(&self, matter_id: &str) -> bool {
        self.matter_ids.iter().any(|m| m == matter_id)
    }
}

/// Claims wire form for a service token, kept separate from `Claims` on purpose.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ServiceClaims {
    sub: String,
    tenant_id: String,
    /// "service" - distinct from the user roles, so a handler can tell them apart.
    token_kind: String,
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    matter_ids: Vec<String>,
    exp: usize,
}

/// Lifetime of a service token.
///
/// Hours, not days. A worker's job is a session; a token that outlives it is a
/// credential nobody is watching. `Claims` tokens are 24h because a human refreshes
/// by logging in - a service token has no such moment, so it must be reissued.
pub const SERVICE_TOKEN_TTL_HOURS: i64 = 8;

impl AuthService {
    /// Mint a service token scoped to `matter_ids`.
    ///
    /// Rejects an empty scope: a token that authorises nothing is a caller bug, and
    /// accepting it would hide the bug until the first refused request.
    pub fn create_service_token(
        &self,
        subject: &str,
        tenant_id: &TenantId,
        user_id: &UserId,
        matter_ids: &[String],
    ) -> Result<String, AuthError> {
        if subject.trim().is_empty() {
            return Err(AuthError::AuthenticationFailed(
                "a service token needs a subject, or its audit rows are anonymous".into(),
            ));
        }
        if matter_ids.is_empty() {
            return Err(AuthError::AuthenticationFailed(
                "a service token needs at least one matter in scope".into(),
            ));
        }

        let exp = (Utc::now() + Duration::hours(SERVICE_TOKEN_TTL_HOURS)).timestamp() as usize;
        let claims = ServiceClaims {
            sub: subject.to_string(),
            tenant_id: tenant_id.as_str(),
            token_kind: "service".to_string(),
            user_id: Some(user_id.as_str().to_string()),
            matter_ids: matter_ids.to_vec(),
            exp,
        };
        let key = EncodingKey::from_secret(self.jwt_secret.as_bytes());
        encode(&Header::new(Algorithm::HS256), &claims, &key)
            .map_err(|e| AuthError::InvalidToken(e.to_string()))
    }

    /// Verify a service token.
    ///
    /// Returns `Ok(None)` for a token that is valid but is a USER token, so a caller
    /// can distinguish "this is not a service token" from "this token is bad". That
    /// matters: the first is a refusal with a clear reason, the second is an attack.
    pub fn verify_service_token(&self, token: &str) -> Result<Option<ServiceToken>, AuthError> {
        let key = DecodingKey::from_secret(self.jwt_secret.as_bytes());
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = true;

        let claims = match decode::<ServiceClaims>(token, &key, &validation) {
            Ok(data) => data.claims,
            Err(e) => {
                // A user token has a different shape, so it fails to decode here.
                // That is not an error condition - it is "not a service token".
                if matches!(e.kind(), jsonwebtoken::errors::ErrorKind::Json(_)) {
                    return Ok(None);
                }
                return Err(AuthError::InvalidToken(e.to_string()));
            }
        };

        if claims.token_kind != "service" {
            return Ok(None);
        }

        Ok(Some(ServiceToken {
            subject: claims.sub,
            user_id: claims.user_id,
            matter_ids: claims.matter_ids,
            tenant_id: claims.tenant_id,
            exp: claims.exp,
        }))
    }
}

#[cfg(test)]
mod service_token_tests {
    //! Pins the properties that make a service token safe to hand to a qm worker.
    //!
    //! These are the assertions that would catch the privilege-escalation shape this
    //! mechanism exists to prevent, so each one names the failure it prevents rather
    //! than restating the implementation.

    use super::{AuthService, SERVICE_TOKEN_TTL_HOURS};
    use pacgate_core::TenantId;

    fn svc() -> AuthService {
        svc_with("test-secret-not-a-real-key")
    }

    /// A pool is required by the constructor but no test here touches the database.
    /// `connect_lazy` still needs a Tokio context to build, so the pool is created
    /// inside a short-lived runtime rather than requiring `#[tokio::test]` on tests
    /// that are purely synchronous JWT assertions.
    fn svc_with(secret: &str) -> AuthService {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _guard = rt.enter();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://x:x@127.0.0.1:1/x")
            .expect("lazy pool");
        AuthService::new(secret.to_string(), pool)
    }

    fn tenant() -> TenantId {
        TenantId(uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").expect("uuid"))
    }

    #[test]
    fn a_token_only_permits_the_matters_it_names() {
        // THE WHOLE POINT. A worker scoped to one matter must not reach another.
        let s = svc();
        let user_id = pacgate_core::UserId(
            uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").expect("uuid"),
        );
        let t = s
            .create_service_token("bridge@pacgate-law.com", &tenant(), &user_id, &["m-1".into()])
            .expect("mint");
        let got = s.verify_service_token(&t).expect("verify").expect("is a service token");
        assert!(got.permits_matter("m-1"));
        assert!(
            !got.permits_matter("m-2"),
            "a scope that leaks outside its list is silent disclosure, not an error"
        );
    }

    #[test]
    fn scope_matching_is_exact_and_has_no_wildcard() {
        // A prefix or glob rule is the classic way a scope quietly over-matches.
        let s = svc();
        let user_id = pacgate_core::UserId(
            uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").expect("uuid"),
        );
        let t = s
            .create_service_token("worker", &tenant(), &user_id, &["matter-1".into()])
            .expect("mint");
        let got = s.verify_service_token(&t).expect("verify").expect("service");
        assert!(!got.permits_matter("matter-1-extra"));
        assert!(!got.permits_matter("matter-"));
        assert!(!got.permits_matter(""));
        assert!(!got.permits_matter("*"));
    }

    #[test]
    fn an_empty_scope_is_refused_at_issue_time() {
        // Refusing here beats issuing a token that authorises nothing and failing at
        // the first request, where the cause is invisible.
        let s = svc();
        let user_id = pacgate_core::UserId(
            uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").expect("uuid"),
        );
        let err = s.create_service_token("worker", &tenant(), &user_id, &[]);
        assert!(err.is_err(), "a token with no matters must not be mintable");
    }

    #[test]
    fn a_token_without_a_subject_is_refused() {
        // Without a subject the audit row cannot name who acted, which defeats the
        // reason the token carries authority at all.
        let s = svc();
        let user_id = pacgate_core::UserId(
            uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").expect("uuid"),
        );
        assert!(s.create_service_token("", &tenant(), &user_id, &["m-1".into()]).is_err());
        assert!(s.create_service_token("   ", &tenant(), &user_id, &["m-1".into()]).is_err());
    }

    #[test]
    fn a_user_token_is_not_accepted_as_a_service_token() {
        // A 24h USER token must never be usable where a scoped service token is
        // required. This is the escalation the two claim shapes exist to separate.
        //
        // WHICH MECHANISM ACTUALLY REJECTS IT, verified by mutation 2026-12-01:
        // disabling the `token_kind != "service"` guard did NOT break this test, so
        // the guard is not what protects this path. A user token is rejected because
        // `ServiceClaims` has no `token_kind` field in it and therefore fails to
        // deserialize, which `verify_service_token` maps to `Ok(None)`. The explicit
        // guard is defence in depth for a token that DOES deserialize with a
        // different kind; this test pins the outcome, and the next test pins the
        // guard specifically so that one cannot rot unnoticed.
        let s = svc();
        let user_token = s
            .create_token(
                &pacgate_core::UserId(uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").expect("uuid")),
                &tenant(),
                "admin",
                "admin",
                None,
            )
            .expect("mint user token");

        let got = s.verify_service_token(&user_token);
        match got {
            Ok(None) => {}
            Ok(Some(_)) => panic!("a user token was accepted as a scoped service token"),
            // Decoding a differently-shaped payload is also acceptable, as long as it
            // does not yield a ServiceToken.
            Err(_) => {}
        }
    }

    #[test]
    fn a_correctly_shaped_token_with_the_wrong_kind_is_refused() {
        // THE GUARD ITSELF, not the deserialization accident above. A token that
        // carries sub + tenant_id + matter_ids + exp but says token_kind="user" must
        // still be refused: that is the shape an attacker who knows the wire format
        // would forge, and it is the reason the explicit kind check exists.
        let s = svc();
        let tenant = tenant();
        let exp = (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize;
        let claims = serde_json::json!({
            "sub": "attacker",
            "tenant_id": tenant.as_str(),
            "token_kind": "user",
            "matter_ids": ["any-matter"],
            "exp": exp,
        });
        let signed = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(b"test-secret-not-a-real-key"),
        )
        .expect("sign a hand-built token");

        match s.verify_service_token(&signed) {
            Ok(None) => {}
            Ok(Some(tok)) => panic!(
                "a token with token_kind='user' was accepted as a service token for {:?}",
                tok.matter_ids
            ),
            Err(_) => {}
        }
    }

    #[test]
    fn a_garbage_token_is_an_error_not_a_scope_of_nothing() {
        // A caller must be able to tell "bad token" from "not a service token"; the
        // first is a refusal with a reason, the second is a rejection.
        let s = svc();
        assert!(s.verify_service_token("not-a-jwt").is_err());
    }

    #[test]
    fn a_token_signed_with_another_key_is_rejected() {
        // Otherwise anyone could mint their own scope.
        let mine = svc();
        let theirs = svc_with("a-different-secret");
        let user_id = pacgate_core::UserId(
            uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").expect("uuid"),
        );
        let forged = theirs
            .create_service_token("attacker", &tenant(), &user_id, &["m-1".into()])
            .expect("mint with the other key");
        assert!(
            mine.verify_service_token(&forged).is_err(),
            "a token signed with a different secret must not verify"
        );
    }

    #[test]
    fn the_subject_and_actor_id_are_preserved_for_the_audit_row() {
        let s = svc();
        let user_id = pacgate_core::UserId(
            uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").expect("uuid"),
        );
        let t = s
            .create_service_token(
                "bridge@pacgate-law.com",
                &tenant(),
                &user_id,
                &["m-1".into()],
            )
            .expect("mint");
        let got = s.verify_service_token(&t).expect("verify").expect("service");
        assert_eq!(got.subject, "bridge@pacgate-law.com");
        assert_eq!(got.user_id, Some(user_id.as_str()));
        assert_eq!(got.tenant_id, tenant().as_str());
    }

    #[test]
    fn the_token_lifetime_is_hours_not_days() {
        // A service token has no human refresh moment, so an 8h default is the
        // deliberate choice; a 24h default would silently widen the exposure window
        // every time it is copied from the user-token code path.
        assert!(
            SERVICE_TOKEN_TTL_HOURS <= 12,
            "a service token should not outlive a working day, got {SERVICE_TOKEN_TTL_HOURS}h"
        );
    }
}

