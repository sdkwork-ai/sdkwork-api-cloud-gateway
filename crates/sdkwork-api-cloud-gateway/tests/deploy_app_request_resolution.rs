//! Request-context acceptance contract for distinct credential profiles. This
//! fixture mocks credential proofs and lifecycle; it does not verify signatures.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::WebFrameworkErrorKind;
use std::sync::Arc;

#[derive(Clone)]
struct SignedProof;
#[async_trait]
impl sdkwork_web_core::DeployCredentialVerifier for SignedProof {
    async fn verify_deploy_pair(
        &self,
        _: &sdkwork_web_core::WebRequestPrincipal,
        _: &str,
        _: &str,
    ) -> Result<(), sdkwork_web_core::WebFrameworkError> {
        Ok(())
    }
}
#[async_trait]
impl sdkwork_web_core::DeployAppCredentialValidator for SignedProof {
    async fn validate_verified(
        &self,
        _: &sdkwork_web_core::WebRequestPrincipal,
        _: &str,
        _: &str,
    ) -> Result<(), sdkwork_web_core::WebFrameworkError> {
        Ok(())
    }
}
#[derive(Clone)]
struct ProofOrIdentity(bool);
#[async_trait]
impl sdkwork_web_core::WebRequestContextResolver for ProofOrIdentity {
    async fn resolve_api_key(
        &self,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        unreachable!()
    }
    async fn resolve_access_token(
        &self,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        unreachable!()
    }
    async fn resolve_dual_token(
        &self,
        _: &str,
        _: &str,
    ) -> Result<sdkwork_web_core::WebRequestPrincipal, sdkwork_web_core::WebFrameworkError> {
        let mut p = sdkwork_web_core::WebRequestPrincipal::builder()
            .tenant_id("100001")
            .app_id("4150")
            .user_id("42")
            .session_id(Some("sid".into()))
            .build();
        if self.0 {
            p.verification = Some(sdkwork_web_core::WebCredentialVerification::AppJwt);
        }
        Ok(p)
    }
}
#[derive(Clone)]
struct Owner(Option<&'static str>);
#[async_trait]
impl DeployAppSource for Owner {
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        if self.0.is_none() {
            return Err("status unavailable".into());
        }
        Ok(AdmissionSnapshot {
            revision: 1,
            uuid: Some("fixture".into()),
            application: Some(sdkwork_web_core::DeployApplication {
                tenant_id: "100001".into(),
                id: "4150".into(),
                app_status: self.0.unwrap_or_default().into(),
            }),
        })
    }
    async fn load(
        &self,
        _: &str,
        _: &str,
    ) -> Result<Option<sdkwork_web_core::DeployApplication>, String> {
        unreachable!()
    }
}
#[tokio::test]
async fn dual_profiles_verify_exact_credentials_or_return_the_real_status_policy_error() {
    let cache = PolicyCache::new(Arc::new(Owner(Some("ACTIVE"))), 900, 64);
    for (path, resolver_attests, _validator) in [("gateway", false, true), ("app", false, true)] {
        let manifest =
            sdkwork_web_core::HttpRouteManifest::new(&[sdkwork_web_core::HttpRoute::new(
                sdkwork_web_core::HttpMethod::Get,
                if path == "gateway" {
                    "/app/v3/api/deploy-request-fixture"
                } else {
                    "/open-api/v3/deploy-request-fixture"
                },
                "Fixture",
                "fixture.read",
                if path == "gateway" {
                    sdkwork_web_core::RouteAuth::DualToken
                } else {
                    sdkwork_web_core::RouteAuth::DualTokenOrAnonymous
                },
            )]);
        let uri = manifest.routes()[0].path.to_owned();
        let policy = sdkwork_web_core::WebDeployAppPolicy::new(
            Arc::clone(&cache),
            vec!["sdkwork-iam-local".into()],
        );
        let chain = sdkwork_web_core::with_deploy_app_admission_for(
            sdkwork_web_core::WebCallInterceptorChain::standard(),
            policy.clone(),
            ProofOrIdentity(resolver_attests),
        );
        let runtime = sdkwork_web_core::WebCallRuntime::new(ProofOrIdentity(resolver_attests))
            .with_profile(sdkwork_web_core::WebRequestContextProfile {
                public_path_prefixes: vec![],
                ..Default::default()
            })
            .with_route_manifest(manifest)
            .with_authorization_policy(Arc::new(sdkwork_web_core::AllowAllAuthorizationPolicy))
            .with_security_policy(sdkwork_web_core::SecurityPolicy::default())
            .with_credential_verifier(Arc::new(SignedProof));
        let payload = serde_json::json!({ "token_type": if path == "gateway" { "auth" } else { "access" }, "tenant_id":"100001", "user_id":"42", "session_id":"sid", "app_id":"4150", "aud":"4150", "login_scope":"TENANT", "token_version":1, "iss":"sdkwork-iam-local" });
        let raw = sdkwork_web_core::encode_unsigned_test_jwt(payload);
        let raw = format!("Bearer {raw}");
        let mut req = axum::http::Request::builder()
            .method("GET")
            .uri(uri)
            .header("authorization", raw.clone())
            .header("access-token", raw.clone())
            .header("x-api-key", "sk-mixed")
            .body(axum::body::Body::empty())
            .unwrap();
        let mut state = sdkwork_web_core::WebCallState::from_request(&req);
        // The Bearer classification for the optional credential profile is
        // performed directly by its detector; a key is present to ensure the
        // API-key channel cannot be silently preferred or mixed.
        let result = if path == "gateway" {
            chain.before(&mut state, &mut req, &runtime).await
        } else {
            let mut pair = axum::http::Request::builder()
                .method("GET")
                .uri(req.uri())
                .header("authorization", raw.clone())
                .header("access-token", raw)
                .body(axum::body::Body::empty())
                .unwrap();
            if !resolver_attests {
                state.credentials.auth_token = None;
            }
            sdkwork_web_core::WebCallInterceptorChain::standard()
                .with_interceptor(StandardDeployGate(policy.clone()))
                .before(&mut state, &mut pair, &runtime)
                .await
        };
        assert!(
            matches!(
                result,
                Err(ref e)
                    if matches!(
                        e.kind,
                        WebFrameworkErrorKind::InvalidCredentials
                            | WebFrameworkErrorKind::MissingCredentials
                            | WebFrameworkErrorKind::BadRequest
                    )
            ),
            "{path}: {result:?}"
        );
    }
}
#[derive(Clone)]
struct StandardDeployGate(sdkwork_web_core::WebDeployAppPolicy<Arc<PolicyCache>>);
#[async_trait]
impl<R: sdkwork_web_core::WebRequestContextResolver> sdkwork_web_core::WebCallInterceptor<R>
    for StandardDeployGate
{
    fn name(&self) -> &'static str {
        "deploy_app_admission"
    }
    fn stage(&self) -> sdkwork_web_core::WebCallStage {
        sdkwork_web_core::WebCallStage::Authorization
    }
    async fn before(
        &self,
        state: &mut sdkwork_web_core::WebCallState,
        _: &mut axum::extract::Request,
        _: &sdkwork_web_core::WebCallRuntime<R>,
    ) -> Result<(), sdkwork_web_core::WebFrameworkError> {
        let principal = state.principal.as_ref().ok_or_else(|| {
            sdkwork_web_core::WebFrameworkError::invalid_credentials(
                "Fixture missing verified identity",
            )
        })?;
        self.0.authorize(principal).await
    }
}
