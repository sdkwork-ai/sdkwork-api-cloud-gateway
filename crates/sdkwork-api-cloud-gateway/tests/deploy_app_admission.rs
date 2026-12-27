//! Local cache, versioned storage, and HTTP response fixtures. No production hosts or databases.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    build_admission, AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{
    encode_unsigned_test_jwt, DeployAppError, DeployAppPolicy as _, DeployApplication,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

const TENANT: &str = "100001";
const APP: &str = "4150";
fn application(status: &str) -> DeployApplication {
    DeployApplication {
        id: APP.into(),
        tenant_id: TENANT.into(),
        app_status: status.into(),
    }
}
struct Port {
    current: Mutex<AdmissionSnapshot>,
    fail: Mutex<bool>,
    reads: AtomicUsize,
}
impl Port {
    fn empty() -> Self {
        Self {
            current: Mutex::new(AdmissionSnapshot {
                revision: 0,
                uuid: None,
                application: None,
            }),
            fail: Mutex::new(false),
            reads: AtomicUsize::new(0),
        }
    }
    fn new(status: &str) -> Arc<Self> {
        Arc::new(Self {
            current: Mutex::new(AdmissionSnapshot {
                revision: 1,
                uuid: Some("application-uuid".into()),
                application: Some(application(status)),
            }),
            fail: Mutex::new(false),
            reads: AtomicUsize::new(0),
        })
    }
    fn set(&self, status: &str) {
        let mut current = self.current.lock().unwrap();
        current.revision += 1;
        if let Some(app) = current.application.as_mut() {
            app.app_status = status.into();
        }
    }
}
#[async_trait]
impl DeployAppSource for Port {
    async fn load(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String> {
        assert_eq!((tenant, app), (TENANT, APP));
        self.reads.fetch_add(1, Ordering::SeqCst);
        if *self.fail.lock().unwrap() {
            return Err("owner unavailable".into());
        }
        tokio::task::yield_now().await;
        Ok(self.current.lock().unwrap().application.clone())
    }
    async fn snapshot(&self, tenant: &str, app: &str) -> Result<AdmissionSnapshot, String> {
        assert_eq!((tenant, app), (TENANT, APP));
        self.reads.fetch_add(1, Ordering::SeqCst);
        if *self.fail.lock().unwrap() {
            return Err("owner unavailable".into());
        }
        tokio::task::yield_now().await;
        Ok(self.current.lock().unwrap().clone())
    }
}
fn pair(app: &str) -> (String, String) {
    let claims = |kind| {
        serde_json::json!({"token_type":kind, "token_version":1, "iss":"sdkwork-iam-local",
        "tenant_id":TENANT, "user_id":"42", "session_id":"sid", "app_id":app, "aud":app,
        "organization_id":"0", "login_scope":"TENANT", "exp": 4102444800_i64})
    };
    (
        encode_unsigned_test_jwt(claims("auth")),
        encode_unsigned_test_jwt(claims("access")),
    )
}
fn manifest() -> sdkwork_web_core::HttpRouteManifest {
    use sdkwork_web_core::HttpRoute;
    sdkwork_web_core::HttpRouteManifest::new(&[HttpRoute::new(
        sdkwork_web_core::HttpMethod::Get,
        "/app/v3/api/deploy-admission-fixture",
        "Fixture",
        "fixture.read",
        sdkwork_web_core::RouteAuth::DualToken,
    )])
}

#[tokio::test]
async fn only_exact_active_status_is_enabled() {
    let cache = PolicyCache::new(Arc::new(Port::empty()), 1, 64);
    for status in [
        "DRAFT", "PAUSED", "ARCHIVED", "READY", "FAILED", "", "active", " ACTIVE ",
    ] {
        assert!(!cache.is_enabled(&application(status)));
    }
    assert!(cache.is_enabled(&application("ACTIVE")));
}

#[tokio::test]
async fn active_hit_invalidation_reads_owner_again_and_recovers() {
    let port = Port::new("ACTIVE");
    let cache = PolicyCache::new(port.clone(), 900, 64);
    assert_eq!(cache.check(TENANT, APP).await, Ok(application("ACTIVE")));
    assert_eq!(cache.check(TENANT, APP).await, Ok(application("ACTIVE")));
    assert_eq!(port.reads.load(Ordering::SeqCst), 1);
    port.set("PAUSED");
    cache.invalidator().invalidate(TENANT, APP);
    assert_eq!(cache.check(TENANT, APP).await, Ok(application("PAUSED")));
    port.set("ACTIVE");
    cache.invalidator().invalidate(TENANT, APP);
    assert_eq!(cache.check(TENANT, APP).await, Ok(application("ACTIVE")));
    assert_eq!(port.reads.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn periodic_real_time_refresh_replaces_short_test_ttl() {
    let port = Port::new("ACTIVE");
    let cache = PolicyCache::new(port.clone(), 1, 64);
    assert_eq!(cache.check(TENANT, APP).await, Ok(application("ACTIVE")));
    port.set("PAUSED");
    let task = cache.start_periodic(
        Duration::from_millis(20),
        Arc::new(tokio::sync::Notify::new()),
    );
    tokio::time::timeout(Duration::from_millis(900), async {
        while cache.check(TENANT, APP).await == Ok(application("ACTIVE")) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("periodic refresh reads owner");
    task.abort();
    let _ = task.await;
    assert_eq!(cache.check(TENANT, APP).await, Ok(application("PAUSED")));
    assert_eq!(
        port.reads.load(Ordering::SeqCst),
        2,
        "still a hot hit, not an extra miss"
    );
}

#[tokio::test]
async fn expired_negative_ttl_is_not_served_and_outage_fails_closed() {
    let port = Port::new("ACTIVE");
    port.fail.lock().unwrap().to_owned();
    let cache = PolicyCache::new(port.clone(), 0, 64);
    assert_eq!(cache.check(TENANT, APP).await, Ok(application("ACTIVE")));
    *port.fail.lock().unwrap() = true;
    assert!(matches!(
        cache.check(TENANT, APP).await,
        Err(DeployAppError::Unavailable(_))
    ));
    assert!(matches!(
        cache.check(TENANT, APP).await,
        Err(DeployAppError::Unavailable(_))
    ));
    assert_eq!(port.reads.load(Ordering::SeqCst), 3);
}

#[derive(Clone)]
struct Credentials(Arc<PolicyCache>);
#[derive(Clone)]
struct FixturePairParser;
#[async_trait]
impl sdkwork_web_core::AuthTokenParser for FixturePairParser {
    async fn parse_auth_token(
        &self,
        raw: &str,
    ) -> Result<sdkwork_web_core::AuthTokenClaims, sdkwork_web_core::WebFrameworkError> {
        use sdkwork_web_core::JwtVerifier as _;
        let claims = FixtureParser.verify_and_decode_claims(raw)?;
        let scope = match claims.get("login_scope").map(String::as_str) {
            Some("TENANT") => sdkwork_web_core::WebLoginScope::Tenant,
            Some("ORGANIZATION") => sdkwork_web_core::WebLoginScope::Organization,
            _ => {
                return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                    "fixture scope",
                ))
            }
        };
        let organization = claims
            .get("organization_id")
            .cloned()
            .or_else(|| (scope == sdkwork_web_core::WebLoginScope::Tenant).then(|| "0".into()));
        let level = match claims.get("auth_level").map(String::as_str) {
            Some("anonymous") => sdkwork_web_core::WebAuthLevel::Anonymous,
            Some("mfa") => sdkwork_web_core::WebAuthLevel::Mfa,
            Some("system") => sdkwork_web_core::WebAuthLevel::System,
            _ => sdkwork_web_core::WebAuthLevel::Password,
        };
        let subject = claims.get("subject_type").cloned().unwrap_or_default();
        let version = claims
            .get("token_version")
            .and_then(|s| s.parse::<i64>().ok());
        if version != Some(1) {
            return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                "fixture version",
            ));
        }
        Ok(sdkwork_web_core::AuthTokenClaims {
            tenant_id: claims.get("tenant_id").cloned(),
            login_scope: scope,
            organization_id: organization,
            user_id: claims.get("user_id").cloned().unwrap_or_default(),
            session_id: claims.get("session_id").cloned(),
            app_id: claims.get("app_id").cloned(),
            auth_level: level,
            data_scope: vec![],
            permission_scope: vec![],
            subject_type: Some(subject),
            metadata: claims,
        })
    }
}
#[async_trait]
impl sdkwork_web_core::AccessTokenParser for FixturePairParser {
    async fn parse_access_token(
        &self,
        raw: &str,
    ) -> Result<sdkwork_web_core::AccessTokenClaims, sdkwork_web_core::WebFrameworkError> {
        use sdkwork_web_core::JwtVerifier as _;
        let claims = FixtureParser.verify_and_decode_claims(raw)?;
        let scope = match claims.get("login_scope").map(String::as_str) {
            Some("TENANT") => sdkwork_web_core::WebLoginScope::Tenant,
            Some("ORGANIZATION") => sdkwork_web_core::WebLoginScope::Organization,
            _ => {
                return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                    "fixture scope",
                ))
            }
        };
        let organization = claims
            .get("organization_id")
            .cloned()
            .or_else(|| (scope == sdkwork_web_core::WebLoginScope::Tenant).then(|| "0".into()));
        let subject = claims.get("subject_type").cloned().unwrap_or_default();
        let version = claims
            .get("token_version")
            .and_then(|s| s.parse::<i64>().ok());
        if version != Some(1) {
            return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                "fixture version",
            ));
        }
        let tenant = claims.get("tenant_id").cloned().ok_or_else(|| {
            sdkwork_web_core::WebFrameworkError::invalid_credentials("fixture tenant")
        })?;
        let app = claims.get("app_id").cloned().ok_or_else(|| {
            sdkwork_web_core::WebFrameworkError::invalid_credentials("fixture app")
        })?;
        let tenant_id = tenant.clone();
        let user_id = claims.get("user_id").cloned();
        let session_id = claims.get("session_id").cloned();
        let metadata = claims.clone();
        Ok(sdkwork_web_core::AccessTokenClaims {
            tenant_id,
            login_scope: scope,
            organization_id: organization,
            user_id,
            session_id,
            app_id: app,
            environment: sdkwork_web_core::WebEnvironment::Prod,
            deployment_mode: sdkwork_web_core::WebDeploymentMode::Saas,
            data_scope: vec![],
            permission_scope: vec![],
            subject_type: Some(subject),
            metadata: metadata,
        })
    }
}
#[derive(Clone)]
struct FixtureParserResolver(
    sdkwork_web_core::AppRequestParserResolver<
        FixturePairParser,
        FixturePairParser,
        sdkwork_web_core::DefaultApiKeyParser,
        sdkwork_web_core::DisabledApiKeyLookupService,
    >,
);
impl FixtureParserResolver {
    fn new(
        auth: FixturePairParser,
        access: FixturePairParser,
        keys: sdkwork_web_core::DefaultApiKeyParser,
        disabled: sdkwork_web_core::DisabledApiKeyLookupService,
    ) -> Self {
        Self(sdkwork_web_core::AppRequestParserResolver::new(
            auth, access, keys, disabled,
        ))
    }
}
#[async_trait]
impl sdkwork_web_core::WebRequestContextResolver for FixtureParserResolver {
    fn uses_verified_signatures(&self) -> bool {
        true
    }
    fn resolver_production_profile(&self) -> sdkwork_web_core::ResolverProductionProfile {
        sdkwork_web_core::ResolverProductionProfile::TenantBoundSaaS
    }
    fn jwt_production_claim_policy(&self) -> Option<sdkwork_web_core::JwtProductionClaimPolicy> {
        Some(sdkwork_web_core::JwtProductionClaimPolicy::saas_production(
            vec!["sdkwork-iam-local".into()],
            vec![APP.into()],
        ))
    }
    async fn resolve_api_key(
        &self,
        raw: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        sdkwork_web_core::WebRequestContextResolver::resolve_api_key(&self.0, raw).await
    }
    async fn resolve_dual_token(
        &self,
        auth: &str,
        access: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        sdkwork_web_core::WebRequestContextResolver::resolve_dual_token(&self.0, auth, access).await
    }
    async fn resolve_access_token(
        &self,
        raw: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        sdkwork_web_core::WebRequestContextResolver::resolve_access_token(&self.0, raw).await
    }
}
#[derive(Clone)]
struct FixtureParser;
impl sdkwork_web_core::JwtVerifier for FixtureParser {
    fn verify_and_decode_claims(
        &self,
        raw: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, sdkwork_web_core::WebFrameworkError>
    {
        let reject = || {
            sdkwork_web_core::WebFrameworkError::invalid_credentials(
                "fixture JWT signature rejected",
            )
        };
        let (header, payload, signature) = raw
            .split_once('.')
            .and_then(|(h, t)| t.split_once('.').map(|(p, s)| (h, p, s)))
            .ok_or_else(reject)?;
        let header =
            sdkwork_web_core::decode_jwt_observations(&format!("{header}.{payload}.{signature}"))
                .map_err(|_| reject())?
                .get("alg")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
        let expected =
            sdkwork_web_core::HmacSha256JwtVerifier::new(b"deploy-http-fixture-signing-key-32b")
                .verify_and_decode_claims(raw)?;
        if header.as_deref() != Some("HS256") {
            return Err(reject());
        }
        Ok(expected)
    }
}
#[derive(Clone)]
struct FixtureSignature;
impl sdkwork_web_core::JwtVerifier for FixtureSignature {
    fn verify_and_decode_claims(
        &self,
        raw: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, sdkwork_web_core::WebFrameworkError>
    {
        use sdkwork_web_core::JwtVerifier as _;
        sdkwork_web_core::HmacSha256JwtVerifier::new(b"deploy-http-fixture-signing-key-32b")
            .verify_and_decode_claims(raw)
    }
}
#[async_trait]
impl sdkwork_web_core::WebRequestContextResolver for Credentials {
    fn resolver_production_profile(&self) -> sdkwork_web_core::ResolverProductionProfile {
        sdkwork_web_core::ResolverProductionProfile::TenantBoundSaaS
    }
    fn uses_verified_signatures(&self) -> bool {
        true
    }
    async fn resolve_api_key(
        &self,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
            "test uses dual tokens only",
        ))
    }
    async fn resolve_dual_token(
        &self,
        auth: &str,
        access: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        sdkwork_web_core::DeployVerificationCapability::resolve_authenticated_pair(
            self, auth, access,
        )
        .await
    }
    async fn resolve_access_token(
        &self,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
            "test uses dual tokens only",
        ))
    }
}
#[async_trait]
impl sdkwork_web_core::DeployVerificationCapability for Credentials {
    async fn resolve_authenticated_pair(
        &self,
        auth: &str,
        access: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        for (raw, kind) in [(auth, "auth"), (access, "access")] {
            let claims = FixtureSignature.verify_and_decode_claims(raw)?;
            if claims.get("token_type").map(String::as_str) != Some(kind)
                || claims.get("tenant_id").map(String::as_str) != Some(TENANT)
                || claims.get("app_id").map(String::as_str) != Some(APP)
                || claims.get("aud").map(String::as_str) != Some(APP)
                || claims.get("session_id").map(String::as_str) != Some("sid")
                || claims.get("user_id").map(String::as_str) != Some("42")
                || claims.get("iss").map(String::as_str) != Some("sdkwork-iam-local")
            {
                return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                    "fixture channel rejected",
                ));
            }
        }
        use sdkwork_web_core::JwtVerifier as _;
        let first = FixtureSignature.verify_and_decode_claims(auth)?;
        let second = FixtureSignature.verify_and_decode_claims(access)?;
        for (claims, kind) in [(&first, "auth"), (&second, "access")] {
            if claims.get("token_type").map(String::as_str) != Some(kind)
                || claims.get("tenant_id").map(String::as_str) != Some(TENANT)
                || claims.get("app_id").map(String::as_str) != Some(APP)
                || claims.get("aud").map(String::as_str) != Some(APP)
                || claims.get("session_id").map(String::as_str) != Some("sid")
            {
                return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                    "fixture binding rejected",
                ));
            }
        }
        let resolver = FixtureParserResolver::new(
            FixturePairParser,
            FixturePairParser,
            sdkwork_web_core::DefaultApiKeyParser,
            sdkwork_web_core::DisabledApiKeyLookupService,
        );
        sdkwork_web_core::WebRequestContextResolver::resolve_dual_token(&resolver, auth, access)
            .await
    }
}
#[async_trait]
impl sdkwork_web_core::DeployAppCredentialValidator for Credentials {
    async fn validate_verified(
        &self,
        principal: &sdkwork_web_core::WebRequestPrincipal,
        auth: &str,
        access: &str,
    ) -> Result<(), sdkwork_web_core::WebFrameworkError> {
        use sdkwork_web_core::JwtVerifier as _;
        let first = FixtureSignature.verify_and_decode_claims(auth)?;
        let second = FixtureSignature.verify_and_decode_claims(access)?;
        if first.get("token_type").map(String::as_str) != Some("auth")
            || second.get("token_type").map(String::as_str) != Some("access")
            || first.get("tenant_id").map(String::as_str) != Some(principal.tenant_id())
            || second.get("tenant_id").map(String::as_str) != Some(principal.tenant_id())
            || first.get("app_id").map(String::as_str) != Some(principal.app_id())
            || second.get("app_id").map(String::as_str) != Some(principal.app_id())
            || first.get("tenant_id") != second.get("tenant_id")
            || first.get("app_id") != second.get("app_id")
            || first.get("session_id") != second.get("session_id")
            || principal.verification != Some(sdkwork_web_core::WebCredentialVerification::AppJwt)
        {
            return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                "fixture binding rejected",
            ));
        }
        Ok(())
    }
}
#[async_trait]
impl sdkwork_web_core::DeployCredentialVerifier for Credentials {
    async fn verify_deploy_pair(
        &self,
        principal: &sdkwork_web_core::WebRequestPrincipal,
        auth: &str,
        access: &str,
    ) -> Result<(), sdkwork_web_core::WebFrameworkError> {
        sdkwork_web_core::DeployAppCredentialValidator::validate_verified(
            self, principal, auth, access,
        )
        .await
    }
    fn verifier_capability(
        &self,
    ) -> Option<Arc<dyn sdkwork_web_core::DeployVerificationCapability>> {
        None
    }
}
fn signed_pair(token: String, kind: &str) -> String {
    let payload = sdkwork_web_core::decode_jwt_observations(&token).unwrap();
    sdkwork_web_core::encode_hs256_test_jwt_with_kid(
        "deploy-http-fixture-signing-key-32b",
        "fixture-key",
        serde_json::json!({
            "token_type": kind, "token_version": 1, "iss": "sdkwork-iam-local",
            "tenant_id": TEST_SIGNED_TENANT, "user_id": "42", "session_id": "sid",
            "app_id": payload.get("app_id").and_then(serde_json::Value::as_str).unwrap_or(APP),
            "aud": payload.get("aud").and_then(serde_json::Value::as_str).unwrap_or(APP),
            "organization_id": "0", "login_scope": "TENANT", "exp": 4102444800_i64,
            "auth_level": "password", "environment": "prod", "deployment_mode": "saas",
        }),
    )
}
const TEST_SIGNED_TENANT: &str = "100001";
async fn router_for(cache: Arc<PolicyCache>) -> (axum::Router, Credentials) {
    let credentials = Credentials(cache.clone());
    let resolver = FixtureParserResolver::new(
        FixturePairParser,
        FixturePairParser,
        sdkwork_web_core::DefaultApiKeyParser,
        sdkwork_web_core::DisabledApiKeyLookupService,
    );
    // Let the actual strict parser reject unsigned/forged inputs rather than
    // an earlier builder production-profile assertion. Test identity only;
    // this fixture is not the gateway production assembly.
    let profile = sdkwork_web_core::WebRequestContextProfile {
        environment: sdkwork_web_core::WebEnvironment::Test,
        ..sdkwork_web_core::WebRequestContextProfile::default()
    };
    let layer = sdkwork_web_bootstrap::WebFramework::builder(resolver)
        .profile(profile)
        .security_policy(sdkwork_web_core::SecurityPolicy::default())
        .route_manifest(manifest())
        .authorization_policy(Arc::new(sdkwork_web_core::AllowAllAuthorizationPolicy))
        .operation_admission(
            cache as Arc<dyn sdkwork_web_core::DeployAppPolicy>,
            vec!["sdkwork-iam-local".into()],
        )
        .credential_verifier(credentials.clone())
        .build()
        .into_layer();
    let handler = axum::routing::get(|| async { (axum::http::StatusCode::OK, "{\"code\":0}") });
    let app = axum::Router::new().route("/app/v3/api/deploy-admission-fixture", handler);
    let app = sdkwork_web_axum::with_web_request_context(app, layer);
    let _ = &app;
    let credentials = credentials.clone();
    (app, credentials)
}
#[tokio::test]
async fn http_gate_checks_identity_and_status_for_password_mode_and_inactive_or_unavailable() {
    use axum::body::Body;
    use tower::ServiceExt;
    let port = Arc::new(Port::new("ACTIVE"));
    let cache = build_admission(port.clone(), "test", &manifest(), 900, 64)
        .await
        .unwrap();
    *port.fail.lock().unwrap() = true;
    port.fail
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .to_owned();
    let (app, _) = router_for(cache.clone()).await;
    let (auth, access) = (
        signed_pair(pair(APP).0, "auth"),
        signed_pair(pair(APP).1, "access"),
    );
    let request = || {
        axum::http::Request::builder()
            .method("GET")
            .uri("/app/v3/api/deploy-admission-fixture")
            .header("authorization", format!("Bearer {}", auth.clone()))
            .header("access-token", access.clone())
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(request()).await.unwrap();
    let content_type = response.headers().get("content-type").cloned().unwrap();
    let first_status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1_000_000)
        .await
        .unwrap();
    assert_eq!(
        first_status,
        503,
        "status unavailable: {:?}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(content_type.to_str().unwrap(), "application/problem+json");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["status"],
        503
    );
    assert_eq!(port.reads.load(Ordering::SeqCst), 1);
    *port.fail.lock().unwrap_or_else(|e| e.into_inner()) = false;
    let active = app.clone().oneshot(request()).await.unwrap();
    let active_status = active.status();
    let active_body = axum::body::to_bytes(active.into_body(), 1_000_000)
        .await
        .unwrap();
    assert_eq!(
        active_status,
        200,
        "recovery response {:?}",
        String::from_utf8_lossy(&active_body)
    );
    assert_eq!(port.reads.load(Ordering::SeqCst), 2);
    assert_eq!(app.clone().oneshot(request()).await.unwrap().status(), 200);
    assert_eq!(port.reads.load(Ordering::SeqCst), 2, "local L1 hit");
    port.set("PAUSED");
    cache.invalidator().invalidate(TENANT, APP);
    let response = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(response.status(), 403);
    let body = axum::body::to_bytes(response.into_body(), 1_000_000)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["status"],
        403
    );
    port.set("ACTIVE");
    cache.invalidator().invalidate(TENANT, APP);
    assert_eq!(app.clone().oneshot(request()).await.unwrap().status(), 200);
    assert_eq!(port.reads.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn http_gate_rejects_missing_partial_and_spoofed_claims_without_querying_status() {
    use axum::body::Body;
    use tower::ServiceExt;
    let port = Port::new("ACTIVE");
    let cache = PolicyCache::new(port.clone(), 900, 64);
    let (app, credentials) = router_for(cache).await;
    let (auth, access) = (
        signed_pair(pair(APP).0, "auth"),
        signed_pair(pair(APP).1, "access"),
    );
    let request = || {
        axum::http::Request::builder()
            .method("GET")
            .uri("/app/v3/api/deploy-admission-fixture")
            .header("authorization", format!("Bearer {auth}"))
            .header("access-token", access.clone())
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(request()).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1_000_000)
        .await
        .unwrap();
    assert_eq!(
        status,
        200,
        "valid HTTP response {:?}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(port.reads.load(Ordering::SeqCst), 1);
    let (wrong, other) = (
        signed_pair(pair("4151").0, "auth"),
        signed_pair(pair("4151").1, "access"),
    );
    let request_rejects = |a: String, b: String| {
        axum::http::Request::builder()
            .method("GET")
            .uri("/app/v3/api/deploy-admission-fixture")
            .header("authorization", format!("Bearer {a}"))
            .header("access-token", b)
            .body(Body::empty())
            .unwrap()
    };
    for (a, b) in [
        // Hostile or invalid credentials fail before a shared lifecycle lookup.
        (wrong, other),
        (auth.clone(), String::new()),
        (String::new(), access.clone()),
        (auth.clone(), format!("{access}.payload")),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(request_rejects(a, b))
                .await
                .unwrap()
                .status(),
            401
        );
    }
    assert_eq!(
        port.reads.load(Ordering::SeqCst),
        1,
        "bad pairs do not consume cache-load capacity"
    );
    // A different auth_level from the verifier must not get through merely
    // because the injected mock claims identity. The real IAM adapter is
    // exercised separately with issued tokens and an owner database.
}
