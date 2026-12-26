//! Isolated Redis fixture; test URL selected explicitly, never production hosts.
use sdkwork_api_cloud_gateway::deploy_app_admission::{PolicyCache, AdmissionSnapshot, DeployAppSource};
use sdkwork_api_cloud_gateway::deploy_app_refresh::{RedisRefreshBackend, RefreshBackend, LeaseKey};
use sdkwork_web_core::DeployApplication;
use sdkwork_web_core::DeployAppPolicy as _;
use async_trait::async_trait;
use std::{sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}, time::Duration};
const TENANT: &str = "100001";
const APP: &str = "4150";
fn snapshot(status: &str, version: i64) -> AdmissionSnapshot {
    AdmissionSnapshot { revision: version, uuid: Some(format!("uuid-{version}")),
        application: Some(DeployApplication { id: APP.into(), tenant_id: TENANT.into(), app_status: status.into() }) }
}
struct Source { value: Mutex<AdmissionSnapshot>, reads: AtomicUsize }
impl Source {
    fn new() -> Arc<Self> { Arc::new(Self { value: snapshot("ACTIVE", 1).into(), reads: 0.into() }) }
    fn change(&self, status: &str) { let mut v = self.value.lock().unwrap(); *v = snapshot(status, v.revision + 1); }
}
#[async_trait]
impl DeployAppSource for Source {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> { self.snapshot(TENANT, APP).await.map(|s| s.application) }
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> { self.reads.fetch_add(1, Ordering::SeqCst); Ok(self.value.lock().unwrap().clone()) }
}
fn url() -> Option<String> { std::env::var("SDKWORK_DEPLOY_REDIS_TEST_URL").ok().filter(|s| !s.is_empty()) }
async fn redis(url: &str, env: &str) -> (RedisRefreshBackend, PolicyCache, PolicyCache, Arc<Source>) {
    let b = RedisRefreshBackend::connect(url, env).await.unwrap();
    b.invalidate(TENANT, APP).await.unwrap();
    let owner = Source::new();
    let a = PolicyCache::new(owner.clone(), 900, 64).clone_with_redis(env, url).await.unwrap();
    let other = PolicyCache::new(owner.clone(), 900, 64).clone_with_redis(env, url).await.unwrap();
    (b, a, other, owner)
}
#[tokio::test]
async fn replicas_share_redis_hit_l1_and_observe_invalidation_then_recover() {
    let Some(url) = url() else { eprintln!("skipped: SDKWORK_DEPLOY_REDIS_TEST_URL not selected"); return; };
    let (b, a, other, owner) = redis(&url, "deploy-admission-ci").await;
    assert_eq!(a.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    assert_eq!(owner.reads.load(Ordering::SeqCst), 1);
    assert_eq!(other.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    assert_eq!(owner.reads.load(Ordering::SeqCst), 1, "second replica read L2 not owner");
    owner.change("PAUSED");
    a.invalidator().invalidate_shared(TENANT, APP).await.unwrap();
    assert_eq!(other.check(TENANT, APP).await.unwrap().app_status, "PAUSED", "only b had an L1 hit");
    assert_eq!(owner.reads.load(Ordering::SeqCst), 2, "b saw shared invalidation without a cold owner read");
    assert_eq!(a.check(TENANT, APP).await.unwrap().app_status, "PAUSED");
    assert_eq!(owner.reads.load(Ordering::SeqCst), 3);
    assert_eq!(other.check(TENANT, APP).await.unwrap().app_status, "PAUSED");
    assert_eq!(owner.reads.load(Ordering::SeqCst), 3, "third call is an L1 hit");
    owner.change("ACTIVE");
    a.invalidator().invalidate_shared(TENANT, APP).await.unwrap();
    assert_eq!(other.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    assert_eq!(owner.reads.load(Ordering::SeqCst), 4);
    b.invalidate(TENANT, APP).await.unwrap();
}
#[tokio::test]
async fn old_lease_cannot_publish_after_invalidation_and_ttls_fail_closed() {
    let Some(url) = url() else { eprintln!("skipped: SDKWORK_DEPLOY_REDIS_TEST_URL not selected"); return; };
    let (b, a, _, owner) = redis(&url, "deploy-admission-ci-lease").await;
    let ticket = b.acquire_lease(TENANT, APP, 10_000).await.unwrap().unwrap();
    let key = LeaseKey { tenant: TENANT, app: APP, owner: &ticket };
    b.invalidate(TENANT, APP).await.unwrap();
    assert!(!b.publish(key, &snapshot("ACTIVE", 1), 300).await.unwrap());
    assert!(matches!(a.check(TENANT, APP).await, Ok(ref value) if value.app_status == "ACTIVE"));
    assert_eq!(owner.reads.load(Ordering::SeqCst), 1, "invalidated stale lease did not resurrcet");
    a.invalidator().invalidate_shared(TENANT, APP).await.unwrap();
    assert!(matches!(a.check(TENANT, APP).await, Err(sdkwork_web_core::DeployAppError::NotFound)), "invalid source missing must not preserve ACTIVE");
    owner.change("DRAFT");
    a.invalidator().invalidate_shared(TENANT, APP).await.unwrap();
    assert_eq!(a.check(TENANT, APP).await.unwrap().app_status, "DRAFT");
    let started = std::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(320)).await;
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert!(b.read(TENANT, APP, 10_000).await.unwrap().is_none());
    assert!(matches!(a.check(TENANT, APP).await, Err(sdkwork_web_core::DeployAppError::NotFound)));
    a.invalidator().invalidate_shared(TENANT, APP).await.unwrap();
}
