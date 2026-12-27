//! Verify native framework response mapping for cached lifecycle outcomes.
//! This is not an authenticated request test; see deploy_app_http.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{DeployAppError, DeployAppPolicy, DeployApplication};
use std::sync::Arc;

struct Owner(Result<Option<&'static str>, String>);
#[async_trait]
impl DeployAppSource for Owner {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self.snapshot("100001", "4150").await?.application)
    }
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        let status = self.0.clone()?;
        Ok(AdmissionSnapshot {
            application: status.map(|status| DeployApplication {
                id: "4150".into(),
                tenant_id: "100001".into(),
                app_status: status.into(),
            }),
            revision: status.map_or(0, |_| 1),
            uuid: status.map(|_| "fixture-uuid".into()),
        })
    }
}
#[tokio::test]
async fn lifecycle_policy_errors_keep_native_problem_status_codes() {
    for (status, expect) in [
        (None, 403),
        (Some("DRAFT"), 403),
        (Some("PAUSED"), 403),
        (Some("ARCHIVED"), 403),
        (Some("ACTIVE"), 200),
    ] {
        let cache = PolicyCache::new(Arc::new(Owner(Ok(status))), 900, 64);
        let result = cache.check("100001", "4150").await;
        let forbidden = |expected: i64| {
            let error = sdkwork_web_core::WebFrameworkError::forbidden("Deploy app unavailable");
            let correlation = sdkwork_web_core::ProblemCorrelation::default();
            let response = sdkwork_web_core::problem_response(&error, correlation);
            assert_eq!(response.status().as_u16(), 403);
            assert_eq!(
                response.headers()["content-type"],
                "application/problem+json"
            );
            (response, expected)
        };
        match result {
            Ok(app) => {
                assert_eq!(
                    app.app_status,
                    status.unwrap_or_default(),
                    "versioned source status"
                );
                if cache.is_enabled(&app) {
                    assert_eq!(expect, 200);
                } else {
                    let (response, _) = forbidden(expect);
                    let body = axum::body::to_bytes(response.into_body(), 8192)
                        .await
                        .unwrap();
                    let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(problem["code"], 40301);
                    assert_eq!(problem["status"], 403);
                }
            }
            Err(DeployAppError::NotFound) | Err(DeployAppError::Unavailable(_)) => {
                let (response, expected) = forbidden(expect);
                assert_eq!(response.status().as_u16(), expected as u16);
                let body = axum::body::to_bytes(response.into_body(), 8192)
                    .await
                    .unwrap();
                let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(problem["code"], 40301);
                assert_eq!(problem["status"], 403);
            }
        }
    }
    let cache = PolicyCache::new(Arc::new(Owner(Err("fixture outage".into()))), 900, 64);
    let Err(DeployAppError::Unavailable(_)) = cache.check("100001", "4150").await else {
        panic!("owner error must fail closed")
    };
    let error =
        sdkwork_web_core::WebFrameworkError::dependency_unavailable("Deploy status unavailable");
    let response =
        sdkwork_web_core::problem_response(&error, sdkwork_web_core::ProblemCorrelation::default());
    assert_eq!(response.status().as_u16(), 503);
    assert_eq!(
        response.headers()["content-type"],
        "application/problem+json"
    );
    let body = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["code"], 50301);
    assert_eq!(body["status"], 503);
}
