//! Console-facing CORS settings API for the platform edge.
//!
//! `GET`/`PATCH /backend/v3/api/system/cors/settings` lets an operator manage
//! the platform's browser origin allowlist from `/admin/settings` instead of
//! editing configuration or redeploying. The row it writes is the same
//! `framework_cors_policy` row the edge's periodic scan reads
//! ([`crate::cors_dynamic`]), so a save is visible within one refresh interval
//! on every process and node of the deployment.
//!
//! Authorization matches the other `/backend/v3/api/system/*/settings`
//! endpoints: the composed pipeline authenticates the console's dual token and
//! resolves the tenant, and this module accepts the configured platform storage
//! scope or an *effective* platform administrator resolved from IAM. The
//! caller's tenant is not the storage scope: a platform administrator signs in
//! under the platform tenant while the row is keyed by
//! `cors.dynamic.tenantId`, so comparing the two rejected every legitimate
//! administrator with `40301`.
//!
//! "Effective administrator" is the union of four authorities owned by
//! [`crate::platform_authority`]: the deployment's own storage tenant, the
//! caller's tenant owner role, an admin/owner membership of the token's
//! organization scope, or the `iam:platform:admin` bootstrap operator grant.
//! Each one alone admitted a different legitimate operator, which is why the
//! surface answered `40301` whenever the single authority the old comparison
//! consulted did not match — an expired bootstrap Access-Token drops the
//! organization scope to the tenant level, so the organization match misses even
//! though the deployment owner is signed in.
//!
//! Entries accept exact `http(s)` origins and host wildcards:
//!
//! - `https://mall.sdkwork.com` — one exact origin;
//! - `https://*.sdkwork.com` — one sub-domain label;
//! - `https://**.sdkwork.com` — one or more labels (second, third, fourth and
//!   deeper levels), evaluated by `sdkwork_web_core::cors_wildcard`.

use axum::{
    extract::State,
    http::{HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use sdkwork_api_cloud_gateway_config::GatewayRuntimeConfig;
use sdkwork_utils_rust::SdkWorkApiResponse;
use sdkwork_web_contract::{HttpMethod, HttpRoute};
use sdkwork_web_core::{problem_response, WebFrameworkError, WebRequestContext};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;

use crate::cors_dynamic::{self, CorsPolicyScope};
use crate::platform_authority::{IamPlatformAuthority, PlatformAuthority};

/// Collection path of the platform CORS settings document.
pub(crate) const CORS_SETTINGS_PATH: &str = "/backend/v3/api/system/cors/settings";

/// Maximum number of allowlist entries an operator can declare. Guards the
/// database row and the per-request matcher against accidental floods.
const MAX_ALLOWED_ORIGINS: usize = 512;
const MAX_ORIGIN_LENGTH: usize = 2048;

/// Route manifest of the platform CORS settings surface.
pub(crate) const CORS_SETTINGS_ROUTES: &[HttpRoute] = &[
    HttpRoute::dual_token(
        HttpMethod::Get,
        CORS_SETTINGS_PATH,
        "system",
        "system.cors.settings.retrieve",
    ),
    HttpRoute::dual_token(
        HttpMethod::Patch,
        CORS_SETTINGS_PATH,
        "system",
        "system.cors.settings.update",
    ),
];

#[derive(Clone)]
struct CorsAdminState {
    pool: PgPool,
    scope: CorsPolicyScope,
    authority: Arc<dyn PlatformAuthority>,
}

/// Builds the platform CORS settings router.
///
/// Authorization resolves the *effective* platform administrator over the same
/// pool ([`IamPlatformAuthority`]); there is no second administrator definition
/// for this surface.
pub(crate) fn cors_admin_router(pool: PgPool, config: &GatewayRuntimeConfig) -> Router {
    let authority: Arc<dyn PlatformAuthority> =
        Arc::new(IamPlatformAuthority::new(pool.clone(), config));
    cors_admin_router_with_authority(pool, config, authority)
}

/// Builds the platform CORS settings router with an explicit authority.
///
/// The default authority is [`IamPlatformAuthority`] over the same pool; tests
/// inject a stub so every authorization branch is exercised without a database.
pub(crate) fn cors_admin_router_with_authority(
    pool: PgPool,
    config: &GatewayRuntimeConfig,
    authority: Arc<dyn PlatformAuthority>,
) -> Router {
    let state = CorsAdminState {
        pool,
        scope: CorsPolicyScope::from_config(config),
        authority,
    };
    Router::new()
        .route(
            CORS_SETTINGS_PATH,
            get(fetch_cors_settings).patch(update_cors_settings),
        )
        .with_state(state)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CorsSettingsItem {
    allow_all_origins: bool,
    allowed_origins: Vec<String>,
    allow_credentials: bool,
    /// API_SPEC §13: int64 wire values are decimal strings.
    #[serde(with = "sdkwork_utils_rust::serde_int64")]
    version: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateCorsSettingsRequest {
    #[serde(default)]
    allow_all_origins: bool,
    #[serde(default)]
    allowed_origins: Vec<String>,
    #[serde(default = "default_true")]
    allow_credentials: bool,
}

fn default_true() -> bool {
    true
}

async fn fetch_cors_settings(
    ctx: WebRequestContext,
    State(state): State<CorsAdminState>,
) -> Response {
    if let Err(response) = authorize(&ctx, &state).await {
        return response;
    }
    match cors_dynamic::load_row(&state.pool, &state.scope).await {
        Ok(Some(row)) => success_response(
            &ctx,
            json!({
                "item": CorsSettingsItem {
                    allow_all_origins: row.allow_all_origins != 0,
                    allowed_origins: cors_dynamic::decode_allowed_origins(
                        row.allowed_origins.as_str(),
                    ),
                    allow_credentials: row.allow_credentials != 0,
                    version: i64::from(row.version),
                }
            }),
        ),
        Ok(None) => success_response(
            &ctx,
            json!({
                "item": CorsSettingsItem {
                    allow_all_origins: false,
                    allowed_origins: Vec::new(),
                    allow_credentials: true,
                    version: 0,
                }
            }),
        ),
        Err(error) => {
            tracing::error!(
                target: "sdkwork.api.cloud_gateway",
                %error,
                "platform CORS settings read failed"
            );
            problem_for(
                &ctx,
                WebFrameworkError::dependency_unavailable(
                    "the CORS policy store is temporarily unavailable",
                ),
            )
        }
    }
}

async fn update_cors_settings(
    ctx: WebRequestContext,
    State(state): State<CorsAdminState>,
    Json(body): Json<UpdateCorsSettingsRequest>,
) -> Response {
    if let Err(response) = authorize(&ctx, &state).await {
        return response;
    }
    let fields = match normalize_settings(body, state.scope.production_like) {
        Ok(fields) => fields,
        Err(message) => return problem_for(&ctx, WebFrameworkError::bad_request(message)),
    };
    match cors_dynamic::upsert_row(
        &state.pool,
        &state.scope,
        fields.allow_all_origins,
        fields.allowed_origins.as_slice(),
        fields.allow_credentials,
    )
    .await
    {
        Ok(row) => success_response(
            &ctx,
            json!({
                "item": CorsSettingsItem {
                    allow_all_origins: row.allow_all_origins != 0,
                    allowed_origins: cors_dynamic::decode_allowed_origins(
                        row.allowed_origins.as_str(),
                    ),
                    allow_credentials: row.allow_credentials != 0,
                    version: i64::from(row.version),
                }
            }),
        ),
        Err(error) => {
            tracing::error!(
                target: "sdkwork.api.cloud_gateway",
                %error,
                "platform CORS settings write failed"
            );
            problem_for(
                &ctx,
                WebFrameworkError::dependency_unavailable(
                    "the CORS policy store is temporarily unavailable",
                ),
            )
        }
    }
}

/// Authorizes the platform CORS settings surface.
///
/// The row is a platform-scoped singleton, but the console session that edits
/// it resolves to the signed-in administrator's tenant, which is not
/// necessarily the configured storage scope (`cors.dynamic.tenantId` ships as
/// the platform default, and a deployment may legitimately run the console
/// under another platform tenant). Comparing the two strings rejected every
/// legitimate administrator with `40301` while admitting nobody else, so the
/// gate now accepts the configured scope **or** an active platform
/// administrator/owner membership resolved from IAM.
// The error arm is a fully rendered ProblemDetail response, matching every
// other handler in this crate; boxing it would only add indirection on the
// failure path.
#[allow(clippy::result_large_err)]
async fn authorize(ctx: &WebRequestContext, state: &CorsAdminState) -> Result<(), Response> {
    let tenant = match ctx.require_tenant_id() {
        Ok(tenant) => tenant,
        Err(error) => return Err(problem_for(ctx, error)),
    };
    if tenant == state.scope.tenant_id {
        return Ok(());
    }
    let is_platform_admin = match state.authority.is_platform_admin(ctx).await {
        Ok(is_admin) => is_admin,
        Err(error) => {
            tracing::error!(
                target: "sdkwork.api.cloud_gateway",
                %error,
                "platform CORS settings authorization lookup failed"
            );
            return Err(problem_for(
                ctx,
                WebFrameworkError::dependency_unavailable(
                    "the platform administrator directory is temporarily unavailable",
                ),
            ));
        }
    };
    if caller_may_manage_platform_policy(tenant, state.scope.tenant_id.as_str(), is_platform_admin)
    {
        return Ok(());
    }
    Err(problem_for(
        ctx,
        WebFrameworkError::forbidden("the platform CORS policy requires a platform administrator"),
    ))
}

/// Pure decision used by [`authorize`]: the configured storage scope is always
/// admitted; every other caller needs an active administrator membership.
fn caller_may_manage_platform_policy(
    caller_tenant: &str,
    scope_tenant: &str,
    is_platform_admin: bool,
) -> bool {
    caller_tenant == scope_tenant || is_platform_admin
}

#[derive(Debug)]
struct NormalizedSettings {
    allow_all_origins: bool,
    allowed_origins: Vec<String>,
    allow_credentials: bool,
}

fn normalize_settings(
    body: UpdateCorsSettingsRequest,
    production_like: bool,
) -> Result<NormalizedSettings, String> {
    if body.allow_all_origins && production_like {
        return Err(
            "allowAllOrigins is not permitted in a production-like environment; declare exact origins or host wildcards such as https://**.sdkwork.com"
                .to_owned(),
        );
    }
    if body.allowed_origins.len() > MAX_ALLOWED_ORIGINS {
        return Err(format!(
            "allowedOrigins must contain at most {MAX_ALLOWED_ORIGINS} entries"
        ));
    }
    let mut normalized: Vec<String> = Vec::with_capacity(body.allowed_origins.len());
    for origin in body.allowed_origins {
        let origin = normalize_origin(origin.as_str())?;
        if !normalized.iter().any(|known| known == &origin) {
            normalized.push(origin);
        }
    }
    if !body.allow_all_origins && normalized.is_empty() {
        return Err(
            "allowedOrigins must contain at least one exact origin or host wildcard; this settings row only extends the static CORS floor"
                .to_owned(),
        );
    }
    Ok(NormalizedSettings {
        allow_all_origins: body.allow_all_origins,
        allowed_origins: normalized,
        allow_credentials: body.allow_credentials,
    })
}

fn normalize_origin(origin: &str) -> Result<String, String> {
    if origin.is_empty() || origin.trim() != origin {
        return Err("an allowed origin must be non-empty and trimmed".to_owned());
    }
    if origin.len() > MAX_ORIGIN_LENGTH {
        return Err(format!(
            "allowed origin `{origin}` exceeds {MAX_ORIGIN_LENGTH} characters"
        ));
    }
    if sdkwork_web_core::cors_wildcard::is_host_wildcard_origin_pattern(origin) {
        return Ok(origin.to_owned());
    }
    if origin.contains('*') {
        return Err(format!(
            "allowed origin `{origin}` is not a supported host wildcard; use https://*.example.com or https://**.example.com"
        ));
    }
    let Some(authority) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return Err(format!(
            "allowed origin `{origin}` must use the http or https scheme"
        ));
    };
    if authority.is_empty()
        || authority.contains(['/', '?', '#', '@'])
        || authority.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "allowed origin `{origin}` must be an exact origin without credentials, path, query or fragment"
        ));
    }
    Ok(origin.to_owned())
}

fn success_response(ctx: &WebRequestContext, data: serde_json::Value) -> Response {
    let trace_id = ctx.resolved_trace_id();
    let envelope = SdkWorkApiResponse::success(data, trace_id.clone());
    let mut response = (StatusCode::OK, Json(envelope)).into_response();
    if let Ok(value) = HeaderValue::from_str(trace_id.as_str()) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-sdkwork-trace-id"), value);
    }
    response
}

fn problem_for(ctx: &WebRequestContext, error: WebFrameworkError) -> Response {
    problem_response(&error, ctx.problem_correlation())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(origins: &[&str], allow_all: bool) -> UpdateCorsSettingsRequest {
        UpdateCorsSettingsRequest {
            allow_all_origins: allow_all,
            allowed_origins: origins.iter().map(|value| (*value).to_owned()).collect(),
            allow_credentials: true,
        }
    }

    #[test]
    fn accepts_exact_origins_and_host_wildcards_at_every_depth() {
        let normalized = normalize_settings(
            body(
                &[
                    "https://platform.birdcoder.com",
                    "https://*.sdkwork.com",
                    "https://**.birdcoder.com",
                ],
                false,
            ),
            true,
        )
        .expect("valid settings");
        assert_eq!(3, normalized.allowed_origins.len());
        assert!(normalized.allow_credentials);
    }

    #[test]
    fn rejects_unsafe_origins() {
        for origin in [
            "*",
            "https://*",
            "https://**.com",
            "https://evil.example.com/path",
            "https://user@evil.example.com",
            "javascript:alert(1)",
            "https://mall .sdkwork.com",
        ] {
            let error = normalize_settings(body(&[origin], false), false)
                .expect_err("origin must be rejected");
            assert!(
                error.contains(origin) || error.contains("allowedOrigins"),
                "unexpected message `{error}` for `{origin}`"
            );
        }
    }

    #[test]
    fn rejects_allow_all_origins_in_production_like_environments() {
        let error = normalize_settings(body(&["https://mall.sdkwork.com"], true), true)
            .expect_err("production must not allow all origins");
        assert!(error.contains("allowAllOrigins"));
        normalize_settings(body(&["https://mall.sdkwork.com"], true), false)
            .expect("development may allow all origins");
    }

    #[test]
    fn requires_at_least_one_origin_when_allow_all_is_off() {
        let error = normalize_settings(body(&[], false), true).expect_err("empty allowlist");
        assert!(error.contains("allowedOrigins"));
    }

    #[test]
    fn deduplicates_entries_in_order() {
        let normalized = normalize_settings(
            body(
                &[
                    "https://mall.sdkwork.com",
                    "https://mall.sdkwork.com",
                    "https://**.sdkwork.com",
                ],
                false,
            ),
            true,
        )
        .expect("valid settings");
        assert_eq!(
            vec![
                "https://mall.sdkwork.com".to_owned(),
                "https://**.sdkwork.com".to_owned()
            ],
            normalized.allowed_origins
        );
    }

    #[test]
    fn platform_policy_authorization_admits_the_scope_or_a_platform_admin() {
        // The configured storage scope is always admitted.
        assert!(caller_may_manage_platform_policy("0", "0", false));
        // A platform administrator signing in under the platform tenant is
        // admitted even though the row is keyed by another storage scope.
        assert!(caller_may_manage_platform_policy("100001", "0", true));
        // Anyone else is rejected: no tenant-string widening.
        assert!(!caller_may_manage_platform_policy("100001", "0", false));
        assert!(!caller_may_manage_platform_policy(
            "100002", "100001", false
        ));
    }

    /// The deployment owner signed in under the platform tenant (`100001`)
    /// while the policy row is keyed by `0`: the exact combination that answered
    /// `40301`. The decision must come from the authority, never from comparing
    /// the two tenant strings.
    #[test]
    fn platform_owner_under_the_platform_tenant_is_admitted_through_the_authority() {
        assert!(caller_may_manage_platform_policy("100001", "0", true));
    }

    /// A signed-in non-administrator keeps getting `40301`: the authority is
    /// consulted, and a negative answer is authoritative.
    #[test]
    fn a_signed_in_non_administrator_is_still_rejected() {
        assert!(!caller_may_manage_platform_policy("100001", "0", false));
    }

    /// The CORS surface is a dual-token route: the composed pipeline resolves the
    /// console session, so the handler never sees an unauthenticated request and
    /// the authority is the only authorization decision left.
    #[test]
    fn cors_settings_routes_require_the_console_dual_token() {
        for route in CORS_SETTINGS_ROUTES {
            assert_eq!(
                sdkwork_web_contract::RouteAuth::DualToken,
                route.auth,
                "{} must stay a dual-token console route",
                route.operation_id
            );
        }
    }
}
