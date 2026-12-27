//! Direct authenticated-stage matrix. Resolver proof is mocked here; crypto and
//! issuer checks require the signed IAM session fixture, not this test alone.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{encode_unsigned_test_jwt, DeployApplication, WebFrameworkErrorKind};
use std::sync::{Arc, Mutex};
pub const TENANT: &str = "100001";
pub const APP: &str = "4150";
fn snapshot(status: Option<&str>) -> AdmissionSnapshot {
    AdmissionSnapshot {
        revision: if status.is_some() { 1 } else { 0 },
        uuid: Some("fixture".into()),
        application: status.map(|s| DeployApplication {
            id: APP.into(),
            tenant_id: TENANT.into(),
            app_status: s.into(),
        }),
    }
}
struct Owner(Mutex<Result<AdmissionSnapshot, String>>);
#[async_trait]
impl DeployAppSource for Owner {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self.snapshot(TENANT, APP).await?.application)
    }
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        self.0.lock().unwrap().clone()
    }
}
fn claims(app: &str, access: bool) -> serde_json::Value {
    serde_json::json!({"token_type":if access {"access"} else {"auth"}, "tenant_id":TENANT,"user_id":"42","session_id":"sid",
        "app_id":app,"aud":APP,"login_scope":"TENANT","token_version":1,"iss":"sdkwork-iam-local","exp":4102444800_i64})
}
fn pair() -> (String, String) {
    (
        encode_unsigned_test_jwt(claims(APP, false)),
        encode_unsigned_test_jwt(claims(APP, true)),
    )
}
#[derive(Clone)]
struct Resolver;
#[async_trait]
impl sdkwork_web_core::WebRequestContextResolver for Resolver {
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
        Ok(self.resolve_dual_token(raw, "").await?)
    }
    async fn resolve_access_token(
        &self,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
            "test rejected access-only",
        ))
    }
    async fn resolve_dual_token(
        &self,
        a: &str,
        b: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        let av = sdkwork_web_core::decode_jwt_observations(a).ok();
        let bv = sdkwork_web_core::decode_jwt_observations(b).ok();
        let (Some(av), Some(bv)) = (av, bv) else {
            return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                "malformed test JWT",
            ));
        };
        if av.get("token_type").and_then(|x| x.as_str()) != Some("auth")
            || bv.get("token_type").and_then(|x| x.as_str()) != Some("access")
            || av.get("tenant_id") != bv.get("tenant_id")
            || av.get("app_id").and_then(|x| x.as_str()) != Some(APP)
            || bv.get("app_id").and_then(|x| x.as_str()) != Some(APP)
        {
            return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials(
                "bad pair",
            ));
        }
        Ok(sdkwork_web_core::WebRequestPrincipal::builder()
            .tenant_id(TENANT)
            .organization_id(Some("0".into()))
            .login_scope(sdkwork_web_core::WebLoginScope::Tenant)
            .app_id(APP)
            .user_id("42")
            .session_id(Some("sid".into()))
            .verification_marker(Some(sdkwork_web_core::WebCredentialVerification::AppJwt))
            .build())
    }
}
#[derive(Clone)]
struct Proof;
#[async_trait]
impl sdkwork_web_core::DeployVerificationCapability for Proof {
    async fn resolve_authenticated_pair(
        &self,
        auth: &str,
        access: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        sdkwork_web_core::WebRequestContextResolver::resolve_dual_token(&Resolver, auth, access)
            .await
    }
}
#[async_trait]
impl sdkwork_web_core::DeployCredentialVerifier for Proof {
    fn verifier_capability(
        &self,
    ) -> Option<Arc<dyn sdkwork_web_core::DeployVerificationCapability>> {
        Some(Arc::new(self.clone()))
    }
    async fn verify_deploy_pair(
        &self,
        p: &sdkwork_web_core::WebRequestPrincipal,
        a: &str,
        b: &str,
    ) -> Result<(), sdkwork_web_core::WebFrameworkError> {
        sdkwork_web_core::DeployAppCredentialValidator::validate_verified(self, p, a, b).await
    }
}
#[async_trait]
impl sdkwork_web_core::DeployAppCredentialValidator for Proof {
    async fn validate_verified(
        &self,
        p: &sdkwork_web_core::WebRequestPrincipal,
        a: &str,
        b: &str,
    ) -> Result<(), sdkwork_web_core::WebFrameworkError> {
        sdkwork_iam_web_adapter::validated_deploy_credential(a, b, p)
            .map_err(sdkwork_web_core::WebFrameworkError::invalid_credentials)?;
        Ok(())
    }
}
#[tokio::test]
async fn auth_failures_do_not_issue_status_queries_and_inactive_or_unavailable_returns_real_framework_error(
) {
    let owner = Arc::new(Owner(Mutex::new(Ok(snapshot(Some("ACTIVE"))))));
    let cache = PolicyCache::new(owner.clone(), 900, 64);
    let runtime = sdkwork_web_core::WebCallRuntime::new(Resolver)
        .with_profile(sdkwork_web_core::WebRequestContextProfile {
            public_path_prefixes: vec![],
            ..Default::default()
        })
        .with_route_manifest(sdkwork_web_core::HttpRouteManifest::new(&[
            sdkwork_web_core::HttpRoute::new(
                sdkwork_web_core::HttpMethod::Get,
                "/app/v3/api/deploy-protocol-fixture",
                "Fixture",
                "fixture.read",
                sdkwork_web_core::RouteAuth::DualToken,
            ),
        ]))
        .with_security_policy(sdkwork_web_core::SecurityPolicy::default())
        .with_credential_verifier(Arc::new(Proof))
        .with_credential_validator(Arc::new(Proof));
    let chain = sdkwork_web_core::with_deploy_app_admission_for(
        sdkwork_web_core::WebCallInterceptorChain::standard(),
        sdkwork_web_core::WebDeployAppPolicy::new(
            Arc::clone(&cache),
            vec!["sdkwork-iam-local".into()],
        ),
        Resolver,
    );
    let run = async |a: String, b: String| {
        let mut req = axum::http::Request::builder()
            .method("GET")
            .uri("/app/v3/api/deploy-protocol-fixture")
            .header("authorization", format!("Bearer {a}"))
            .header("access-token", b)
            .body(axum::body::Body::empty())
            .unwrap();
        let mut state = sdkwork_web_core::WebCallState::from_request(&req);
        chain.before(&mut state, &mut req, &runtime).await
    };
    let (a, b) = pair();
    let reversed = {
        let mut v = claims(APP, true);
        v["token_type"] = "access".into();
        encode_unsigned_test_jwt(v)
    };
    let (other, _) = {
        let v = claims("4151", false);
        (encode_unsigned_test_jwt(v), b.clone())
    };
    for (x, y) in [
        ("".into(), b.clone()),
        (a.clone(), "".into()),
        (b.clone(), a.clone()),
        (other, b.clone()),
        (a.clone(), "tenant_id=100001".into()),
        (reversed, a.clone()),
    ] {
        let outcome = run(x, y).await;
        if !matches!(outcome,Err(ref e) if matches!(e.kind, WebFrameworkErrorKind::InvalidCredentials | WebFrameworkErrorKind::MissingCredentials) && e.status()==axum::http::StatusCode::UNAUTHORIZED)
        {
            panic!("invalid, partial or missing credential channels must have an HTTP 401 status: {outcome:?}");
        }
    }
    // The last row uses a fresh token to confirm it fails before any cache load.
    let _ = run(a.clone(), b.clone()).await;
    *owner.0.lock().unwrap() = Err("owner unavailable".into());
    cache.invalidator().invalidate(TENANT, APP);
    let unavailable = run(a.clone(), b.clone()).await;
    assert!(
        matches!(unavailable,Err(ref e) if e.kind==WebFrameworkErrorKind::DependencyUnavailable && e.status()==axum::http::StatusCode::SERVICE_UNAVAILABLE && e.reason.as_deref()==Some("deploy-app-status-unavailable")),
        "owner outage response: {unavailable:?}"
    );
    *owner.0.lock().unwrap() = Ok(snapshot(Some("PAUSED")));
    cache.invalidator().invalidate(TENANT, APP);
    let paused = run(a.clone(), b.clone()).await;
    assert!(
        matches!(paused,Err(ref e) if e.kind==WebFrameworkErrorKind::Forbidden && e.status()==axum::http::StatusCode::FORBIDDEN),
        "PAUSED must reject with an authorization refusal: {paused:?}"
    );
    *owner.0.lock().unwrap() = Ok(snapshot(Some("ACTIVE")));
    cache.invalidator().invalidate(TENANT, APP);
    let recovered = run(a.clone(), b.clone()).await;
    assert!(recovered.is_ok(), "ACTIVE must be restored: {recovered:?}");
}
