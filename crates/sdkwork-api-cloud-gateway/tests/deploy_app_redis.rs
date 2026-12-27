//! Explicit, isolated Redis fixture. A missing test URL is a failed placeholder,
//! not a passed test. Inspect `redis_contract_enforced` to run the live cases.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_api_cloud_gateway::deploy_app_refresh::LeaseKey;
use sdkwork_web_core::{DeployAppError, DeployAppPolicy as _, DeployApplication};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
const TENANT: &str = "100001";
const APP: &str = "4150";
fn snapshot(status: &str, version: i64) -> AdmissionSnapshot {
    AdmissionSnapshot {
        revision: version,
        uuid: Some(format!("uuid-{version}")),
        application: Some(DeployApplication {
            id: APP.into(),
            tenant_id: TENANT.into(),
            app_status: status.into(),
        }),
    }
}
fn valid_source_snapshot(status: &str, version: i64) -> AdmissionSnapshot {
    let mut snapshot = snapshot(status, version);
    snapshot.uuid = Some(format!("source-1-{:032X}", 1));
    snapshot
}
struct Source {
    value: Mutex<Option<AdmissionSnapshot>>,
    reads: Mutex<Result<usize, String>>,
}
impl Source {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(Some(valid_source_snapshot("ACTIVE", 1))),
            reads: Mutex::new(Ok(0)),
        })
    }
    fn change(&self, status: &str) {
        let mut v = self.value.lock().unwrap();
        let mut current = v.as_ref().expect("fixture origin present").clone();
        current.application.as_mut().unwrap().app_status = status.into();
        // Remove the transition-only source serial. DeployRepository derives a
        // fresh generated UUID on metadata updates; a cache lease fill is not an
        // owner update and must not masquerade as a new application identity.
        current.uuid = Some("application-uuid".into());
        *v = Some(current);
    }
}
struct UnavailableSource;
#[async_trait]
impl DeployAppSource for UnavailableSource {
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        Err("reader role does not have an owner lookup".into())
    }
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Err("reader role does not have an owner lookup".into())
    }
}
#[async_trait]
impl DeployAppSource for Source {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self
            .value
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|s| s.application.clone()))
    }
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        let mut reads = self.reads.lock().unwrap();
        let count = reads.as_mut().map_err(|s| s.to_owned())?;
        *count += 1;
        Ok(self
            .value
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(AdmissionSnapshot {
                revision: 0,
                uuid: None,
                application: None,
            }))
    }
}
fn url() -> String {
    std::env::var("SDKWORK_DEPLOY_REDIS_TEST_URL")
        .expect("explicit isolated Redis test URL required")
}
async fn fixture(environment: &str) -> (Arc<PolicyCache>, Arc<PolicyCache>, Arc<Source>) {
    let owner = Source::new();
    let a = PolicyCache::new(owner.clone(), 900, 64)
        .clone_with_redis(environment, &url())
        .await
        .unwrap();
    // This process, not the peer, owns the application source. The peer can
    // only admit requests by reading the shared Redis cache.
    let b = PolicyCache::new(Arc::new(UnavailableSource), 900, 64)
        .clone_with_redis(environment, &url())
        .await
        .unwrap();
    (a, b, owner)
}
#[tokio::test]
#[ignore = "explicit private redis fixture; run redis_contract_enforced"]
async fn replicas_share_redis_hit_l1_and_observe_invalidation_then_recover() {
    let (a, other, owner) = fixture("deploy-admission-ci").await;
    a.invalidator().shared_clear().await.unwrap();
    a.invalidator().repopulate(TENANT, APP).await;
    // The owner publishes on mutation; subsequent admission reads warm Redis
    // without re-querying its private source.
    assert_eq!(owner.reads.lock().unwrap().clone().unwrap(), 2);
    assert_eq!(a.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    assert_eq!(
        owner.reads.lock().unwrap().clone().unwrap(),
        2,
        "valid redis hit does not touch the source"
    );
    assert_eq!(other.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    assert_eq!(
        owner.reads.lock().unwrap().clone().unwrap(),
        2,
        "second replica read L2 not owner"
    );
    owner.change("PAUSED");
    a.invalidate_shared(TENANT, APP).await.unwrap();
    other.invalidator().invalidate(TENANT, APP);
    assert!(
        other.check(TENANT, APP).await.is_err(),
        "reader does not fall back to owner after invalidation"
    );
    // A reader is fail-closed after DEL and must never call its own source.
    // This assertion runs only in the injected owner session below.
    a.invalidator().repopulate(TENANT, APP).await;
    assert_eq!(
        other.check(TENANT, APP).await.unwrap().app_status,
        "PAUSED",
        "b invalidated, reads shared state"
    );
    assert_eq!(
        owner.reads.lock().unwrap().clone().unwrap(),
        4,
        "owner refresh and reader fallback each read only their authorized source"
    );
    assert_eq!(a.check(TENANT, APP).await.unwrap().app_status, "PAUSED");
    assert_eq!(owner.reads.lock().unwrap().clone().unwrap(), 4);
    assert_eq!(other.check(TENANT, APP).await.unwrap().app_status, "PAUSED");
    assert_eq!(
        owner.reads.lock().unwrap().clone().unwrap(),
        4,
        "hot L1 hit"
    );
    *owner.reads.lock().unwrap() = Ok(5);
    owner.change("ACTIVE");
    a.invalidate_shared(TENANT, APP).await.unwrap();
    other.invalidator().invalidate(TENANT, APP);
    assert!(
        other.check(TENANT, APP).await.is_err(),
        "reader must re-read the authoritative generation after invalidation"
    );
    a.invalidator().repopulate(TENANT, APP).await;
    assert_eq!(other.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    assert_eq!(owner.reads.lock().unwrap().clone().unwrap(), 5);
    a.invalidate_shared(TENANT, APP).await.unwrap();
}
#[tokio::test]
#[ignore = "explicit private redis fixture; run redis_contract_enforced"]
async fn old_lease_cannot_publish_after_invalidation_and_ttls_fail_closed() {
    let (a, reader, owner) = fixture("deploy-admission-ci-lease").await;
    a.invalidate_shared(TENANT, APP).await.unwrap();
    let backend = a.refresh_backend().await.expect("Redis test backend");
    let backend = backend.as_ref();
    let epoch = backend.fence(TENANT, APP).await.unwrap();
    let ticket = backend
        .acquire_lease(TENANT, APP, 10_000)
        .await
        .unwrap()
        .unwrap();
    assert!(
        backend
            .acquire_lease(TENANT, APP, 10_000)
            .await
            .unwrap()
            .is_none(),
        "lease exclusivity"
    );
    let key = LeaseKey {
        tenant: TENANT,
        app: APP,
        owner: &ticket,
        epoch,
    };
    let published = snapshot("PAUSED", 1);
    assert!(backend.publish(key, &published, 300).await.unwrap());
    assert_eq!(
        backend.read(TENANT, APP, 10_000).await.unwrap().unwrap().0,
        published
    );
    backend.invalidate(TENANT, APP).await.unwrap();
    assert!(!backend.publish(key, &published, 300).await.unwrap());
    assert!(
        backend.read(TENANT, APP, 10_000).await.unwrap().is_none(),
        "old lease cannot publish after invalidation"
    );
    assert_eq!(
        owner.reads.lock().unwrap().clone().unwrap(),
        0,
        "source refreshed only by normal mutation ticket"
    );
    let epoch = backend.fence(TENANT, APP).await.unwrap();
    let ticket = backend
        .acquire_lease(TENANT, APP, 10_000)
        .await
        .unwrap()
        .unwrap();
    let key = LeaseKey {
        tenant: TENANT,
        app: APP,
        owner: &ticket,
        epoch,
    };
    assert!(backend
        .publish(key.clone(), &snapshot("ACTIVE", 42), 50)
        .await
        .unwrap());
    tokio::time::sleep(Duration::from_millis(70)).await;
    assert!(
        backend.read(TENANT, APP, 10_000).await.unwrap().is_none(),
        "expired Redis record cannot be accepted locally"
    );
    assert!(
        reader.check(TENANT, APP).await.is_err(),
        "reader must not fall back to owner lookup"
    );
    let expired = backend
        .acquire_lease(TENANT, APP, 10_000)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(
        expired, ticket,
        "an expired owner lease is reissued with a fresh identity"
    );
    a.invalidate_shared(TENANT, APP).await.unwrap();
}
#[tokio::test]
#[ignore = "explicit private redis fixture; run redis_contract_enforced"]
async fn concurrent_replica_read_and_invalidation_never_refresh_an_old_hit() {
    let owner = Source::new();
    let a = PolicyCache::new(owner.clone(), 900, 64)
        .clone_with_redis("deploy-admission-ci-race", &url())
        .await
        .unwrap();
    let b = PolicyCache::new(Arc::new(UnavailableSource), 900, 64)
        .clone_with_redis("deploy-admission-ci-race", &url())
        .await
        .unwrap();
    a.invalidator().shared_clear().await.unwrap();
    a.invalidator().repopulate(TENANT, APP).await;
    assert_eq!(a.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    a.invalidate_shared(TENANT, APP).await.unwrap();
    a.invalidator().repopulate(TENANT, APP).await;
    assert_eq!(a.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    owner.change("PAUSED");
    let mut readers = tokio::task::JoinSet::new();
    for cache in [a.clone(), b.clone()] {
        for _ in 0..4 {
            let cache = cache.clone();
            readers.spawn(async move { cache.check(TENANT, APP).await.map(|app| app.app_status) });
        }
    }
    b.invalidate_shared(TENANT, APP).await.unwrap();
    while let Some(result) = readers.join_next().await {
        match result.unwrap() {
            Ok(status) => assert!(status == "PAUSED" || status == "ACTIVE"),
            Err(DeployAppError::Unavailable(_)) => {}
            Err(other) => panic!("unexpected admission result: {other:?}"),
        }
    }
    a.invalidator().repopulate(TENANT, APP).await;
    assert_eq!(b.check(TENANT, APP).await.unwrap().app_status, "PAUSED");
    assert_eq!(a.check(TENANT, APP).await.unwrap().app_status, "PAUSED");
}
#[tokio::test]
#[ignore = "explicit private redis fixture; run redis_contract_enforced"]
async fn source_absence_reconciles_shared_cache_and_unavailable_source_never_admits() {
    let owner = Source::new();
    let a = PolicyCache::new(owner.clone(), 900, 64)
        .clone_with_redis("deploy-admission-ci-absence", &url())
        .await
        .unwrap();
    let b = PolicyCache::new(Arc::new(UnavailableSource), 900, 64)
        .clone_with_redis("deploy-admission-ci-absence", &url())
        .await
        .unwrap();
    a.invalidator().shared_clear().await.unwrap();
    assert_eq!(a.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    // Another owner publishes the current admission; a read-only replica must
    // consume this actual owner result, never look at its source itself.
    a.invalidator().repopulate(TENANT, APP).await;
    assert_eq!(owner.reads.lock().unwrap().clone().unwrap(), 2);
    assert_eq!(b.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    // A notification must reach the L1 owners. Clearing only shared storage
    // leaves those entries available until their next refresh deadline.
    *owner.value.lock().unwrap() = None;
    a.invalidator().shared_clear().await.unwrap();
    a.invalidator().repopulate(TENANT, APP).await;
    for cache in [&a, &b, &b, &a] {
        assert!(matches!(
            cache.check(TENANT, APP).await,
            Err(DeployAppError::NotFound)
        ));
    }
    assert_eq!(
        owner.reads.lock().unwrap().clone().unwrap(),
        4,
        "authorized absence shares a tombstone"
    );
    *owner.reads.lock().unwrap() = Ok(2);
    owner
        .value
        .lock()
        .unwrap()
        .replace(valid_source_snapshot("ACTIVE", 3));
    a.invalidator().repopulate(TENANT, APP).await;
    a.invalidator().shared_clear().await.unwrap();
    assert_eq!(b.check(TENANT, APP).await.unwrap().app_status, "ACTIVE");
    assert_eq!(
        owner.reads.lock().unwrap().clone().unwrap(),
        5,
        "peer never calls unavailable source"
    );
    owner.value.lock().unwrap().take();
    *owner.reads.lock().unwrap() = Err("concurrency fixture source unavailable".into());
    a.invalidator().repopulate(TENANT, APP).await;
    *owner.reads.lock().unwrap() = Ok(5);
    a.invalidate_shared(TENANT, APP).await.unwrap();
    assert!(
        b.check(TENANT, APP).await.is_err(),
        "unavailable owner must fail closed"
    );
    assert!(
        a.check(TENANT, APP).await.is_err(),
        "losing the source must not revive a cached application"
    );
}
#[tokio::test]
async fn redis_contract_enforced() {
    let client = redis::Client::open(url()).unwrap();
    let mut connection = redis::aio::ConnectionManager::new(client).await.unwrap();
    let identity: String = redis::cmd("CLIENT")
        .arg("INFO")
        .query_async(&mut connection)
        .await
        .unwrap();
    assert!(identity.contains("db=0"));
    assert!(identity.contains("id="));
}
