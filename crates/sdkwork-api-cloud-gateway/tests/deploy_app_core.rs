//! Isolated policy/provider tests without an IAM/Deploy database or HTTP listener.
use async_trait::async_trait;
use sdkwork_api_cloud_gateway::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache,
};
use sdkwork_web_core::{DeployAppError, DeployAppPolicy as _, DeployApplication};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
struct Owner {
    value: Mutex<AdmissionSnapshot>,
    fail: Mutex<Option<String>>,
    reads: AtomicUsize,
}
impl Owner {
    fn new(status: &str) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(snapshot(status, 1)),
            fail: Mutex::new(None),
            reads: AtomicUsize::new(0),
        })
    }
    fn change(&self, status: &str) {
        let mut v = self.value.lock().unwrap();
        *v = snapshot(status, v.revision + 1);
    }
    fn fail(&self, message: Option<&str>) {
        *self.fail.lock().unwrap() = message.map(str::to_owned);
    }
}
fn snapshot(status: &str, version: i64) -> AdmissionSnapshot {
    AdmissionSnapshot {
        application: Some(DeployApplication {
            id: "4150".into(),
            tenant_id: "100001".into(),
            app_status: status.into(),
        }),
        revision: version,
        uuid: Some(format!("fixture-{version}")),
    }
}
#[async_trait]
impl DeployAppSource for Owner {
    async fn load(&self, _: &str, _: &str) -> Result<Option<DeployApplication>, String> {
        Err("test owner must use the versioned snapshot API".into())
    }
    async fn snapshot(&self, _: &str, _: &str) -> Result<AdmissionSnapshot, String> {
        if self.fail.lock().unwrap().is_some() {
            return Err("deploy app owner unavailable".into());
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.value.lock().unwrap().clone())
    }
}
#[tokio::test]
async fn hot_active_invalidation_pause_recovery_and_provider_outage_do_not_leak_old_status() {
    let owner = Owner::new("ACTIVE");
    let cache = PolicyCache::new(owner.clone(), 900, 64);
    for _ in 0..2 {
        assert_eq!(
            cache.check("100001", "4150").await.unwrap().app_status,
            "ACTIVE"
        );
    }
    assert_eq!(owner.reads.load(Ordering::SeqCst), 1);
    owner.change("PAUSED");
    cache.invalidator().invalidate("100001", "4150");
    assert_eq!(
        cache.check("100001", "4150").await.unwrap().app_status,
        "PAUSED"
    );
    assert_eq!(owner.reads.load(Ordering::SeqCst), 2);
    owner.change("ACTIVE");
    cache.invalidator().invalidate("100001", "4150");
    assert_eq!(
        cache.check("100001", "4150").await.unwrap().app_status,
        "ACTIVE"
    );
    assert_eq!(owner.reads.load(Ordering::SeqCst), 3);
    cache.invalidator().invalidate("100001", "4150");
    owner.fail(Some("outage"));
    assert!(matches!(
        cache.check("100001", "4150").await,
        Err(DeployAppError::Unavailable(_))
    ));
    assert!(matches!(
        cache.check("100001", "4150").await,
        Err(DeployAppError::Unavailable(_))
    ));
}
