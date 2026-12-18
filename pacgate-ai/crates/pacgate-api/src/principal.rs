//! Caller principals for routed handlers.
//!
//! The middleware verifies TWO token shapes and injects them separately:
//! `Claims` for a human, `ServiceToken` for a scoped worker. Until now every
//! handler asked only for `Claims`, so a syntactically valid service token
//! authenticated successfully and then failed as a missing extension - a 500
//! on a request that should have been a 403 or a success within its scope.
//!
//! Two extractors, because the two answer different questions:
//!
//!  * [`MatterPrincipal`] - work on a matter. A human may act on any matter in
//!    their tenant; a service token only on the matters it names.
//!  * [`HumanPrincipal`] - account and administration routes. A service token is
//!    REFUSED here. A worker credential must never be able to create users, mint
//!    other tokens, or read another person's profile.

use axum::{
    async_trait,
    extract::FromRequestParts,
    http::{request::Parts, StatusCode},
};
use pacgate_auth::{Claims, ServiceToken};
use pacgate_core::{MatterId, TenantId, UserId};

use crate::error::ApiError;

/// Who is acting, reduced to what every handler needs.
#[derive(Debug, Clone)]
pub enum Caller {
    /// A human JWT.
    User(Claims),
    /// A scoped, non-human token.
    Service(ServiceToken),
}

impl Caller {
    pub fn tenant(&self) -> Result<TenantId, ApiError> {
        let raw = match self {
            Caller::User(c) => &c.tenant_id,
            Caller::Service(s) => &s.tenant_id,
        };
        raw.parse()
            .map_err(|e| ApiError::bad_request(format!("invalid tenant_id in token: {e}")))
    }

    /// The user id documents and audit rows are attributed to.
    ///
    /// A human is their own `sub`. A service token carries the provisioned user
    /// it acts for, which is why the mint route refuses a token that names no
    /// real account.
    pub fn actor(&self) -> Result<UserId, ApiError> {
        let raw = match self {
            Caller::User(c) => c.sub.clone(),
            Caller::Service(s) => s.user_id.clone().ok_or_else(|| {
                ApiError::forbidden(
                    "this service token names no user account, so it cannot own \
                     or audit a document. Re-mint it with a user_id.",
                )
            })?,
        };
        raw.parse()
            .map_err(|e| ApiError::bad_request(format!("invalid user id in token: {e}")))
    }

    /// The caller's role, for the role-gated routes.
    ///
    /// A service token has NO role, and that is a refusal rather than a default:
    /// returning `""` would let it fall through to whatever an empty role means
    /// in a comparison, which is how a scope quietly becomes a grant.
    pub fn role(&self) -> Result<&str, ApiError> {
        match self {
            Caller::User(c) => Ok(c.role.as_str()),
            Caller::Service(_) => Err(ApiError::forbidden(
                "a scoped service token carries no role and cannot perform a \
                 role-gated action",
            )),
        }
    }

    /// Whether `matter_id` is visible to this caller in a listing.
    ///
    /// Same rule as `ensure_matter`, expressed as a predicate so a collection
    /// route can filter rather than refuse. A scoped service token sees only the
    /// matters its allow-list names; a human sees every matter in the tenant.
    pub fn permits_matter(&self, matter_id: &MatterId) -> bool {
        match self {
            Caller::User(_) => true,
            Caller::Service(s) => s.permits_matter(matter_id.as_str().as_str()),
        }
    }

    /// Refuse unless this caller may touch `matter_id`.
    ///
    /// The tenant match is checked by every caller already; this adds the scope
    /// that only a service token has.
    pub fn ensure_matter(&self, matter_id: &MatterId) -> Result<(), ApiError> {
        match self {
            Caller::User(_) => Ok(()),
            Caller::Service(s) if s.permits_matter(matter_id.as_str().as_str()) => Ok(()),
            Caller::Service(s) => Err(ApiError::forbidden(format!(
                "the caller {} is not authorized for matter {}",
                s.subject,
                matter_id.as_str()
            ))),
        }
    }
}

fn find_caller(parts: &Parts) -> Option<Caller> {
    if let Some(claims) = parts.extensions.get::<Claims>() {
        return Some(Caller::User(claims.clone()));
    }
    parts
        .extensions
        .get::<ServiceToken>()
        .cloned()
        .map(Caller::Service)
}

#[async_trait]
impl<S> FromRequestParts<S> for MatterPrincipal
where
    S: Send + Sync,
{
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        find_caller(parts).map(MatterPrincipal).ok_or(StatusCode::UNAUTHORIZED)
    }
}

#[async_trait]
impl<S> FromRequestParts<S> for HumanPrincipal
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        match find_caller(parts) {
            Some(Caller::User(claims)) => Ok(HumanPrincipal(claims)),
            Some(Caller::Service(service)) => Err(ApiError::forbidden(format!(
                "{} is a scoped service token; this route requires a signed-in \
                 user account",
                service.subject
            ))),
            None => Err(ApiError::unauthorized("no verified principal on the request")),
        }
    }
}

/// A principal that may act on matters.
#[derive(Debug, Clone)]
pub struct MatterPrincipal(pub Caller);

impl MatterPrincipal {
    pub fn tenant(&self) -> Result<TenantId, ApiError> {
        self.0.tenant()
    }

    pub fn actor(&self) -> Result<UserId, ApiError> {
        self.0.actor()
    }

    /// The role for a ROLE-GATED action. Refuses a service token.
    pub fn role(&self) -> Result<&str, ApiError> {
        self.0.role()
    }

    pub fn ensure_matter(&self, matter_id: &MatterId) -> Result<(), ApiError> {
        self.0.ensure_matter(matter_id)
    }

    /// Whether `matter_id` appears in a listing for this caller.
    pub fn permits_matter(&self, matter_id: &MatterId) -> bool {
        self.0.permits_matter(matter_id)
    }

    /// The role STRING for an audit row.
    ///
    /// Not an authorization decision - `role()` is the one that refuses. This
    /// exists so an audit row can honestly say a scoped worker acted instead of
    /// borrowing a human role it does not hold.
    pub fn audit_role(&self) -> &str {
        match &self.0 {
            Caller::User(c) => c.role.as_str(),
            Caller::Service(_) => "service",
        }
    }



    /// The PLATFORM role, for the admin-only routes. `None` for a service token,
    /// which deliberately has no platform role to compare.
    pub fn system_role(&self) -> Option<&str> {
        match &self.0 {
            Caller::User(c) => Some(c.system_role.as_str()),
            Caller::Service(_) => None,
        }
    }
}

/// A principal that must be a human account.
#[derive(Debug, Clone)]
pub struct HumanPrincipal(pub Claims);

impl HumanPrincipal {
    pub fn claims(&self) -> &Claims {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(matters: &[&str]) -> Caller {
        Caller::Service(ServiceToken {
            subject: "worker@pacgate".to_string(),
            user_id: Some("550e8400-e29b-41d4-a716-446655440009".to_string()),
            tenant_id: "550e8400-e29b-41d4-a716-446655440001".to_string(),
            matter_ids: matters.iter().map(|m| m.to_string()).collect(),
            exp: 0,
        })
    }

    fn human() -> Caller {
        Caller::User(Claims {
            sub: "550e8400-e29b-41d4-a716-446655440010".to_string(),
            tenant_id: "550e8400-e29b-41d4-a716-446655440001".to_string(),
            role: "attorney".to_string(),
            system_role: "user".to_string(),
            soul_id: None,
            exp: 0,
        })
    }

    fn matter() -> MatterId {
        "550e8400-e29b-41d4-a716-446655440020".parse().expect("uuid")
    }

    #[test]
    fn a_service_token_is_refused_outside_its_matter_scope() {
        let in_scope = service(&[&matter().as_str()]);
        assert!(in_scope.ensure_matter(&matter()).is_ok());

        let elsewhere = service(&["550e8400-e29b-41d4-a716-446655440099"]);
        assert!(
            elsewhere.ensure_matter(&matter()).is_err(),
            "a scoped token must not reach a matter it does not name"
        );
    }

    #[test]
    fn a_human_may_act_on_any_matter_but_a_service_token_may_not() {
        // The distinction the whole module exists for: scope applies to the
        // non-human credential only, and the human path does not silently widen
        // because a service token omitted its list.
        let empty_scope = service(&[]);
        assert!(empty_scope.ensure_matter(&matter()).is_err());
        assert!(human().ensure_matter(&matter()).is_ok());
    }

    #[test]
    fn a_service_token_lists_only_the_matters_in_its_scope() {
        let in_scope = service(&[&matter().as_str()]);
        assert!(in_scope.permits_matter(&matter()));

        let elsewhere = service(&["550e8400-e29b-41d4-a716-446655440099"]);
        assert!(!elsewhere.permits_matter(&matter()));
        assert!(!service(&[]).permits_matter(&matter()));

        assert!(human().permits_matter(&matter()));
    }

    /// `list_matters` returned the tenant's whole matter list to a scoped
    /// service token, while every by-id route refused the out-of-scope ones.
    /// The deer-flow agent read that list as "available", chose one, and got a
    /// 403 it could not explain. The listing must be filtered by the scope too.
    #[test]
    fn list_matters_filters_through_the_token_scope() {
        let source = include_str!("matters.rs");
        let start = source
            .find("pub async fn list_matters")
            .expect("list_matters must exist");
        let rest = &source[start..];
        let end = rest.find("pub async fn get_matter").unwrap_or(rest.len());
        assert!(
            rest[..end].contains("permits_matter"),
            "list_matters must filter the tenant list through the caller's matter scope"
        );
    }

    #[test]
    fn a_service_token_has_no_role_and_cannot_inherit_one() {
        // Returning "" here would let a role comparison fall through to whatever
        // an empty string means, which is how a scope becomes a grant.
        assert!(service(&["m"]).role().is_err());
        assert_eq!(human().role().expect("humans have a role"), "attorney");
    }

    /// THE REGRESSION THIS MODULE EXISTS FOR, as a coverage gate.
    ///
    /// The first version of this change converted the handlers to the new
    /// principal and stopped there: reads went through `ensure_matter`, but
    /// uploads, chat, workflows, sanitize jobs and every matter route still
    /// resolved the matter directly. A scoped worker could therefore reach ANY
    /// matter of its tenant - the token's allow-list was never consulted.
    ///
    /// This is a source-level check because the omission is precisely a missing
    /// call, and a missing call cannot fail a behavioural test that never
    /// exercises that route with a service token. Every module that accepts a
    /// matter id must consult the scope.
    /// A scoped worker must not be able to mint its own scope.
    ///
    /// The token authority is a fixed allow-list of EXISTING matters. If it
    /// could create one, it could widen its own reach and then act in it, which
    /// turns a bounded credential into an unbounded one in two calls.
    #[test]
    fn a_scoped_worker_cannot_create_a_matter() {
        let source = include_str!("matters.rs");
        let start = source.find("pub async fn create_matter").expect("create_matter");
        let rest = &source[start..];
        let end = rest.find("pub async fn list_matters").unwrap_or(rest.len());
        let body = &rest[..end];

        assert!(
            body.contains("system_role().is_none()"),
            "create_matter must refuse a principal with no human system role"
        );
        assert!(
            body.contains("ApiError::forbidden"),
            "creating a matter with a service token is a refusal, not a silent allow"
        );
    }

    #[test]
    fn every_matter_scoped_module_consults_the_scope() {
        for (name, source) in [
            ("documents.rs", include_str!("documents.rs")),
            ("matters.rs", include_str!("matters.rs")),
            ("sanitize.rs", include_str!("sanitize.rs")),
            ("search.rs", include_str!("search.rs")),
            ("chat.rs", include_str!("chat.rs")),
            ("workflows.rs", include_str!("workflows.rs")),
            ("workspace.rs", include_str!("workspace.rs")),
            ("agui.rs", include_str!("agui.rs")),
        ] {
            assert!(
                source.contains("ensure_matter"),
                "{name} accepts a matter id but never consults the token scope"
            );
        }
    }
    #[test]
    fn a_service_token_without_a_user_cannot_own_a_document() {        let anonymous = Caller::Service(ServiceToken {
            user_id: None,
            ..match service(&["m"]) {
                Caller::Service(s) => s,
                Caller::User(_) => unreachable!("fixture is a service token"),
            }
        });
        assert!(
            anonymous.actor().is_err(),
            "documents.owner_id is a foreign key; an anonymous actor has no row"
        );
        assert!(service(&["m"]).actor().is_ok());
    }
}
