//! Local proof-bridge fixture, not a substitute for IAM-signed end-to-end authentication.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{
    encode_unsigned_test_jwt, DeployAppPolicy, DeployApplication, WebFrameworkError,
};
use std::sync::Arc;

#[derive(Clone)]
struct JwtResolver;
#[async_trait]
impl sdkwork_web_core::WebRequestContextResolver for JwtResolver {
    async fn resolve_api_key(
        &self,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, WebFrameworkError> {
        unreachable!()
    }
    async fn resolve_access_token(
        &self,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, WebFrameworkError> {
        unreachable!()
    }
    async fn resolve_dual_token(
        &self,
        _: &str,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, WebFrameworkError> {
        let mut principal = sdkwork_web_core::WebRequestPrincipal::builder()
            .tenant_id("100001")
            .app_id("4150")
            .user_id("42")
            .login_scope(sdkwork_web_core::WebLoginScope::Tenant)
            .session_id(Some("sid".into()))
            .build();
        principal.verification = Some(sdkwork_web_core::WebCredentialVerification::AppJwt);
        Ok(principal)
    }
}
struct Status(AdmissionSnapshot);
#[async_trait]
impl DeployAppSource for Status {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self.0.application.clone())
    }
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        Ok(self.0.clone())
    }
}
fn pair(kind_app: &str) -> (String, String) {
    let kind_app_auth = encode_unsigned_test_jwt(
        serde_json::json!({"tenant_id":"100001","user_id":"42","session_id":"sid","app_id":kind_app,"login_scope":"TENANT","token_type":"auth","token_version":1,"iss":"sdkwork-iam-local","aud":"4150","exp":"4102444800"}),
    );
    let kind_app_access = encode_unsigned_test_jwt(
        serde_json::json!({"tenant_id":"100001","user_id":"42","session_id":"sid","app_id":"4150","login_scope":"TENANT","token_type":"access","token_version":1,"iss":"sdkwork-iam-local","aud":kind_app,"exp":"4102444800"}),
    );
    (kind_app_auth, kind_app_access)
}
#[tokio::test]
async fn verified_auth_and_lifecycle_are_both_enforced_in_minimal_standard_chain() {
    let cache = PolicyCache::new(
            Arc::new(Status(AdmissionSnapshot {
                revision: version,
                uuid: Some("fixture".into()),
                application: Some(DeployApplication {
                    id: "4150".into(),
                    tenant_id: "100001".into(),
                    app_status: status.into(),
                }),
            })),
            900,
            64,
        );
    for (status, version, expect_ok) in
        [("ACTIVE", 1, true), ("PAUSED", 2, false), ("ACTIVE", 2, true)]
    {
        if version > 1 { cache.invalidator().invalidate("100001", "4150"); }
        let runtime = sdkwork_web_core::WebCallRuntime::new(sdkwork_web_core::ValidatingDeployResolver::new(JwtResolver))
            .with_profile(sdkwork_web_core::WebRequestContextProfile {
                public_path_prefixes: Vec::new(),
                ..Default::default()
            })
            .with_route_manifest(sdkwork_web_core::HttpRouteManifest::new(&[
                sdkwork_web_core::HttpRoute::new(
                    sdkwork_web_core::HttpMethod::Get,
                    "/app/v3/api/deploy-runtime-fixture",
                    "Fixture",
                    "fixture.retrieve",
                    sdkwork_web_core::RouteAuth::DualToken,
                ),
            ]))
            .with_security_policy(sdkwork_web_core::SecurityPolicy::default())
            .with_credential_verifier(Arc::new(
                sdkwork_iam_web_adapter::IamDeployPairValidator::new(vec![
                    "sdkwork-iam-local".into()
                ]),
            ));
        let chain = sdkwork_web_core::with_deploy_app_admission_for(
            sdkwork_web_core::WebCallInterceptorChain::standard(),
            sdkwork_web_core::WebDeployAppPolicy::new(
                Arc::new(sdkwork_web_core::DeployForwardAdapter(Arc::clone(&cache))),
                vec!["sdkwork-iam-local".into()],
            ),
            JwtResolver,
        );
        let (auth, access) = pair("4150");
        let mut request = axum::http::Request::builder()
            .method("GET")
            .uri("/app/v3/api/deploy-runtime-fixture")
            .header("authorization", format!("Bearer {auth}"))
            .header("access-token", access)
            .body(axum::body::Body::empty())
            .unwrap();
        let mut state = sdkwork_web_core::WebCallState::from_request(&request);
        let result = chain.before(&mut state, &mut request, &runtime).await;
        assert_eq!(result.is_ok(), expect_ok, "status {status} and version {version}");
        let (auth_cross, access_cross) = pair("4151");
        let mut bad = axum::http::Request::builder()
            .method("GET")
            .uri("/app/v3/api/deploy-runtime-fixture")
            .header("authorization", format!("Bearer {auth_cross}"))
            .header("access-token", access_cross)
            .body(axum::body::Body::empty())
            .unwrap();
        let mut unchecked = sdkwork_web_core::WebCallState::from_request(&bad);
        assert!(chain.before(&mut unchecked, &mut bad, &runtime).await.is_err());
    }
}
