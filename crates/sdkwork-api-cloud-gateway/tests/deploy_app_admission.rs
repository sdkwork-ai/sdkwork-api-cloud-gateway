//! Independent cache/admission tests; no production hosts are contacted.

use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{DeployAppSource, PolicyCache};
use sdkwork_web_core::{
    DeployAppError, DeployAppPolicy, DeployApplication, WebCallInterceptorChain,
    WebFramework, WebRequestPrincipal, WebRequestContextResolver, WebDeployAppPolicy, DomainContextInjector,
};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::Router;
use std::sync::atomic::AtomicBool;
use tower::ServiceExt;
use sdkwork_web_core::WebDeployAppPolicy;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn app(status: &str) -> DeployApplication {
    DeployApplication { id: "4150".into(), tenant_id: "100001".into(), app_status: status.into() }
}

struct TestSource {
    result: Mutex<VecDeque<Result<Option<DeployApplication>, String>>>,
    reads: AtomicUsize,
    delay: Duration,
}
#[async_trait]
impl DeployAppSource for TestSource {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        self.result.lock().unwrap_or_else(|e| e.into_inner()).pop_front().unwrap_or(Err("unexpected source read".into()))
    }
}
fn source(results: impl IntoIterator<Item = Result<Option<DeployApplication>, String>>) -> Arc<TestSource> {
    Arc::new(TestSource { result: Mutex::new(results.into_iter().collect()), reads: AtomicUsize::new(0), delay: Duration::ZERO })
}
fn cache(source: Arc<TestSource>) -> Arc<PolicyCache> {
    PolicyCache::new(source, 900, 64)
}
fn principal() -> WebRequestPrincipal {
    serde_json::from_value(serde_json::json!({
        "tenancy": {"tenantId":"100001", "organizationId":"0", "loginScope":"Tenant"},
        "app": {"appId":"4150", "environment":"Prod", "deploymentMode":"Saas"},
        "subject": {"userId":"42", "sessionId":"s10", "subjectType":"User"},
        "auth": {"authLevel":"Password", "apiKeyId":null},
        "scopes": {"dataScope":[], "permissionScope":[], "roleCodes":[]}
    })).expect("fixture principal")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn negative_and_stale_ttl_cache_only_a_current_decision_without_stampede() {
    let src = source([Ok(Some(app("ACTIVE")))]);
    let short = PolicyCache::new(src.clone(), 1, 64);
    let peers = (0..8).map(|_| { let c = short.clone(); tokio::spawn(async move { c.check("100001", "4150").await }) });
    for peer in peers { assert_eq!(peer.await.expect("peer"), Ok(app("ACTIVE"))); }
    assert_eq!(src.reads.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(1060)).await;
    assert_eq!(short.check("100001", "4150").await, Err(DeployAppError::Unavailable("unexpected source read".into())));
    assert!(!short.is_enabled(&app("PAUSED")));
}

fn pair() -> (String, String) {
    use sdkwork_web_core::encode_unsigned_test_jwt;
    let (app, id, session_id, tenant) = ("4150", "42", "s10", "100001");
    let claims = |kind: &str| serde_json::json!({
        "token_type": kind, "token_version": 1, "app_id": app, "aud": app,
        "tenant_id": tenant, "user_id": id, "session_id": session_id,
        "organization_id": "0", "login_scope": "TENANT", "iss": "sdkwork-iam-local",
    });
    (encode_unsigned_test_jwt(claims("auth")), encode_unsigned_test_jwt(claims("access")))
}

struct RecordingInjector(Arc<AtomicBool>);
impl DomainContextInjector for RecordingInjector {
    fn inject(&self, _: &mut Request<Body>, _: &sdkwork_web_core::WebRequestContext) {
        self.0.store(true, Ordering::SeqCst);
    }
}
#[async_trait]
impl WebRequestContextResolver for PolicyCache {
    async fn resolve_api_key(&self, _: &str) -> Result<WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        Err(sdkwork_web_core::WebFrameworkError::invalid_credentials("not an API key test"))
    }
    async fn resolve_dual_token(&self, _: &str, _: &str) -> Result<WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        Ok(principal())
    }
    async fn resolve_access_token(&self, _: &str) -> Result<WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        Err(sdkwork_web_core::WebFrameworkError::invalid_credentials("not a bootstrap test"))
    }
}

#[tokio::test]
async fn framework_admission_rejects_before_application_and_returns_problem_json() {
    let state = Arc::new(TestSource { result: Mutex::new(VecDeque::from([Ok(Some(app("PAUSED"))), Ok(Some(app("ACTIVE"))), Ok(Some(app("ACTIVE")))])), reads: AtomicUsize::new(0), delay: Duration::ZERO });
    let cache = PolicyCache::new(state, 900, 64);
    let hits = Arc::new(AtomicBool::new(false));
    let resolver = sdkwork_web_core::ValidatingDeployResolver::new(cache.clone(),
        sdkwork_api_cloud_gateway::deploy_app_admission::IamDeployCredentialValidator::new(vec!["sdkwork-iam-local".into()]));
    let framework = WebFramework::builder(resolver)
        .profile(sdkwork_web_core::WebRequestContextProfile {
            public_path_prefixes: vec!["/healthz".into()], open_api_prefixes: vec!["/open/v3/api".into()],
            ..Default::default()
        })
        .domain_injector(Arc::new(RecordingInjector(hits.clone())))
        .operation_admission(cache.clone(), vec!["sdkwork-iam-local".into()])
        .build();
    let handler_hits = hits.clone();
    let mut chain = WebCallInterceptorChain::standard();
    chain.push(sdkwork_web_core::StandardApiCallInterceptor::new(sdkwork_web_core::StandardApiCallInterceptorKind::ContextInjection));
    let layer = framework.layer().clone().with_call_chain(chain)
        .with_domain_injector(Arc::new(RecordingInjector(hits)));
    let router = sdkwork_web_axum::with_web_request_context(
        Router::new().route("/open/v3/api/example", axum::routing::get(move || {
            let hits = handler_hits.clone();
            async move { hits.store(true, Ordering::SeqCst); Response::new(Body::empty()) }
        })), layer);
    let (auth, access) = pair();
    let request = || Request::builder().uri("/open/v3/api/example")
        .header("authorization", format!("Bearer {auth}")).header("access-token", &access)
        .body(Body::empty()).expect("valid request");
    let response = router.clone().oneshot(request()).await.expect("framework response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(response.headers().get("content-type").and_then(|v| v.to_str().ok()), Some("application/problem+json"));
    let body = axum::body::to_bytes(response.into_body(), 16 * 1024).await.expect("error body").to_string();
    assert!(body.contains("\"code\":40301"));
    assert!(body.contains("\"traceId\":"));
    assert!(!hits.load(Ordering::SeqCst), "inactive never reaches context injection or handler");
    let _ = router.clone().oneshot(request()).await.expect("readiness response");
    assert!(matches!(cache.check("100001", "4150").await, Ok(_)));

    let paused_on_refresh = Arc::new(TestSource { result: Mutex::new(VecDeque::from([
        Ok(Some(app("ACTIVE"))), Err("source unavailable".into()), Err("source unavailable".into()),
    ])), reads: AtomicUsize::new(0), delay: Duration::ZERO });
    let fault_cache = PolicyCache::new(paused_on_refresh, 1, 64);
    let _ = fault_cache.check("100001", "4150").await;
    tokio::time::sleep(Duration::from_millis(1060)).await;
    let error = fault_cache.check("100001", "4150").await.expect_err("failed re-read cannot return ACTIVE");
    assert!(matches!(error, DeployAppError::Unavailable(_)));
    let _ = WebDeployAppPolicy::new(fault_cache.clone(), vec![]).authorize(&principal()).await;
}

#[tokio::test]
async fn cache_invalidation_discards_in_flight_reads_and_failures_are_never_served() {
    let src = source([Ok(Some(app("ACTIVE"))), Ok(Some(app("PAUSED")))]);
    src.delay = Duration::from_millis(25);
    let cache = PolicyCache::new(src, 900, 64);
    let invalidator = cache.invalidator();
    let stale = { let cache = cache.clone(); tokio::spawn(async move { cache.check("100001", "4150").await }) };
    tokio::time::sleep(Duration::from_millis(5)).await;
    invalidator.invalidate("100001", "4150");
    assert!(stale.await.expect("old reader").is_ok());
    assert_eq!(cache.check("100001", "4150").await, Ok(app("PAUSED")));
    let src = source([Err("db unavailable")]);
    let cache = PolicyCache::new(src, 900, 64);
    assert!(matches!(cache.check("100001", "4150").await, Err(DeployAppError::Unavailable(_))));
    assert!(matches!(cache.check("100001", "4150").await, Err(DeployAppError::Unavailable(_))));
}

#[tokio::test]
async fn periodic_expiry_refreshes_and_only_active_state_is_admitted() {
    let src = source([Ok(Some(app("ACTIVE"))), Ok(Some(app("PAUSED")))]);
    let cache = PolicyCache::new(src, 1, 64);
    assert_eq!(cache.check("100001", "4150").await, Ok(app("ACTIVE")));
    let (expire, listener) = cache.start_background();
    let ticked = Arc::new(tokio::sync::Notify::new());
    let task = cache.start_periodic(Duration::from_millis(50), ticked.clone());
    tokio::time::sleep(Duration::from_millis(1100)).await;
    ticked.notified().await;
    // The source read occurs between the periodic ticks; old ACTIVE expires before this read.
    let _ = (expire.abort(), listener.abort());
    task.abort(); task.await.ok();
    assert_eq!(src.reads.load(Ordering::SeqCst), 2);
    assert!(!cache.is_enabled(&app("PAUSED")));
    for status in ["", "DRAFT", "PAUSED", "ARCHIVED", "READY", "FAILED", "active", "ACTIVE "] {
        assert!(!cache.is_enabled(&app(status)), "status {status:?}");
    }
    assert!(cache.is_enabled(&app("ACTIVE")));
}
