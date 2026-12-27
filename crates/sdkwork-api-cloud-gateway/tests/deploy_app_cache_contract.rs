//! Pure gateway cache contract probes; no service, production host, or deployment.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{DeployAppPolicy as _, DeployApplication, WebRequestPrincipal};
use std::sync::Arc;

struct SnapshotSource(AdmissionSnapshot);
#[async_trait]
impl DeployAppSource for SnapshotSource {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self.0.application.clone())
    }
}

#[tokio::test]
async fn typed_admission_is_fail_closed_for_an_empty_application_binding() {
    let cache = PolicyCache::new(
        Arc::new(SnapshotSource(AdmissionSnapshot {
            application: Some(DeployApplication {
                id: String::new(),
                tenant_id: String::new(),
                app_status: "ACTIVE".into(),
            }),
            revision: 1,
            uuid: Some("unused-test-uuid".into()),
        })),
        900,
        64,
    );
    let principal = WebRequestPrincipal::builder().build();
    assert!(cache.check_request(&principal, None).await.is_err());
}
