//! In-process runtime/HTTP regression fixture. It signs test tokens using a
//! fixture-issued verifier; PostgreSQL key lookup and lifecycle storage require
//! their separate integration tests. Test requests exercise the real pipeline.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{
    DeployApplication, HttpMethod, HttpRoute, HttpRouteManifest, JwtVerifier, WebFrameworkError,
    WebRequestPrincipal,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::Notify;
use tower::ServiceExt;
const TENANT: &str = "100001";
const APP: &str = "4150";
const ISSUER: &str = "deploy-runtime-issuer";
const SECRET: &str = "deploy-runtime-fixture-secret";
const PATH: &str = "/app/v3/api/runtime-auth-fixture";

#[derive(Clone)]
struct FixtureJwt;
impl JwtVerifier for FixtureJwt {
    fn verify_and_decode_claims(
        &self,
        raw: &str,
    ) -> Result<BTreeMap<String, String>, WebFrameworkError> {
        sdkwork_web_core::HmacSha256JwtVerifier::new(SECRET).verify_and_decode_claims(raw)
    }
}
fn token(issuer: &str, kind: &str) -> String {
    sdkwork_web_core::encode_hs256_test_jwt_with_kid(
        SECRET,
        "fixture-key",
        json!({"token_type":kind,"token_version":1,"tenant_id":TENANT,"user_id":"42","session_id":"fixture-session","app_id":APP,"aud":APP,"login_scope":"TENANT","iss":issuer,"exp":4102444800_u64}),
    )
}
fn principal() -> WebRequestPrincipal {
    WebRequestPrincipal::builder()
        .tenant_id(TENANT)
        .organization_id(Some("0".into()))
        .login_scope(sdkwork_web_core::WebLoginScope::Tenant)
        .user_id("42")
        .session_id(Some("fixture-session".into()))
        .app_id(APP)
        .environment(sdkwork_web_core::WebEnvironment::Prod)
        .deployment_mode(sdkwork_web_core::WebDeploymentMode::Saas)
        .auth_level(sdkwork_web_core::WebAuthLevel::Password)
        .data_scope(vec!["tenant:100001".into()])
        .permission_scope(vec!["iam:self".into()])
        .subject_type(sdkwork_web_core::WebSubjectType::User)
        .verification_marker(Some(sdkwork_web_core::WebCredentialVerification::AppJwt))
        .build()
}
#[derive(Clone)]
struct FixtureProof(Arc<FixtureJwt>);
#[async_trait]
impl sdkwork_web_core::DeployAppCredentialValidator for FixtureProof {
    async fn validate_verified(
        &self,
        principal: &WebRequestPrincipal,
        auth: &str,
        access: &str,
    ) -> Result<(), WebFrameworkError> {
        let resolved = sdkwork_web_core::DeployVerificationCapability::resolve_authenticated_pair(
            self, auth, access,
        )
        .await?;
        if resolved.tenancy == principal.tenancy
            && resolved.subject == principal.subject
            && resolved.app == principal.app
        {
            Ok(())
        } else {
            Err(WebFrameworkError::invalid_credentials(
                "Credential binding mismatch",
            ))
        }
    }
}
#[async_trait]
impl sdkwork_web_core::DeployVerificationCapability for FixtureProof {
    async fn resolve_authenticated_pair(
        &self,
        auth: &str,
        access: &str,
    ) -> Result<WebRequestPrincipal, WebFrameworkError> {
        let check = |raw: &str, kind: &str| -> Result<(), WebFrameworkError> {
            let p = self.0.verify_and_decode_claims(raw)?;
            let fail = |name: &str| {
                Err(WebFrameworkError::invalid_credentials(format!(
                    "Invalid fixture proof {name}"
                )))
            };
            let tp = p.get("token_type").map(String::as_str);
            if tp != Some(kind) {
                return fail("type");
            }
            if p.get("iss").map(String::as_str) != Some(ISSUER) {
                return fail("issuer");
            }
            if p.get("tenant_id").map(String::as_str) != Some(TENANT)
                || p.get("app_id").map(String::as_str) != Some(APP)
            {
                return fail("app");
            }
            if p.get("session_id").map(String::as_str) != Some("fixture-session") {
                return fail("session");
            }
            if p.get("aud").map(String::as_str) != p.get("app_id").map(String::as_str) {
                return fail("audience");
            }
            if p.get("exp")
                .and_then(|x| x.parse::<u64>().ok())
                .is_none_or(|x| {
                    x <= std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs()
                })
            {
                return fail("exp");
            }
            if p.get("token_version").map(String::as_str) != Some("1") {
                return fail("version");
            }
            Ok(())
        };
        check(auth, "auth")?;
        check(access, "access")?;
        Ok(principal())
    }
}
#[async_trait]
impl sdkwork_web_core::DeployCredentialVerifier for FixtureProof {
    fn verifier_capability(
        &self,
    ) -> Option<Arc<dyn sdkwork_web_core::DeployVerificationCapability>> {
        Some(Arc::new(self.clone()))
    }
    async fn verify_deploy_pair(
        &self,
        _: &WebRequestPrincipal,
        _: &str,
        _: &str,
    ) -> Result<(), WebFrameworkError> {
        Err(WebFrameworkError::invalid_credentials(
            "The legacy raw-pair interface is not used by the verified deploy transport",
        ))
    }
}
struct Lifecycle(
    Notify,
    std::sync::Mutex<Result<AdmissionSnapshot, String>>,
    std::sync::atomic::AtomicUsize,
);
#[async_trait]
impl DeployAppSource for Lifecycle {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self.snapshot(TENANT, APP).await?.application)
    }
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        self.2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.0.notified().await;
        self.1.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}
fn own(state: Option<&str>) -> Arc<Lifecycle> {
    Arc::new(Lifecycle(
        Notify::new(),
        std::sync::Mutex::new(Ok(state
            .map(|s| AdmissionSnapshot {
                revision: 7,
                uuid: Some("fixture-projection".into()),
                application: Some(DeployApplication {
                    id: APP.into(),
                    tenant_id: TENANT.into(),
                    app_status: s.into(),
                }),
            })
            .unwrap_or(AdmissionSnapshot {
                revision: 0,
                uuid: None,
                application: None,
            }))),
        std::sync::atomic::AtomicUsize::new(0),
    ))
}
fn request(
    token_auth: Option<&str>,
    token_access: Option<&str>,
) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder()
        .uri(PATH)
        .header("host", "localhost");
    if let Some(a) = token_auth {
        b = b.header("authorization", format!("Bearer {a}"));
    }
    if let Some(a) = token_access {
        b = b.header("access-token", a);
    }
    b.body(axum::body::Body::empty()).unwrap()
}
async fn router(owner: Arc<Lifecycle>) -> (axum::Router, Arc<Lifecycle>) {
    let cache = PolicyCache::new(owner.clone(), 900, 64);
    let manifest = HttpRouteManifest::new(&[
        HttpRoute::new(
            HttpMethod::Get,
            PATH,
            "Runtime auth",
            "runtimeAuth.fixture",
            sdkwork_web_core::RouteAuth::DualToken,
        ),
        HttpRoute::new(
            HttpMethod::Get,
            "/app/v3/api/runtime-auth-public",
            "Runtime public",
            "runtimeAuth.fixture.public",
            sdkwork_web_core::RouteAuth::Public,
        ),
    ]);
    cache.with_routes(manifest.clone());
    let jwt = Arc::new(FixtureJwt);
    #[derive(Clone)]
    struct SignedIdentity(Arc<FixtureJwt>);
    impl sdkwork_web_core::DeployVerifier for SignedIdentity {}
    #[async_trait]
    impl sdkwork_web_core::DeployVerificationCapability for SignedIdentity {
        async fn resolve_authenticated_pair(
            &self,
            auth: &str,
            access: &str,
        ) -> Result<WebRequestPrincipal, WebFrameworkError> {
            sdkwork_web_core::DeployVerificationCapability::resolve_authenticated_pair(
                &FixtureProof(self.0.clone()),
                auth,
                access,
            )
            .await
        }
    }
    #[async_trait]
    impl sdkwork_web_core::WebRequestContextResolver for SignedIdentity {
        fn uses_verified_signatures(&self) -> bool {
            true
        }
        fn resolver_production_profile(&self) -> sdkwork_web_core::ResolverProductionProfile {
            sdkwork_web_core::ResolverProductionProfile::TenantBoundSaaS
        }
        fn jwt_production_claim_policy(
            &self,
        ) -> Option<sdkwork_web_core::JwtProductionClaimPolicy> {
            Some(sdkwork_web_core::JwtProductionClaimPolicy::saas_production(
                vec![ISSUER.into()],
                vec![APP.into()],
            ))
        }
        async fn resolve_api_key(&self, _: &str) -> Result<WebRequestPrincipal, WebFrameworkError> {
            Err(WebFrameworkError::invalid_credentials("unsupported"))
        }
        async fn resolve_access_token(
            &self,
            _: &str,
        ) -> Result<WebRequestPrincipal, WebFrameworkError> {
            Err(WebFrameworkError::invalid_credentials("unsupported"))
        }
        async fn resolve_dual_token(
            &self,
            auth: &str,
            access: &str,
        ) -> Result<WebRequestPrincipal, WebFrameworkError> {
            let mut p = sdkwork_web_core::DeployVerificationCapability::resolve_authenticated_pair(
                &FixtureProof(self.0.clone()),
                auth,
                access,
            )
            .await?;
            p.verification = Some(sdkwork_web_core::WebCredentialVerification::AppJwt);
            Ok(p)
        }
    }
    let resolver = Arc::new(SignedIdentity(jwt.clone()));
    let proof = Arc::new(FixtureProof(jwt));
    let concrete = Arc::clone(&cache);
    let policy: Arc<dyn sdkwork_web_core::DeployAppPolicy> = concrete;
    let framework = sdkwork_web_bootstrap::WebFramework::builder(resolver)
        .route_manifest(manifest)
        .authorization_policy(Arc::new(sdkwork_web_core::AllowAllAuthorizationPolicy))
        .credential_verifier(proof.clone())
        .operation_admission(policy, vec![ISSUER.into()])
        .build();
    let router = framework.mount_service_routes(axum::Router::new().route(
        PATH,
        axum::routing::get(|| async { axum::http::StatusCode::OK }),
    ));
    (
        sdkwork_web_axum::with_web_request_context(router, framework.layer),
        owner,
    )
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn builder_runtime_proves_signed_pair_then_checks_exact_status() {
    let owner = own(Some("ACTIVE"));
    let (app, owner) = router(owner.clone()).await;
    let (auth, access) = (token(ISSUER, "auth"), token(ISSUER, "access"));
    let (wrong, _) = (token("other-issuer", "auth"), token(ISSUER, "access"));
    for (a, b) in [
        (Some(wrong.as_str()), Some(access.as_str())),
        (Some(auth.as_str()), None),
        (None, Some(access.as_str())),
        (Some(auth.as_str()), Some(auth.as_str())),
        (Some(access.as_str()), Some(access.as_str())),
    ] {
        let r = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            app.clone().oneshot(request(a, b)),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!r.status().is_success());
    }
    assert_eq!(
        owner.2.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "Unverified requests must not touch lifecycle storage"
    );
    // Publish the exact fixture's lifecycle projection only once validation is done.
    owner.0.notify_one();
    owner.0.notify_one();
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        app.clone().oneshot(request(Some(&auth), Some(&access))),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(r.status(), axum::http::StatusCode::OK);
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        app.clone().oneshot(request(Some(&auth), Some(&access))),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(r.status(), axum::http::StatusCode::OK);
    assert_eq!(owner.2.load(std::sync::atomic::Ordering::Relaxed), 1);
}
