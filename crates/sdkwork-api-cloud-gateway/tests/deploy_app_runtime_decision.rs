//! Lifecycle admission decision fixture. Authentication proof is covered by the
//! signed-pair suites; this test verifies the policy verdict for every state.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{
    DeployApplication, WebDeployAppPolicy, WebFrameworkErrorKind, WebRequestPrincipal,
};
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc, Mutex,
};

const TENANT: &str = "100001";
const APP: &str = "4150";

struct Status {
    status: Mutex<Result<String, String>>,
    revision: AtomicI64,
}
impl Status {
    fn new(status: &str) -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(Ok(status.into())),
            revision: AtomicI64::new(1),
        })
    }
    fn set(&self, status: &str) {
        *self.status.lock().unwrap() = Ok(status.into());
        self.revision.fetch_add(1, Ordering::SeqCst);
    }
    fn fail(&self, message: &str) {
        *self.status.lock().unwrap() = Err(message.into());
    }
}
#[async_trait]
impl DeployAppSource for Status {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self.snapshot(TENANT, APP).await?.application)
    }
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        let status = self.status.lock().unwrap().clone()?;
        Ok(AdmissionSnapshot {
            revision: self.revision.load(Ordering::SeqCst),
            uuid: Some(format!("fixture-{}", self.revision.load(Ordering::SeqCst))),
            application: Some(DeployApplication {
                id: APP.into(),
                tenant_id: TENANT.into(),
                app_status: status,
            }),
        })
    }
}
fn principal() -> WebRequestPrincipal {
    WebRequestPrincipal::builder()
        .tenant_id(TENANT)
        .organization_id(Some("0".into()))
        .login_scope(sdkwork_web_core::WebLoginScope::Tenant)
        .app_id(APP)
        .user_id("42")
        .session_id(Some("sid".into()))
        .verification_marker(Some(sdkwork_web_core::WebCredentialVerification::AppJwt))
        .build()
}
#[tokio::test]
async fn verified_auth_and_lifecycle_are_both_enforced_in_minimal_standard_chain() {
    let owner = Status::new("ACTIVE");
    let cache = PolicyCache::new(owner.clone(), 900, 64);
    let policy = WebDeployAppPolicy::new(Arc::clone(&cache), vec!["sdkwork-iam-local".into()]);
    let principal = principal();
    assert!(policy.authorize(&principal).await.is_ok());
    for status in ["DRAFT", "PAUSED", "ARCHIVED"] {
        owner.set(status);
        cache.invalidator().invalidate(TENANT, APP);
        let rejected = policy.authorize(&principal).await.unwrap_err();
        assert_eq!(rejected.kind, WebFrameworkErrorKind::Forbidden, "{status}");
        assert_eq!(rejected.reason.as_deref(), Some("deploy-app-inactive"));
    }
    owner.set("ACTIVE");
    cache.invalidator().invalidate(TENANT, APP);
    assert!(policy.authorize(&principal).await.is_ok());
    owner.set("PAUSED");
    owner.fail("owner unavailable");
    cache.invalidator().invalidate(TENANT, APP);
    let unavailable = policy.authorize(&principal).await.unwrap_err();
    assert_eq!(
        unavailable.kind,
        WebFrameworkErrorKind::DependencyUnavailable
    );
    assert_eq!(
        unavailable.reason.as_deref(),
        Some("deploy-app-status-unavailable")
    );
}
