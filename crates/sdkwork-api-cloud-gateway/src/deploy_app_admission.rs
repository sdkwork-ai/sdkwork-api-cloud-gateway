//! Gateway deployment admission wiring.
//!
//! The framework owns the reusable admission contract, cache, expiry, refresh,
//! and invalidation pipeline in `sdkwork-web-core` / `sdkwork-web-store-redis`
//! so every API host can enforce the same deploy application lifecycle. This
//! module only supplies the gateway-specific Deploy repository source adapter
//! and `[deployApp]` configuration/bootstrap glue.

use async_trait::async_trait;
use sdkwork_web_core::{
    DeployAppError, DeployAppPolicy, DeployAppPolicyCache, DeployApplication, WebRequestPrincipal,
};
use std::ops::Deref;
use std::sync::Arc;

pub use sdkwork_web_bootstrap::listen_for_deploy_app_changes as listen_for_broker_changes;
pub use sdkwork_web_bootstrap::RedisDeployAppRefreshBackend as RedisRefreshBackend;
pub use sdkwork_web_core::DeployAppRefreshBackend as RefreshBackend;
pub use sdkwork_web_core::{
    AdmissionSnapshot, DeployAppInvalidator as Invalidator, DeployAppRefreshBackend,
    DeployAppSource, LeaseKey,
};

pub const RUNTIME_MIGRATION: &str = "/backend/v3/api/apps";

/// Gateway cache facade over the framework-owned [`DeployAppPolicyCache`].
///
/// The framework type owns the cache, expiry/refresh pipeline and the
/// distributed backend trait. The facade exists only to bind the gateway's
/// Redis transport and configuration surface without duplicating policy logic.
pub struct PolicyCache {
    inner: Arc<DeployAppPolicyCache>,
}

impl Deref for PolicyCache {
    type Target = DeployAppPolicyCache;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl PolicyCache {
    pub fn new(source: Arc<dyn DeployAppSource>, ttl_seconds: u64, capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: DeployAppPolicyCache::new(source, ttl_seconds, capacity),
        })
    }

    pub fn with_routes(self: &Arc<Self>, manifest: sdkwork_web_core::HttpRouteManifest) {
        self.inner.with_routes(manifest);
    }

    pub fn invalidator(self: &Arc<Self>) -> Invalidator {
        self.inner.invalidator()
    }

    pub async fn with_redis(self: &Arc<Self>, environment: &str) -> Result<Arc<Self>, String> {
        let url = std::env::var("SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL").map_err(|_| {
            "deploy status Redis requires SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL".to_owned()
        })?;
        self.clone_with_redis(environment, url.trim()).await
    }

    pub async fn clone_with_redis(
        self: &Arc<Self>,
        environment: &str,
        url: &str,
    ) -> Result<Arc<Self>, String> {
        if url.trim().is_empty() {
            return Err("deploy status Redis URL must not be empty".into());
        }
        let backend = RedisRefreshBackend::connect_staged(url.trim(), environment).await?;
        Ok(Arc::new(Self {
            inner: self.inner.with_refresh_backend(Arc::new(backend)),
        }))
    }

    pub async fn refresh_backend(&self) -> Option<Arc<dyn DeployAppRefreshBackend>> {
        self.inner.refresh_backend().await
    }

    pub async fn invalidate_shared(&self, tenant: &str, app: &str) -> Result<(), String> {
        self.inner.invalidate_shared(tenant, app).await
    }

    pub async fn refresh(
        &self,
        tenant: &str,
        app: &str,
    ) -> Result<Option<DeployApplication>, String> {
        self.inner.refresh(tenant, app).await
    }

    pub fn start_periodic(
        self: &Arc<Self>,
        period: std::time::Duration,
        notify: Arc<tokio::sync::Notify>,
    ) -> tokio::task::JoinHandle<()> {
        DeployAppPolicyCache::start_periodic(&self.inner, period, notify)
    }

    pub fn start_background(
        self: &Arc<Self>,
    ) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
        self.inner.start_background()
    }
}

#[async_trait]
impl DeployAppPolicy for PolicyCache {
    async fn check_request(
        &self,
        principal: &WebRequestPrincipal,
        routes: Option<&sdkwork_web_core::HttpRouteManifest>,
    ) -> Result<DeployApplication, DeployAppError> {
        self.inner.check_request(principal, routes).await
    }

    async fn check(
        &self,
        tenant_id: &str,
        app_id: &str,
    ) -> Result<DeployApplication, DeployAppError> {
        self.inner.check(tenant_id, app_id).await
    }

    fn is_enabled(&self, app: &DeployApplication) -> bool {
        self.inner.is_enabled(app)
    }
}

/// Assemble the host-selected cache transport independently of authentication.
pub async fn build_admission<S: DeployAppSource + 'static>(
    source: S,
    environment: &str,
    routes: &sdkwork_web_core::HttpRouteManifest,
    refresh_seconds: u64,
    capacity: usize,
) -> Result<Arc<PolicyCache>, String> {
    if !(1..=86400).contains(&refresh_seconds) || capacity == 0 {
        return Err("invalid deploy status cache configuration".into());
    }
    let base = PolicyCache::new(Arc::new(source), refresh_seconds, capacity);
    let cache = match std::env::var("SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL") {
        Ok(url) if !url.trim().is_empty() => base.with_redis(environment).await?,
        _ => base,
    };
    cache.with_routes(routes.clone());
    Ok(cache)
}
