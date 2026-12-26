#![allow(dead_code)]
use sdkwork_api_cloud_gateway::deploy_app_admission::PolicyCache;
use sdkwork_web_core::DeployAppPolicy;

#[test]
fn cache_arc_trait_checked_by_rustc() {
    fn needs_policy<T: DeployAppPolicy>() {}
    needs_policy::<PolicyCache>();
}
