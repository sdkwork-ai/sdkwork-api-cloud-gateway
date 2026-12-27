//! In-process Axum requests through the real WebFramework builder and HTTP
//! middleware. The signed pair uses the framework HS256 test keys, not a
//! running IAM server; Deploy's status provider is simulated.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{DeployApplication, HttpMethod, HttpRoute, HttpRouteManifest, RouteAuth};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;

const TENANT: &str = "100001";
const APP: &str = "4150";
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
    serde_json::json!({"token_type":kind,"token_version":1,"tenant_id":TENANT,"user_id":"42","session_id":"sid",
      "app_id":app,"aud":app,"login_scope":"TENANT","iss":"fixture-issuer","exp":4102444800_u64})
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
    let secret = "local-gateway-gate-fixture-secret";
    let verifier = Arc::new(sdkwork_web_core::HmacSha256JwtVerifier::new(secret));
    let resolver = sdkwork_web_core::WebRequestParserResolver::new(
        sdkwork_web_core::VerifyingAuthTokenParser::new(verifier.clone()),
        sdkwork_web_core::VerifyingAccessTokenParser::new(verifier),
        sdkwork_web_core::DefaultApiKeyParser,
        sdkwork_web_core::DisabledApiKeyLookupService,
    );
    use sdkwork_web_core::{DeployCredentialVerifier, WebFrameworkError, WebRequestPrincipal};
    #[derive(Clone)]
    struct TestProof;
    #[async_trait]
    impl sdkwork_web_core::DeployAppCredentialValidator for TestProof {
        async fn validate_verified(
            &self,
            principal: &WebRequestPrincipal,
            raw_auth: &str,
            raw_access: &str,
        ) -> Result<(), WebFrameworkError> {
            sdkwork_iam_web_adapter::validated_deploy_credential(raw_auth, raw_access, principal)
                .map_err(WebFrameworkError::invalid_credentials)?;
            Ok(())
        }
    }
    #[async_trait]
    impl DeployCredentialVerifier for TestProof {
        async fn verify_deploy_pair(
            &self,
            _: &WebRequestPrincipal,
            _: &str,
            _: &str,
        ) -> Result<(), WebFrameworkError> {
            Ok(())
        }
    }
    let layer = sdkwork_web_bootstrap::WebFramework::builder(resolver)
        .route_manifest(manifest)
        .authorization_policy(Arc::new(sdkwork_web_core::AllowAllAuthorizationPolicy))
        .deploy_credential_validator(TestProof)
        .credential_verifier(TestProof)
        .operation_admission(
            Arc::clone(&cache) as Arc<dyn sdkwork_web_core::DeployAppPolicy>,
            vec!["fixture-issuer".into()],
        )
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
    let secret = "local-gateway-gate-fixture-secret";
    let (auth, access) = signed_pair(secret, APP);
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
