//! In-process Axum requests through the real WebFramework builder and HTTP
//! middleware. The signed pair is verified by the fixture resolver; Deploy's
//! status provider is simulated.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{
    DeployApplication, HttpMethod, HttpRoute, HttpRouteManifest, JwtVerifier, RouteAuth,
    WebFrameworkError, WebRequestPrincipal,
};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const TENANT: &str = "100001";
const APP: &str = "4150";
const ISSUER: &str = "fixture-issuer";
const SECRET: &str = "local-gateway-gate-fixture-secret";

struct Owner(Mutex<Result<Option<&'static str>, String>>);
#[async_trait]
impl DeployAppSource for Owner {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self.snapshot(TENANT, APP).await?.application)
    }
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        let status = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        Ok(AdmissionSnapshot {
            revision: status.map_or(0, |_| 1),
            uuid: status.map(|_| "fixture-uuid".into()),
            application: status.map(|status| DeployApplication {
                id: APP.into(),
                tenant_id: TENANT.into(),
                app_status: status.into(),
            }),
        })
    }
}
fn claims(kind: &str, app: &str) -> serde_json::Value {
    serde_json::json!({
        "token_type": kind, "token_version": 1, "tenant_id": TENANT,
        "user_id": "42", "session_id": "sid", "app_id": app, "aud": app,
        "login_scope": "TENANT", "organization_id": "0", "iss": ISSUER,
        "exp": 4102444800_u64,
    })
}
fn signed_pair(secret: &str, app: &str) -> (String, String) {
    (
        sdkwork_web_core::encode_hs256_test_jwt_with_kid(
            secret,
            "fixture-key",
            claims("auth", app),
        ),
        sdkwork_web_core::encode_hs256_test_jwt_with_kid(
            secret,
            "fixture-key",
            claims("access", app),
        ),
    )
}
fn owner(status: Option<&'static str>) -> Arc<Owner> {
    Arc::new(Owner(Mutex::new(status.map_or(Ok(None), |s| Ok(Some(s))))))
}

#[derive(Clone)]
struct TestResolver;
#[async_trait]
impl sdkwork_web_core::WebRequestContextResolver for TestResolver {
    fn uses_verified_signatures(&self) -> bool {
        true
    }
    fn resolver_production_profile(&self) -> sdkwork_web_core::ResolverProductionProfile {
        sdkwork_web_core::ResolverProductionProfile::TenantBoundSaaS
    }
    fn jwt_production_claim_policy(&self) -> Option<sdkwork_web_core::JwtProductionClaimPolicy> {
        Some(sdkwork_web_core::JwtProductionClaimPolicy::saas_production(
            vec![ISSUER.into()],
            vec![APP.into()],
        ))
    }
    async fn resolve_api_key(&self, raw: &str) -> Result<WebRequestPrincipal, WebFrameworkError> {
        if raw != "sk-fixture" {
            return Err(WebFrameworkError::invalid_credentials(
                "fixture api key rejected",
            ));
        }
        Ok(WebRequestPrincipal::builder()
            .tenant_id(TENANT)
            .organization_id(Some("0".into()))
            .login_scope(sdkwork_web_core::WebLoginScope::Tenant)
            .user_id("system")
            .app_id(APP)
            .environment(sdkwork_web_core::WebEnvironment::Prod)
            .deployment_mode(sdkwork_web_core::WebDeploymentMode::Saas)
            .auth_level(sdkwork_web_core::WebAuthLevel::ApiKey)
            .subject_type(sdkwork_web_core::WebSubjectType::ApiKey)
            .build())
    }
    async fn resolve_oauth_bearer(
        &self,
        raw: &str,
    ) -> Result<WebRequestPrincipal, WebFrameworkError> {
        if raw != "oauth-fixture" {
            return Err(WebFrameworkError::invalid_credentials(
                "fixture oauth bearer rejected",
            ));
        }
        Ok(WebRequestPrincipal::builder()
            .tenant_id(TENANT)
            .organization_id(Some("0".into()))
            .login_scope(sdkwork_web_core::WebLoginScope::Tenant)
            .user_id("system")
            .app_id(APP)
            .environment(sdkwork_web_core::WebEnvironment::Prod)
            .deployment_mode(sdkwork_web_core::WebDeploymentMode::Saas)
            .auth_level(sdkwork_web_core::WebAuthLevel::ApiKey)
            .subject_type(sdkwork_web_core::WebSubjectType::ApiKey)
            .build())
    }
    async fn resolve_access_token(
        &self,
        raw: &str,
    ) -> Result<WebRequestPrincipal, WebFrameworkError> {
        let verifier = sdkwork_web_core::HmacSha256JwtVerifier::new(SECRET);
        let claims = verifier.verify_and_decode_claims(raw)?;
        if claims.get("token_type").map(String::as_str) != Some("access")
            || claims.get("token_version").map(String::as_str) != Some("1")
            || claims.get("tenant_id").map(String::as_str) != Some(TENANT)
            || claims.get("app_id").map(String::as_str) != Some(APP)
            || claims.get("aud").map(String::as_str) != Some(APP)
            || claims.get("session_id").map(String::as_str) != Some("sid")
        {
            return Err(WebFrameworkError::invalid_credentials(
                "fixture access token rejected",
            ));
        }
        let public_application =
            claims.get("token_class").map(String::as_str) == Some("application");
        Ok(WebRequestPrincipal::builder()
            .tenant_id(TENANT)
            .organization_id(Some("0".into()))
            .login_scope(sdkwork_web_core::WebLoginScope::Tenant)
            .user_id(if public_application { "system" } else { "42" })
            .session_id(Some("sid".into()))
            .app_id(APP)
            .environment(sdkwork_web_core::WebEnvironment::Prod)
            .deployment_mode(sdkwork_web_core::WebDeploymentMode::Saas)
            .auth_level(sdkwork_web_core::WebAuthLevel::System)
            .subject_type(if public_application {
                sdkwork_web_core::WebSubjectType::Service
            } else {
                sdkwork_web_core::WebSubjectType::User
            })
            .build())
    }
    async fn resolve_dual_token(
        &self,
        auth: &str,
        access: &str,
    ) -> Result<WebRequestPrincipal, WebFrameworkError> {
        let verifier = sdkwork_web_core::HmacSha256JwtVerifier::new(SECRET);
        for (raw, kind) in [(auth, "auth"), (access, "access")] {
            let claims = verifier.verify_and_decode_claims(raw)?;
            if claims.get("token_type").map(String::as_str) != Some(kind)
                || claims.get("token_version").map(String::as_str) != Some("1")
                || claims.get("iss").map(String::as_str) != Some(ISSUER)
                || claims.get("tenant_id").map(String::as_str) != Some(TENANT)
                || claims.get("app_id").map(String::as_str) != Some(APP)
                || claims.get("aud").map(String::as_str) != Some(APP)
                || claims.get("user_id").map(String::as_str) != Some("42")
                || claims.get("session_id").map(String::as_str) != Some("sid")
            {
                return Err(WebFrameworkError::invalid_credentials(
                    "fixture pair rejected",
                ));
            }
        }
        Ok(WebRequestPrincipal::builder()
            .tenant_id(TENANT)
            .organization_id(Some("0".into()))
            .login_scope(sdkwork_web_core::WebLoginScope::Tenant)
            .user_id("42")
            .session_id(Some("sid".into()))
            .app_id(APP)
            .environment(sdkwork_web_core::WebEnvironment::Prod)
            .deployment_mode(sdkwork_web_core::WebDeploymentMode::Saas)
            .auth_level(sdkwork_web_core::WebAuthLevel::Password)
            .subject_type(sdkwork_web_core::WebSubjectType::User)
            .build())
    }
}

#[derive(Clone)]
struct TestProof;
#[async_trait]
impl sdkwork_web_core::DeployVerificationCapability for TestProof {
    async fn resolve_authenticated_pair(
        &self,
        auth: &str,
        access: &str,
    ) -> Result<WebRequestPrincipal, WebFrameworkError> {
        let mut principal =
            sdkwork_web_core::WebRequestContextResolver::resolve_dual_token(
                &TestResolver,
                auth,
                access,
            )
            .await?;
        principal.verification = Some(sdkwork_web_core::WebCredentialVerification::AppJwt);
        Ok(principal)
    }
}
#[async_trait]
impl sdkwork_web_core::DeployCredentialVerifier for TestProof {
    async fn verify_deploy_pair(
        &self,
        principal: &WebRequestPrincipal,
        auth: &str,
        access: &str,
    ) -> Result<(), WebFrameworkError> {
        let resolved = sdkwork_web_core::DeployVerificationCapability::resolve_authenticated_pair(
            self, auth, access,
        )
        .await?;
        if resolved.tenancy != principal.tenancy
            || resolved.app != principal.app
            || resolved.subject != principal.subject
        {
            return Err(WebFrameworkError::invalid_credentials(
                "credential binding mismatch",
            ));
        }
        Ok(())
    }
    fn verifier_capability(
        &self,
    ) -> Option<Arc<dyn sdkwork_web_core::DeployVerificationCapability>> {
        Some(Arc::new(self.clone()))
    }
}

async fn app(
    owner: Arc<Owner>,
    route: RouteAuth,
    path: &'static str,
) -> (axum::Router, Arc<PolicyCache>) {
    let manifest = HttpRouteManifest::new(&[HttpRoute::new(
        HttpMethod::Get,
        path,
        "Fixture",
        "fixture.read",
        route,
    )]);
    let cache = PolicyCache::new(owner, 900, 64);
    cache.with_routes(manifest.clone());
    let concrete = Arc::clone(&cache);
    let policy: Arc<dyn sdkwork_web_core::DeployAppPolicy> = concrete;
    let layer = sdkwork_web_bootstrap::WebFramework::builder(TestResolver)
        .route_manifest(manifest)
        .authorization_policy(Arc::new(sdkwork_web_core::AllowAllAuthorizationPolicy))
        .credential_verifier(TestProof)
        .operation_admission(policy, vec![ISSUER.into()])
        .build()
        .into_layer();
    let router = axum::Router::new().route(
        path,
        axum::routing::get(|| async { axum::http::StatusCode::OK }),
    );
    (
        sdkwork_web_axum::with_web_request_context(router, layer),
        cache,
    )
}
#[tokio::test]
async fn real_http_requires_signed_pair_then_exact_lifecycle_and_outage_response() {
    let owner = owner(Some("ACTIVE"));
    let (router, cache) = app(
        owner.clone(),
        RouteAuth::DualToken,
        "/app/v3/api/deploy-http-fixture",
    )
    .await;
    let (auth, access) = signed_pair(SECRET, APP);
    let (_, invalid) = signed_pair("other-secret", APP);
    let request = |a: String, b: String| {
        axum::http::Request::builder()
            .method("GET")
            .uri("/app/v3/api/deploy-http-fixture")
            .header("authorization", format!("Bearer {a}"))
            .header("access-token", b)
            .body(axum::body::Body::empty())
            .unwrap()
    };
    let response = router
        .clone()
        .oneshot(request(auth.clone(), access.clone()))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    for (a, b) in [
        (invalid, access.clone()),
        (auth.clone(), String::new()),
        (String::new(), access.clone()),
        (access.clone(), auth.clone()),
    ] {
        assert_eq!(
            router
                .clone()
                .oneshot(request(a, b))
                .await
                .unwrap()
                .status(),
            401
        );
    }
    *owner.0.lock().unwrap() = Err("owner offline".into());
    cache.invalidator().invalidate(TENANT, APP);
    let response = router
        .clone()
        .oneshot(request(auth.clone(), access.clone()))
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(
        response.headers()["content-type"],
        "application/problem+json"
    );
    let body = axum::body::to_bytes(response.into_body(), 1_000_000)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["code"], 50301);
    assert!(body["traceId"].is_string());
    *owner.0.lock().unwrap() = Ok(Some("PAUSED"));
    cache.invalidator().invalidate(TENANT, APP);
    assert_eq!(
        router
            .oneshot(request(auth, access))
            .await
            .unwrap()
            .status(),
        403
    );
}

#[tokio::test]
async fn credential_entry_bootstrap_uses_access_token_and_public_routes_skip_admission() {
    let owner = owner(Some("ACTIVE"));
    let login_path = "/app/v3/api/auth/sessions";
    let public_path = "/app/v3/api/auth/sessions/current/logout";
    let manifest = HttpRouteManifest::new(&[
        HttpRoute::credential_entry_bootstrap(
            HttpMethod::Post,
            login_path,
            "auth",
            "sessions.create",
        ),
        HttpRoute::public(
            HttpMethod::Post,
            public_path,
            "auth",
            "sessions.current.logout",
        ),
    ]);
    let cache = PolicyCache::new(owner.clone(), 900, 64);
    cache.with_routes(manifest.clone());
    let concrete = Arc::clone(&cache);
    let policy: Arc<dyn sdkwork_web_core::DeployAppPolicy> = concrete;
    let layer = sdkwork_web_bootstrap::WebFramework::builder(TestResolver)
        .route_manifest(manifest)
        .authorization_policy(Arc::new(sdkwork_web_core::AllowAllAuthorizationPolicy))
        .credential_verifier(TestProof)
        .operation_admission(policy, vec![ISSUER.into()])
        .build()
        .into_layer();
    let router = axum::Router::new()
        .route(
            login_path,
            axum::routing::post(|| async { axum::http::StatusCode::OK }),
        )
        .route(
            public_path,
            axum::routing::post(|| async { axum::http::StatusCode::OK }),
        );
    let router = sdkwork_web_axum::with_web_request_context(router, layer);
    let bootstrap = sdkwork_web_core::encode_hs256_test_jwt_with_kid(
        SECRET,
        "fixture-key",
        serde_json::json!({
            "token_type": "access",
            "token_class": "application",
            "token_version": 1,
            "tenant_id": TENANT,
            "user_id": "0",
            "session_id": "sid",
            "app_id": APP,
            "aud": APP,
            "login_scope": "TENANT",
            "organization_id": "0",
            "iss": ISSUER,
            "exp": 4102444800_u64,
        }),
    );
    let login = |access: Option<String>| {
        let mut builder = axum::http::Request::builder()
            .method("POST")
            .uri(login_path);
        if let Some(access) = access {
            builder = builder.header("access-token", access);
        }
        builder.body(axum::body::Body::empty()).unwrap()
    };
    // Credential-entry bootstrap carries only the bootstrap Access-Token; no
    // Authorization/auth_token is required.
    let response = router
        .clone()
        .oneshot(login(Some(bootstrap.clone())))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let missing = router.clone().oneshot(login(None)).await.unwrap();
    assert_eq!(missing.status(), 401);
    let missing_body = axum::body::to_bytes(missing.into_body(), 1_000_000)
        .await
        .unwrap();
    let missing_body: serde_json::Value = serde_json::from_slice(&missing_body).unwrap();
    assert_ne!(missing_body["failedStage"], "deploy-app-admission");

    *owner.0.lock().unwrap() = Ok(Some("PAUSED"));
    cache.invalidator().invalidate(TENANT, APP);
    let paused = router
        .clone()
        .oneshot(login(Some(bootstrap.clone())))
        .await
        .unwrap();
    assert_eq!(paused.status(), 403);
    let paused_body = axum::body::to_bytes(paused.into_body(), 1_000_000)
        .await
        .unwrap();
    let paused_body: serde_json::Value = serde_json::from_slice(&paused_body).unwrap();
    assert_eq!(paused_body["reason"], "deploy-app-inactive");

    *owner.0.lock().unwrap() = Err("owner offline".into());
    cache.invalidator().invalidate(TENANT, APP);
    let unavailable = router
        .clone()
        .oneshot(login(Some(bootstrap)))
        .await
        .unwrap();
    assert_eq!(unavailable.status(), 503);
    let public = router
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(public_path)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        public.status(),
        200,
        "anonymous public routes must not require or query deploy admission"
    );
}

#[tokio::test]
async fn open_api_machine_routes_skip_deploy_app_admission() {
    // No application is admitted: owner None makes any lifecycle lookup fail.
    let owner = owner(None);
    let api_key_path = "/open/v3/api/fixture-machine";
    let oauth_path = "/open/v3/api/fixture-oauth";
    let flexible_path = "/open/v3/api/fixture-flexible";
    let manifest = HttpRouteManifest::new(&[
        HttpRoute::new(
            HttpMethod::Get,
            api_key_path,
            "Fixture",
            "fixture.api_key",
            RouteAuth::ApiKey,
        ),
        HttpRoute::new(
            HttpMethod::Get,
            oauth_path,
            "Fixture",
            "fixture.oauth",
            RouteAuth::OAuth,
        ),
        HttpRoute::new(
            HttpMethod::Get,
            flexible_path,
            "Fixture",
            "fixture.flexible",
            RouteAuth::OpenApiFlexible,
        ),
    ]);
    let cache = PolicyCache::new(owner, 900, 64);
    cache.with_routes(manifest.clone());
    let concrete = Arc::clone(&cache);
    let policy: Arc<dyn sdkwork_web_core::DeployAppPolicy> = concrete;
    let layer = sdkwork_web_bootstrap::WebFramework::builder(TestResolver)
        .route_manifest(manifest)
        .authorization_policy(Arc::new(sdkwork_web_core::AllowAllAuthorizationPolicy))
        .credential_verifier(TestProof)
        .operation_admission(policy, vec![ISSUER.into()])
        .build()
        .into_layer();
    let router = axum::Router::new()
        .route(
            api_key_path,
            axum::routing::get(|| async { axum::http::StatusCode::OK }),
        )
        .route(
            oauth_path,
            axum::routing::get(|| async { axum::http::StatusCode::OK }),
        )
        .route(
            flexible_path,
            axum::routing::get(|| async { axum::http::StatusCode::OK }),
        );
    let router = sdkwork_web_axum::with_web_request_context(router, layer);
    for (uri, header, value) in [
        (api_key_path, "x-api-key", "sk-fixture"),
        (flexible_path, "x-api-key", "sk-fixture"),
        (oauth_path, "authorization", "Bearer oauth-fixture"),
    ] {
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header(header, value)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1_000_000)
            .await
            .unwrap();
        assert_eq!(
            status,
            200,
            "open-api {header} route must not require auth_token: {}",
            String::from_utf8_lossy(&body)
        );
    }
}
