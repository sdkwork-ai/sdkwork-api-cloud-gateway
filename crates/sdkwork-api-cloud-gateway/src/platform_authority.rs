//! One platform-authority definition for every gateway-owned console surface.
//!
//! The platform gateway owns a small number of `/backend/v3/api/system/*`
//! settings endpoints (the admin-managed CORS policy is the first). Each one is
//! keyed by a *platform storage scope* (`cors.dynamic.tenantId`, shipped as `0`)
//! while the console session that manages it authenticates under the platform
//! tenant, so comparing caller and storage tenants answers `40301` for every
//! legitimate operator. This module owns the replacement predicate so the
//! surfaces cannot drift apart again.
//!
//! A caller is an effective platform administrator when **any** of the
//! following holds, and the checks run cheapest-first:
//!
//! 1. **The deployment's own principal** — the caller authenticated under the
//!    configured storage tenant (`cors.dynamic.tenantId`). On the platform
//!    deployment that is the tenant every packaged console signs in to, and it
//!    also covers the bootstrap Access-Token whose subject is the IAM system
//!    principal (`user_id = "system"`), which never owns a membership row.
//! 2. **Owner of the caller's tenant** — `iam_organization_membership` carries
//!    `membership_kind = 'owner'` for `(tenant_id, user_id)`. The installation's
//!    bootstrap administrator is an owner of the platform tenant, so this is the
//!    branch that admits the human operator who signed in to the console.
//! 3. **Platform administration in the caller's organization scope** — an
//!    active `admin`/`owner` membership of the organization the verified token
//!    selected (the tenant-level sentinel `0` included), narrowed to a
//!    configured super-administrator account when one is configured.
//! 4. **Bootstrap operator grant** — `iam:platform:admin` resolved from the
//!    caller's role bindings by IAM's own resolver.
//!
//! Every branch binds only verified claim columns: the tenant, user and
//! organization all come from the resolved [`WebRequestPrincipal`], never from a
//! request header or body. A missing principal is never an administrator, and a
//! database failure is reported to the caller so the surface fails closed rather
//! than open.
//!
//! [`WebRequestPrincipal`]: sdkwork_web_core::WebRequestPrincipal

use sdkwork_api_cloud_gateway_config::GatewayRuntimeConfig;
use sdkwork_web_core::WebRequestContext;
use sqlx::PgPool;
use std::future::Future;

use crate::cors_dynamic::CorsPolicyScope;

/// Permission code that grants platform administration
/// (`IAM_SPEC.md` §6 bootstrap operator).
pub const PLATFORM_ADMIN_PERMISSION: &str = "iam:platform:admin";

/// Membership kinds that mean "administrator" in `iam_organization_membership`.
const ADMIN_MEMBERSHIP_KINDS: &[&str] = &["admin", "owner"];

/// Decides whether the authenticated caller may manage platform-wide settings.
///
/// Implementations MUST resolve authority from stored IAM facts bound to the
/// verified principal. They MUST NOT widen the result from request-supplied
/// tenant, organization or role claims.
pub trait PlatformAuthority: Send + Sync {
    /// Returns `true` when `ctx` resolves to an effective platform
    /// administrator, `false` when it does not, and an error when the
    /// administrator directory cannot be consulted.
    ///
    /// The return type is a boxed future (not `async fn`) so the composition
    /// root can hold the authority behind `Arc<dyn PlatformAuthority>`: the
    /// surface is mounted once and the decision source stays replaceable.
    fn is_platform_admin<'a>(
        &'a self,
        ctx: &'a WebRequestContext,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>>;
}

/// Authority over one platform deployment.
pub struct IamPlatformAuthority {
    pool: PgPool,
    /// Stored release scope of the platform settings rows
    /// (`cors.dynamic.tenantId`); a caller authenticated under that tenant is
    /// the deployment's own principal.
    storage_scope: CorsPolicyScope,
    /// Optional deployment-configured super administrator. When set, the
    /// organization-scope branch additionally requires this account, matching
    /// the bootstrap operator contract.
    super_admin_username: Option<String>,
}

impl IamPlatformAuthority {
    /// Builds the authority over the process-shared pool.
    #[must_use]
    pub fn new(pool: PgPool, config: &GatewayRuntimeConfig) -> Self {
        Self {
            pool,
            storage_scope: CorsPolicyScope::from_config(config),
            super_admin_username: super_admin_username_from_env(),
        }
    }

    /// Narrows the organization-scope branch to one configured account.
    #[must_use]
    pub fn with_super_admin_username(mut self, username: Option<String>) -> Self {
        self.super_admin_username = normalize_username(username);
        self
    }
}

impl PlatformAuthority for IamPlatformAuthority {
    fn is_platform_admin<'a>(
        &'a self,
        ctx: &'a WebRequestContext,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>> {
        Box::pin(self.resolve(ctx))
    }
}

impl IamPlatformAuthority {
    async fn resolve(&self, ctx: &WebRequestContext) -> Result<bool, String> {
        let Some(principal) = ctx.principal() else {
            return Ok(false);
        };
        let tenant_id = principal.tenant_id().trim();
        let user_id = principal.user_id().trim();
        if tenant_id.is_empty() || user_id.is_empty() {
            return Ok(false);
        }
        // Branch 1 keeps the deployment's own credentials working: a packaged
        // console's bootstrap Access-Token authenticates as the IAM system
        // principal, which owns no membership row, and the configured storage
        // tenant is the same trusted value the policy row is keyed by.
        if tenant_id == self.storage_scope.tenant_id {
            return Ok(true);
        }
        if tenant_owner(&self.pool, tenant_id, user_id).await? {
            return Ok(true);
        }
        let organization_scope = principal.organization_scope();
        if organization_scope_administrator(
            &self.pool,
            tenant_id,
            user_id,
            organization_scope.as_str(),
            self.super_admin_username.as_deref(),
        )
        .await?
        {
            return Ok(true);
        }
        caller_has_platform_admin_permission(&self.pool, tenant_id, user_id).await
    }
}

/// Branch 2: the caller owns the tenant it authenticated under.
async fn tenant_owner(pool: &PgPool, tenant_id: &str, user_id: &str) -> Result<bool, String> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(1) FROM iam_organization_membership \
          WHERE CAST(tenant_id AS TEXT) = $1 \
            AND CAST(user_id AS TEXT) = $2 \
            AND status = 'active' \
            AND LOWER(COALESCE(membership_kind, '')) = 'owner'",
    )
    .bind(tenant_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(|error| format!("resolve tenant owner membership failed: {error}"))?;
    Ok(count > 0)
}

/// Branch 3: platform administration inside the verified organization scope.
async fn organization_scope_administrator(
    pool: &PgPool,
    tenant_id: &str,
    user_id: &str,
    organization_scope: &str,
    super_admin_username: Option<&str>,
) -> Result<bool, String> {
    let kinds: Vec<&str> = ADMIN_MEMBERSHIP_KINDS.to_vec();
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(1) FROM iam_organization_membership m \
           JOIN iam_user u ON CAST(u.id AS TEXT) = CAST(m.user_id AS TEXT) \
                           AND CAST(u.tenant_id AS TEXT) = CAST(m.tenant_id AS TEXT) \
          WHERE CAST(m.tenant_id AS TEXT) = $1 \
            AND CAST(m.organization_id AS TEXT) = $2 \
            AND CAST(m.user_id AS TEXT) = $3 \
            AND m.status = 'active' \
            AND u.status = 'active' \
            AND COALESCE(u.is_deleted, 0) = 0 \
            AND LOWER(COALESCE(m.membership_kind, '')) = ANY($4) \
            AND ($5::TEXT IS NULL OR LOWER(COALESCE(u.username, '')) = LOWER($5))",
    )
    .bind(tenant_id)
    .bind(organization_scope)
    .bind(user_id)
    .bind(&kinds)
    .bind(super_admin_username)
    .fetch_one(pool)
    .await
    .map_err(|error| format!("resolve platform administrator membership failed: {error}"))?;
    Ok(count > 0)
}

/// Branch 4: the bootstrap operator permission grant.
///
/// Resolution is delegated to IAM's own permission resolver so this module
/// never re-implements role expansion, exclusions or scope inheritance.
async fn caller_has_platform_admin_permission(
    pool: &PgPool,
    tenant_id: &str,
    user_id: &str,
) -> Result<bool, String> {
    sdkwork_iam_bootstrap::user_has_permission_code(
        pool,
        tenant_id,
        user_id,
        PLATFORM_ADMIN_PERMISSION,
    )
    .await
    .map_err(|error| format!("resolve platform administrator permission failed: {error}"))
}

/// Reads the deployment-configured super administrator account.
fn super_admin_username_from_env() -> Option<String> {
    const NAMES: &[&str] = &[
        "SDKWORK_WEB_FRAMEWORK_JWT_BOOTSTRAP_ADMIN_USERNAME",
        "SDKWORK_IAM_SUPER_ADMIN_USERNAME",
    ];
    NAMES
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .and_then(|value| normalize_username(Some(value)))
}

fn normalize_username(username: Option<String>) -> Option<String> {
    username
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdkwork_web_core::{
        ServerRequestId, WebApiSurface, WebAppContext, WebAuthContext, WebAuthLevel, WebAuthMode,
        WebDeploymentMode, WebEnvironment, WebLoginScope, WebRequestPrincipal, WebScopeContext,
        WebSubjectContext, WebSubjectType, WebTenancyContext, WebTransportFacts,
    };

    fn principal(tenant_id: &str, organization_scope: &str, user_id: &str) -> WebRequestPrincipal {
        WebRequestPrincipal {
            verification: None,
            tenancy: WebTenancyContext {
                tenant_id: tenant_id.to_owned(),
                organization_id: Some(organization_scope.to_owned()),
                login_scope: WebLoginScope::Tenant,
            },
            app: WebAppContext {
                app_id: "sdkwork-cloudrouter".to_owned(),
                environment: WebEnvironment::Prod,
                deployment_mode: WebDeploymentMode::Local,
                workspace_id: None,
                composition_id: None,
                ownership_scope: None,
            },
            subject: WebSubjectContext {
                user_id: user_id.to_owned(),
                session_id: None,
                subject_type: WebSubjectType::User,
                display_name: None,
            },
            auth: WebAuthContext {
                auth_level: WebAuthLevel::System,
                api_key_id: None,
            },
            scopes: WebScopeContext {
                data_scope: Vec::new(),
                permission_scope: Vec::new(),
                role_codes: Vec::new(),
            },
        }
    }

    fn context(principal: Option<WebRequestPrincipal>) -> WebRequestContext {
        WebRequestContext {
            request_id: ServerRequestId("test-request".to_owned()),
            api_surface: WebApiSurface::BackendApi,
            auth_mode: WebAuthMode::DualToken,
            transport: WebTransportFacts {
                path: "/backend/v3/api/system/site/settings".to_owned(),
                method: "GET".to_owned(),
                auth_token_present: true,
                access_token_present: true,
                api_key_present: false,
                ingress_token_present: false,
                oauth_bearer_present: false,
                agent_token_present: false,
            },
            principal,
            locale: None,
            client_kind: None,
            operation: None,
            trace_id: None,
            idempotency_key: None,
        }
    }

    /// Source-controlled deployment profile with the shipped platform storage
    /// scope, so the fixture exercises the same value the gateway boots with.
    fn deployment_config() -> GatewayRuntimeConfig {
        GatewayRuntimeConfig::default()
    }

    #[test]
    fn platform_admin_permission_code_matches_the_platform_authority_contract() {
        assert_eq!("iam:platform:admin", PLATFORM_ADMIN_PERMISSION);
    }

    #[test]
    fn administrator_membership_kinds_cover_admin_and_owner() {
        assert_eq!(vec!["admin", "owner"], ADMIN_MEMBERSHIP_KINDS.to_vec());
    }

    #[test]
    fn organization_scope_comes_from_the_verified_principal() {
        // The organization branch must bind the token-resolved scope, so a
        // tenant-level session (scope sentinel `0`) is distinguishable from an
        // organization session.
        let tenant_level = principal("100001", "0", "1");
        assert_eq!("0", tenant_level.organization_scope());
        let organization = principal("100001", "200001", "1");
        assert_eq!("200001", organization.organization_scope());
    }

    #[test]
    fn configured_super_admin_username_is_trimmed_and_blank_is_ignored() {
        assert_eq!(
            Some("root".to_owned()),
            normalize_username(Some("  root  ".to_owned()))
        );
        assert_eq!(None, normalize_username(Some("   ".to_owned())));
        assert_eq!(None, normalize_username(None));
    }

    #[tokio::test]
    async fn an_unauthenticated_request_is_rejected_before_any_lookup() {
        // The IAM-backed authority must refuse a context without a principal
        // without connecting to the database: the branch runs before the first
        // query, so a lazily connected pool is enough to prove no lookup ran.
        let authority = IamPlatformAuthority::new(
            PgPool::connect_lazy("postgresql://unused@127.0.0.1:1/unused").expect("lazy pool"),
            &deployment_config(),
        );
        assert!(
            !authority
                .resolve(&context(None))
                .await
                .expect("no principal is not an error"),
            "an unauthenticated request must never be an administrator"
        );
    }

    #[tokio::test]
    async fn a_principal_is_checked_against_stored_authority() {
        let authority = RecordingAuthority::new(Ok(false));
        let decision = PlatformAuthority::is_platform_admin(
            &authority,
            &context(Some(principal("100001", "0", "1"))),
        )
        .await
        .expect("decision");
        assert!(!decision);
        assert_eq!(
            vec![("100001".to_owned(), "0".to_owned(), "1".to_owned())],
            authority.seen.lock().expect("seen lock").clone()
        );
    }

    /// Stub authority that records the principal it was asked about.
    struct RecordingAuthority {
        outcome: Result<bool, String>,
        seen: std::sync::Mutex<Vec<(String, String, String)>>,
    }

    impl RecordingAuthority {
        fn new(outcome: Result<bool, String>) -> Self {
            Self {
                outcome,
                seen: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl PlatformAuthority for RecordingAuthority {
        fn is_platform_admin<'a>(
            &'a self,
            ctx: &'a WebRequestContext,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>> {
            let seen = ctx.principal().map(|principal| {
                (
                    principal.tenant_id().to_owned(),
                    principal.organization_scope(),
                    principal.user_id().to_owned(),
                )
            });
            Box::pin(async move {
                if let Some(entry) = seen {
                    self.seen.lock().expect("seen lock").push(entry);
                }
                self.outcome.clone()
            })
        }
    }
}
