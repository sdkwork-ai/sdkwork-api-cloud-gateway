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
    DeployApplication { id: APP.into(), tenant_id: TENANT.into(), app_status: status.into() }
}
struct Port {
    current: Mutex<AdmissionSnapshot>,
    fail: Mutex<bool>,
    reads: AtomicUsize,
}
impl Port {
    fn empty() -> Self {
        Self {
            current: Mutex::new(AdmissionSnapshot { revision: 0, uuid: None, application: None }),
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
        current.application = Some(application(status));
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
    (encode_unsigned_test_jwt(claims("auth")), encode_unsigned_test_jwt(claims("access")))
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
    for status in ["DRAFT", "PAUSED", "ARCHIVED", "READY", "FAILED", "", "active", " ACTIVE "] {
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
    let task =
        cache.start_periodic(Duration::from_millis(20), Arc::new(tokio::sync::Notify::new()));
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
    assert_eq!(port.reads.load(Ordering::SeqCst), 2, "still a hot hit, not an extra miss");
}

#[tokio::test]
async fn expired_negative_ttl_is_not_served_and_outage_fails_closed() {
    let port = Port::new("ACTIVE");
    port.fail.lock().unwrap().to_owned();
    let cache = PolicyCache::new(port.clone(), 0, 64);
    assert_eq!(cache.check(TENANT, APP).await, Ok(application("ACTIVE")));
    *port.fail.lock().unwrap() = true;
    assert!(matches!(cache.check(TENANT, APP).await, Err(DeployAppError::Unavailable(_))));
    assert!(matches!(cache.check(TENANT, APP).await, Err(DeployAppError::Unavailable(_))));
    assert_eq!(port.reads.load(Ordering::SeqCst), 3);
}

#[derive(Clone, Default)]
struct Credentials(Arc<Mutex<Option<((String, String), (String, String))>>>);
#[async_trait]
impl sdkwork_web_core::WebRequestContextResolver for Credentials {
    async fn resolve_api_key(
        &self,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        Ok(sdkwork_web_core::WebRequestPrincipal::builder()
            .tenant_id(TENANT)
            .app_id(APP)
            .user_id("42")
            .session_id(Some("sid".into()))
            .build())
    }
    async fn resolve_access_token(
        &self,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        Err(sdkwork_web_core::WebFrameworkError::invalid_credentials("fixture bootstrap mode"))
    }
    async fn resolve_dual_token(
        &self,
        raw_auth: &str,
        raw_access: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        let expected = self.0.lock().unwrap().clone().expect("fixture pair");
        if raw_auth != expected.0 .0 || raw_access != expected.0 .1 {
            return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                "fixture rejected pair",
            ));
        }
        Ok(sdkwork_web_core::WebRequestPrincipal::builder()
            .tenant_id(TENANT)
            .app_id(APP)
            .auth_level(sdkwork_web_core::WebAuthLevel::Password)
            .user_id("42")
            .session_id(Some("sid".into()))
            .build())
    }
}
async fn router_for(cache: Arc<PolicyCache>) -> (axum::Router, Credentials) {
    let (auth, access) = pair(APP);
    let credentials = Credentials::default();
    *credentials.0.lock().unwrap() = Some(((auth, access), (APP.into(), APP.into())));
    let layer = sdkwork_web_bootstrap::WebFramework::builder(credentials.clone())
        .route_manifest(manifest())
        .authorization_policy(Arc::new(sdkwork_web_core::AllowAllAuthorizationPolicy))
        .call_chain(sdkwork_web_core::with_deploy_app_admission_for(
            sdkwork_web_core::WebCallInterceptorChain::standard(),
            sdkwork_web_core::WebDeployAppPolicy::new(
                Arc::clone(&cache),
                vec!["sdkwork-iam-local".into()],
            ),
            credentials.clone(),
        ))
        .deploy_credential_validator(sdkwork_iam_web_adapter::IamDeployPairValidator::new(vec![
            "sdkwork-iam-local".into(),
        ]))
        .build()
        .into_layer();
    let handler = axum::routing::get(|| async { (axum::http::StatusCode::OK, "{\"code\":0}") });
    let app = axum::Router::new().route("/app/v3/api/deploy-admission-fixture", handler);
    let app = sdkwork_web_axum::with_web_request_context(app, layer);
    let credentials = credentials.clone();
    (app, credentials)
}
#[tokio::test]
async fn http_gate_checks_identity_and_status_for_password_mode_and_inactive_or_unavailable() {
    use axum::body::Body;
    use tower::ServiceExt;
    let port = Arc::new(Port::new("ACTIVE"));
    let cache = build_admission(port.clone(), "test", &manifest(), 900, 64).await.unwrap();
    *port.fail.lock().unwrap() = true;
    port.fail.lock().unwrap_or_else(|e| e.into_inner()).to_owned();
    let (app, _credentials) = router_for(cache.clone()).await;
    let (auth, access) = pair(APP);
    let request = || {
        axum::http::Request::builder()
            .method("GET")
            .uri("/app/v3/api/deploy-admission-fixture")
            .header("authorization", format!("Bearer {auth}"))
            .header("access-token", &access)
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(request()).await.unwrap();
    let content_type = response.headers().get("content-type").cloned().unwrap();
    let first_status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1_000_000).await.unwrap();
    assert_eq!(first_status, 503, "status unavailable: {:?}", String::from_utf8_lossy(&body));
    assert_eq!(content_type.to_str().unwrap(), "application/problem+json");
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap()["status"], 503);
    assert_eq!(port.reads.load(Ordering::SeqCst), 1);
    *port.fail.lock().unwrap_or_else(|e| e.into_inner()) = false;
    let active = app.clone().oneshot(request()).await.unwrap();
    let active_status = active.status();
    let active_body = axum::body::to_bytes(active.into_body(), 1_000_000).await.unwrap();
    assert_eq!(active_status, 200, "recovery response {:?}", String::from_utf8_lossy(&active_body));
    assert_eq!(port.reads.load(Ordering::SeqCst), 2);
    assert_eq!(app.clone().oneshot(request()).await.unwrap().status(), 200);
    assert_eq!(port.reads.load(Ordering::SeqCst), 2, "local L1 hit");
    port.set("PAUSED");
    cache.invalidator().invalidate(TENANT, APP);
    let response = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(response.status(), 403);
    let body = axum::body::to_bytes(response.into_body(), 1_000_000).await.unwrap();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap()["status"], 403);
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
    let (app, _) = router_for(cache).await;
    let (auth, access) = pair(APP);
    let request = axum::http::Request::builder()
        .method("GET")
        .uri("/app/v3/api/deploy-admission-fixture")
        .header("authorization", format!("Bearer {auth}"))
        .header("access-token", &access)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1_000_000).await.unwrap();
    assert_eq!(status, 200, "valid HTTP response {:?}", String::from_utf8_lossy(&body));
    assert_eq!(port.reads.load(Ordering::SeqCst), 1);
    let (wrong, other) = pair("4151");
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
        assert_eq!(app.clone().oneshot(request_rejects(a, b)).await.unwrap().status(), 401);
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
