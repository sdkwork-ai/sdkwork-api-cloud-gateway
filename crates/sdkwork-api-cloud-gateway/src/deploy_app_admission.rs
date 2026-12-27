//! Gateway deployment: cache, source adapter, and outbound invalidation for the
//! framework-owned admission contract. Deploy's state machine stays with Deploy.

use async_trait::async_trait;
use sdkwork_web_core::{DeployAppError, DeployAppPolicy, DeployApplication, WebRequestPrincipal};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(feature = "foundation-deployments")]
use sdkwork_api_deployments_assembly::GatewayAdmissionSource as _;

const CHANNEL: &str = "sdkwork_deploy_app_changed";
pub const RUNTIME_MIGRATION: &str = "/backend/v3/api/apps";
pub use crate::deploy_app_refresh::{RedisRefreshBackend, RefreshBackend};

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

/// A versioned owner snapshot. Only the owner may change its revision; see
/// Deploy's transaction-local notification adapter for published mutations.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionSnapshot {
    pub application: Option<DeployApplication>,
    pub revision: i64,
    pub uuid: Option<String>,
}

#[async_trait]
impl<T: DeployAppSource + ?Sized> DeployAppSource for Arc<T> {
    async fn snapshot(&self, tenant: &str, app: &str) -> Result<AdmissionSnapshot, String> {
        (**self).snapshot(tenant, app).await
    }
    async fn load(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String> {
        (**self).load(tenant, app).await
    }
    async fn listen(&self, invalidator: Invalidator) -> Result<(), String> {
        (**self).listen(invalidator).await
    }
}

#[async_trait]
pub trait DeployAppSource: Send + Sync {
    async fn snapshot(&self, tenant: &str, app: &str) -> Result<AdmissionSnapshot, String> {
        let application = self.load(tenant, app).await?;
        Ok(AdmissionSnapshot {
            application,
            revision: 0,
            uuid: None,
        })
    }
    async fn load(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String>;
    async fn shared_store(&self, ttl: Duration) -> Result<Option<Arc<dyn RefreshBackend>>, String> {
        let _ = ttl;
        Ok(None)
    }
    async fn listen(&self, invalidator: Invalidator) -> Result<(), String> {
        let _ = invalidator;
        std::future::pending().await
    }
}

#[cfg(feature = "foundation-deployments")]
pub struct DeploymentAdmissionSource {
    source: Arc<dyn sdkwork_api_deployments_assembly::GatewayAdmissionSource>,
}

#[cfg(feature = "foundation-deployments")]
impl DeploymentAdmissionSource {
    pub fn new(source: Arc<dyn sdkwork_api_deployments_assembly::GatewayAdmissionSource>) -> Self {
        Self { source }
    }
}

#[cfg(feature = "foundation-deployments")]
#[async_trait]
impl DeployAppSource for DeploymentAdmissionSource {
    async fn load(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self
            .source
            .admission_snapshot(tenant, app)
            .await?
            .map(|row| DeployApplication {
                id: row.app_id,
                tenant_id: row.tenant_id,
                app_status: row.status,
            }))
    }
    async fn snapshot(&self, tenant: &str, app: &str) -> Result<AdmissionSnapshot, String> {
        let snapshot = self.source.admission_snapshot(tenant, app).await?;
        Ok(match snapshot {
            Some(row) => AdmissionSnapshot {
                application: Some(DeployApplication {
                    id: row.app_id,
                    tenant_id: row.tenant_id,
                    app_status: row.status,
                }),
                revision: row.version,
                uuid: Some(row.uuid),
            },
            None => AdmissionSnapshot {
                application: None,
                revision: 0,
                uuid: None,
            },
        })
    }
}

/// Subscribe to owner transactions. A reconnection drops copies before reading.
pub async fn listen_for_broker_changes(
    pool: &PgPool,
    invalidator: Invalidator,
) -> Result<(), String> {
    let mut listener = tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::postgres::PgListener::connect_with(pool),
    )
    .await
    .map_err(|_| "deploy invalidation listener connection timed out".to_owned())?
    .map_err(|e| e.to_string())?;
    tokio::time::timeout(Duration::from_secs(2), listener.listen(CHANNEL))
        .await
        .map_err(|_| "deploy invalidation listener subscribe timed out".to_owned())?
        .map_err(|e| e.to_string())?;
    // A missed notification is covered by the bounded entry lifetime.
    // On reconnect, all entries are invalidated unconditionally.
    invalidator.clear();
    if let Err(error) = invalidator.shared_clear().await {
        tracing::warn!(%error, "shared deploy copies could not be cleared on listener reconnect; retrying the connection");
        return Err(error);
    }
    loop {
        let notification = tokio::time::timeout(Duration::from_secs(30), listener.recv())
            .await
            .map_err(|_| "deploy invalidation connection idle timeout".to_owned())?
            .map_err(|e| e.to_string())?;
        let changed = serde_json::from_str::<Change>(notification.payload())
            .map_err(|_| "malformed deploy application change notification".to_owned())?;
        if changed.deploy_application_id > 0 && changed.tenant_id > 0 && changed.version > 0 {
            let tenant = changed.tenant_id.to_string();
            let id = changed.deploy_application_id.to_string();
            // The database row is authoritative, not this payload. In-flight
            // refreshes start again, while this replica converges immediately.
            let _ = (&changed.uuid, changed.version);
            if let Err(error) = invalidator.repopulate_shared(&tenant, &id).await {
                invalidator.invalidate(&tenant, &id);
                invalidator
                    .cache
                    .refreshes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&(tenant.clone(), id.clone()));
                // Probe the same transactional fence used by reads. Only
                // a confirmed Redis outage requests connection replacement.
                if let Some(backend) = &invalidator.cache.backend {
                    match invalidator
                        .cache
                        .timeout_call(backend.fence(&tenant, &id))
                        .await
                    {
                        Ok(_) => {}
                        Err(probe) => return Err("deploy invalidation transport lost".into()),
                    }
                }
                tracing::warn!(%error, "shared deploy invalidation failed; local copy dropped");
            }
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    deploy_application_id: i64,
    uuid: String,
    tenant_id: i64,
    version: i64,
}

/// Notifications carry no credentials or status. A committed change only drives
/// a fresh SELECT; readers never trust a notification as state.
#[derive(Clone)]
pub struct Invalidator {
    cache: Arc<PolicyCache>,
}

impl Invalidator {
    pub fn invalidate(&self, tenant: &str, app: &str) {
        let mut state = self.cache.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.get_mut(&(tenant.to_owned(), app.to_owned())) {
            entry.expires_at = Instant::now();
        }
    }
    pub fn clear(&self) {
        let mut state = self.cache.state.lock().unwrap_or_else(|e| e.into_inner());
        for item in state.entries.values_mut() {
            item.expires_at = Instant::now();
        }
    }
    pub async fn shared_clear(&self) -> Result<(), String> {
        {
            let mut state = self.cache.state.lock().unwrap_or_else(|e| e.into_inner());
            state.entries.clear();
            state.generation = state.generation.wrapping_add(1);
        }
        self.clear();
        if let Some(backend) = &self.cache.backend {
            let future = backend.clear();
            if let Err(error) = tokio::time::timeout(self.cache.timeout, future)
                .await
                .map_err(|_| "deploy shared clear timed out".to_owned())?
            {
                let mut state = self.cache.state.lock().unwrap_or_else(|e| e.into_inner());
                state.generation = state.generation.wrapping_add(1);
                return Err(error);
            }
        }
        Ok(())
    }
    pub async fn repopulate(&self, tenant: &str, app: &str) {
        let key = (tenant.to_owned(), app.to_owned());
        let generation = self
            .cache
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation;
        let value = match self.cache.owner_snapshot(tenant, app).await {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(%tenant,%app,%error,"deploy app status invalidation reload failed");
                self.invalidate(tenant, app);
                return;
            }
        };
        let revision = u64::from(value.is_some());
        let ttl = self.cache.ttl.as_millis() as u64;
        if self.cache.backend.is_none() {
            self.cache
                .commit_at_revision(key, value, Some(generation), revision, ttl);
        } else {
            let _ = self
                .cache
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entries
                .remove(&key);
            // Only an authorized owner performs this publication. The version
            // comes from the source snapshot, not an ordering of notifications.
            if let Err(error) = self.cache.load(key, None).await {
                tracing::warn!(%tenant, %app, %error, "deploy application invalidation refresh failed");
            }
        }
    }
    async fn repopulate_shared(&self, tenant: &str, app: &str) -> Result<(), String> {
        if self.cache.backend.is_none() {
            self.repopulate(tenant, app).await;
            return Ok(());
        }
        let key = (tenant.to_owned(), app.to_owned());
        let slot = self
            .cache
            .refreshes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let _guard = self
            .cache
            .timeout_call(async move { Ok(slot.lock_owned().await) })
            .await?;
        self.cache.invalidate_shared(tenant, app).await?;
        self.cache
            .load((tenant.to_owned(), app.to_owned()), None)
            .await
            .map(|_| ())
    }
}

pub struct PolicyCache {
    source: Arc<dyn DeployAppSource>,
    state: Arc<Mutex<CacheState>>,
    ttl: Duration,
    capacity: usize,
    timeout: Duration,
    backend: Option<Arc<dyn RefreshBackend>>,
    refreshes: Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>>,
    routes: Arc<std::sync::RwLock<Option<sdkwork_web_core::HttpRouteManifest>>>,
}
pub(crate) fn cache_capacity(cache: &PolicyCache) -> usize {
    cache.capacity
}

pub(crate) struct CacheState {
    pub(crate) entries: HashMap<(String, String), Entry>,
    pub(crate) generation: u64,
}
#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) application: Option<DeployApplication>,
    pub(crate) expires_at: Instant,
    pub(crate) revision: u64,
}
impl Entry {
    fn due_at(&self, now: Instant, period: Duration, expired: bool) -> Instant {
        if self.application.is_some() {
            return self.expires_at;
        }
        if expired {
            now
        } else {
            self.expires_at.min(now + period)
        }
    }
}

enum Lookup {
    Hit(Option<DeployApplication>),
    Miss(u64),
}

impl PolicyCache {
    pub fn new(source: Arc<dyn DeployAppSource>, ttl_seconds: u64, capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            source,
            state: Arc::new(Mutex::new(CacheState {
                entries: HashMap::new(),
                generation: 0,
            })),
            ttl: Duration::from_secs(ttl_seconds),
            capacity,
            timeout: Duration::from_secs(2),
            backend: None,
            refreshes: Mutex::new(HashMap::new()),
            routes: Arc::new(std::sync::RwLock::new(None)),
        })
    }

    pub fn invalidator(self: &Arc<Self>) -> Invalidator {
        Invalidator {
            cache: Arc::clone(self),
        }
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
        self.clone_with_redis_url(environment, url).await
    }
    async fn clone_with_redis_url(
        self: &Arc<Self>,
        environment: &str,
        url: &str,
    ) -> Result<Arc<Self>, String> {
        if url.trim().is_empty() {
            return Err("deploy status Redis URL must not be empty".into());
        }
        let backend =
            RedisRefreshBackend::connect_staged(url.trim(), environment, self.clone()).await?;
        let backend: Arc<dyn RefreshBackend> = Arc::new(backend);
        let result = Arc::new(Self {
            source: Arc::clone(&self.source),
            state: Arc::new(Mutex::new(CacheState {
                entries: HashMap::new(),
                generation: 0,
            })),
            refreshes: Mutex::new(HashMap::new()),
            ttl: self.ttl,
            capacity: self.capacity,
            backend: Some(backend),
            timeout: self.timeout,
            routes: Arc::clone(&self.routes),
        });
        // Parent caches are not a second distributed transport.
        Ok(result)
    }
    async fn load(
        &self,
        key: (String, String),
        generation: Option<u64>,
    ) -> Result<Option<DeployApplication>, String> {
        let (tenant, app) = (&key.0, &key.1);
        if let Some(backend) = &self.backend {
            if let Some((snapshot, remaining)) = self
                .timeout_call(backend.read(tenant, app, self.ttl.as_millis() as u64))
                .await?
            {
                if remaining > 0 {
                    let application = self.validate_snapshot(tenant, app, &snapshot)?;
                    if self.commit_at_revision(
                        key.clone(),
                        application.clone(),
                        generation,
                        snapshot.revision as u64,
                        remaining,
                    ) {
                        return Ok(application);
                    }
                    return Err("deploy status changed during cache lookup".into());
                }
            }
        }
        let owner_result = self.owner_snapshot(tenant, app).await;
        let snapshot = match owner_result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                // Release the temporary miss token without overwriting the
                // prior application with an outage sentinel. A failed retry
                // remains unavailable rather than reviving stale ACTIVE data.
                let _ = self.invalidate_shared(tenant, app).await;
                return Err(error);
            }
        };
        if let Some(backend) = &self.backend {
            let shared = self
                .timeout_call(backend.read(tenant, app, self.ttl.as_millis() as u64))
                .await?;
            if let Some((cached, ttl)) = shared.filter(|(_, ttl)| *ttl > 0) {
                let application = self.validate_snapshot(tenant, app, &cached)?;
                if generation.is_some_and(|version| {
                    self.state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .generation
                        != version
                }) {
                    return Err("deploy status changed during cache lookup".into());
                }
                if self.commit_at_revision(
                    key.clone(),
                    application.clone(),
                    generation,
                    cached.revision as u64,
                    ttl,
                ) {
                    return Ok(application);
                }
                return Err("deploy status changed during cache lookup".into());
            }
        }
        if self.backend.is_some() && snapshot.is_none() {
            let Some(backend) = &self.backend else {
                return Ok(None);
            };
            let begin = self.timeout_call(backend.fence(tenant, app)).await?;
            if self.owner_snapshot(tenant, app).await?.is_none() {
                let epoch = self.timeout_call(backend.fence(tenant, app)).await?;
                if epoch != begin {
                    return Err("deploy absence changed during refresh".into());
                }
                let tombstone = AdmissionSnapshot {
                    application: None,
                    uuid: Some(format!("absent-{epoch}")),
                    revision: 0,
                };
                if self
                    .timeout_call(backend.publish_revision(
                        crate::deploy_app_refresh::LeaseKey {
                            tenant,
                            app,
                            owner: "",
                            epoch,
                        },
                        &tombstone,
                        self.ttl.as_millis() as u64,
                        epoch as i64,
                    ))
                    .await?
                {
                    if generation.is_some_and(|version| {
                        self.state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .generation
                            != version
                    }) {
                        return Err("deploy absence changed during caching".into());
                    }
                    if !self.commit_at_revision(
                        key.clone(),
                        None,
                        generation,
                        epoch,
                        self.ttl.as_millis() as u64,
                    ) {
                        return Err("deploy absence changed during caching".into());
                    }
                    return Ok(None);
                }
            }
        }
        if self.backend.is_none() {
            let revision = u64::from(snapshot.is_some());
            if !self.commit_at_revision(
                key.clone(),
                snapshot.clone(),
                generation,
                revision,
                self.ttl.as_millis() as u64,
            ) {
                return Err("deploy status changed while caching local value".into());
            }
        }
        let mut value = snapshot;
        let original = value.clone();
        let mut shared_attempts = 0;
        let mut leased = None;
        let mut local_revision = None;
        let mut shared_value = None;
        while let Some(backend) = &self.backend {
            if shared_attempts >= 2 || shared_value.is_some() {
                break;
            }
            shared_attempts += 1;
            value = original.clone();
            if let Some(owner) = self
                .timeout_call(backend.acquire_lease(tenant, app, 10_000))
                .await?
            {
                let before = match self.timeout_call(backend.fence(tenant, app)).await {
                    Ok(epoch) => epoch,
                    Err(error) => {
                        let _ = self
                            .timeout_call(backend.release(crate::deploy_app_refresh::LeaseKey {
                                tenant,
                                app,
                                owner: &owner,
                                epoch: 0,
                            }))
                            .await;
                        return Err(error);
                    }
                };
                let lease = crate::deploy_app_refresh::LeaseKey {
                    tenant,
                    app,
                    owner: &owner,
                    epoch: before,
                };
                leased = Some(backend);
                let revision = before;
                let snapshot = AdmissionSnapshot {
                    revision: if value.is_none() { 0 } else { revision as i64 },
                    uuid: Some(format!("source-{revision}-{owner}")),
                    application: value.clone(),
                };
                let write = self
                    .timeout_call(backend.publish_revision(
                        lease,
                        &snapshot,
                        self.ttl.as_millis() as u64,
                        revision as i64,
                    ))
                    .await;
                if write.as_ref().is_ok_and(|published| *published) {
                    local_revision = Some(revision);
                } else {
                    let _ = self.timeout_call(backend.invalidate(tenant, app)).await;
                }
                if value.is_some() {
                    shared_value = Some(value.take());
                } else {
                    shared_value = Some(None);
                }
                let release = self.timeout_call(backend.release(lease)).await;
                if !write.as_ref().is_ok_and(|published| *published)
                    || release.is_err()
                    || local_revision.is_none()
                {
                    return Err("deploy status could not commit shared state".into());
                }
            }
        }
        let _ = local_revision;
        if let Some(mut value) = shared_value {
            let confirmed = self
                .backend
                .as_ref()
                .ok_or("deploy distributed read missing")?;
            let record = self
                .timeout_call(confirmed.read(tenant, app, self.ttl.as_millis() as u64))
                .await?;
            match record {
                Some((snapshot, remaining)) if remaining > 0 => {
                    let application = self.validate_snapshot(tenant, app, &snapshot)?;
                    let revision =
                        u64::try_from(snapshot.revision).map_err(|_| "invalid deploy revision")?;
                    if shared_attempts < 2 && value.as_ref() != application.as_ref() {
                        value = application.clone();
                    }
                    let _ = self.commit_at_revision(
                        key.clone(),
                        application.clone(),
                        generation,
                        revision,
                        remaining,
                    );
                    return match (value, application) {
                        (Some(previous), Some(current)) if previous != current => {
                            Err("deploy shared snapshot changed on confirmation".into())
                        }
                        (_, current) => Ok(current),
                    };
                }
                _ => return Err("deploy shared confirmation is missing".into()),
            }
        }
        Ok(value)
    }
    async fn timeout_call<T>(
        &self,
        future: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        tokio::time::timeout(self.timeout.min(Duration::from_secs(1)), future)
            .await
            .map_err(|_| "deploy cache operation timed out".to_owned())?
    }
    pub(crate) fn validate_snapshot(
        &self,
        tenant: &str,
        app: &str,
        snapshot: &AdmissionSnapshot,
    ) -> Result<Option<DeployApplication>, String> {
        let Some(loaded) = &snapshot.application else {
            return if snapshot.revision >= 0
                && snapshot
                    .uuid
                    .as_deref()
                    .is_some_and(|uuid| !uuid.is_empty())
            {
                Ok(None)
            } else {
                Err("invalid deploy status owner snapshot".into())
            };
        };
        if snapshot.revision < 0
            || loaded.id != app
            || loaded.tenant_id != tenant
            || snapshot.uuid.as_deref().is_none_or(|uuid| uuid.is_empty())
            || !matches!(
                loaded.app_status.as_str(),
                "ACTIVE" | "DRAFT" | "PAUSED" | "ARCHIVED"
            )
        {
            return Err("invalid deploy status owner snapshot".into());
        }
        Ok(Some(loaded.clone()))
    }
    async fn owner_snapshot(
        &self,
        tenant: &str,
        app: &str,
    ) -> Result<Option<DeployApplication>, String> {
        let future = self.source.snapshot(tenant, app);
        let snapshot = tokio::time::timeout(self.timeout, future)
            .await
            .map_err(|_| "deploy application lookup timed out".to_owned())??;
        if snapshot.application.is_none() {
            return Ok(None);
        }
        self.validate_snapshot(tenant, app, &snapshot)
    }
    pub async fn refresh_backend(&self) -> Option<Arc<dyn RefreshBackend>> {
        self.backend.clone()
    }

    pub async fn invalidate_shared(&self, tenant: &str, app: &str) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.entries.remove(&(tenant.to_owned(), app.to_owned()));
            state.generation = state.generation.wrapping_add(1);
        }
        if let Some(backend) = &self.backend {
            let future = backend.invalidate(tenant, app);
            tokio::time::timeout(self.timeout, future)
                .await
                .map_err(|_| "deploy shared invalidation timed out".to_owned())??;
        }
        Ok(())
    }

    /// A test clock may scale the refresh period without changing production's
    /// 900-second default. Returns a task owned by the caller/test.
    pub fn start_periodic(
        self: &Arc<Self>,
        period: Duration,
        notify: Arc<tokio::sync::Notify>,
    ) -> tokio::task::JoinHandle<()> {
        let cache = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let keys: Vec<_> = cache
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entries
                    .keys()
                    .cloned()
                    .collect();
                for (tenant, app) in keys {
                    if let Err(error) = cache.refresh_entry(&tenant, &app).await {
                        tracing::warn!(%tenant, %app, %error, "deploy application periodic refresh failed");
                    }
                }
                notify.notify_one();
            }
        })
    }

    fn lookup(&self, key: &(String, String)) -> Lookup {
        let _ = key;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state
            .entries
            .get(key)
            .filter(|entry| entry.expires_at > Instant::now())
        {
            return Lookup::Hit(entry.application.clone());
        }
        state.entries.remove(key);
        Lookup::Miss(state.generation)
    }

    fn commit_at_revision(
        &self,
        key: (String, String),
        application: Option<DeployApplication>,
        generation: Option<u64>,
        revision: u64,
        ttl_ms: u64,
    ) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if generation.is_some_and(|gen| gen != state.generation) {
            return false;
        }
        let previous = state.entries.get(&key).map(|entry| entry.revision);
        if previous.is_none() && state.entries.len() >= self.capacity {
            if let Some(oldest) = state
                .entries
                .iter()
                .min_by_key(|(_, item)| item.expires_at)
                .map(|(key, _)| key.clone())
            {
                state.entries.remove(&oldest);
            }
        }
        if previous.is_some_and(|old| old > revision) {
            return false;
        }
        let now = Instant::now();
        let expires_at = now + Duration::from_millis(ttl_ms).min(self.ttl);
        let expires_at = state
            .entries
            .get(&key)
            .map_or(expires_at, |entry| entry.due_at(now, self.ttl, false));
        state.entries.insert(
            key,
            Entry {
                application,
                revision,
                expires_at,
            },
        );
        if self.backend.is_some() {
            state.generation = state.generation.wrapping_add(1);
        }
        true
    }

    pub async fn refresh(
        &self,
        tenant: &str,
        app: &str,
    ) -> Result<Option<DeployApplication>, String> {
        let key = (tenant.to_owned(), app.to_owned());
        let slot = self
            .refreshes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let guard = self
            .timeout_call(async move { Ok(slot.lock_owned().await) })
            .await
            .map_err(|_| "deploy status refresh is busy".to_owned())?;
        if self.backend.is_some() {
            let snapshot = match self.lookup(&key) {
                Lookup::Miss(generation) => {
                    self.load((tenant.to_owned(), app.to_owned()), Some(generation))
                        .await
                }
                Lookup::Hit(_) => self.load_reviewed(tenant, app, None).await,
            }?;
            drop(guard);
            return Ok(snapshot);
        }
        drop(guard);
        self.load(key, None).await
    }
    async fn verify_hit(
        &self,
        application: Option<DeployApplication>,
        key: &(String, String),
        tenant: &str,
        app: &str,
    ) -> Result<DeployApplication, DeployAppError> {
        let value = application.ok_or(DeployAppError::NotFound)?;
        if self.backend.is_none() {
            let _ = key;
            return Ok(value);
        }
        self.refresh_coordinated(tenant, app).await
    }
    async fn load_reviewed(
        &self,
        tenant: &str,
        app: &str,
        generation: Option<u64>,
    ) -> Result<Option<DeployApplication>, String> {
        self.load((tenant.to_owned(), app.to_owned()), generation)
            .await
    }
    async fn refresh_coordinated(
        &self,
        tenant: &str,
        app: &str,
    ) -> Result<DeployApplication, DeployAppError> {
        let key = (tenant.to_owned(), app.to_owned());
        let slot = self
            .refreshes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let _guard = self
            .timeout_call(async move { Ok(slot.lock_owned().await) })
            .await
            .map_err(DeployAppError::Unavailable)?;
        match self.load_reviewed(tenant, app, None).await {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err(DeployAppError::NotFound),
            Err(error) => Err(DeployAppError::Unavailable(error)),
        }
    }
    async fn refresh_entry(
        &self,
        tenant: &str,
        app: &str,
    ) -> Result<Option<DeployApplication>, String> {
        self.refresh(tenant, app).await
    }
    pub fn start_background(
        self: &Arc<Self>,
    ) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
        let expire = self.start_periodic(self.ttl, Arc::new(tokio::sync::Notify::new()));
        let listener_cache = Arc::clone(self);
        let listener = tokio::spawn(async move {
            let mut delay = Duration::from_millis(100);
            let mut failures: u32 = 0;
            let backoff = |failures: u32| {
                let jitter = (std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos())
                    .unwrap_or(0)
                    % 100) as u64;
                let base = 100u64.saturating_mul(1u64 << failures.min(7));
                Duration::from_millis((base / 2 + (base / 2 * jitter / 100)).min(10_000))
            };
            loop {
                tokio::time::sleep(delay).await;
                let started = Instant::now();
                match listener_cache
                    .source
                    .listen(listener_cache.invalidator())
                    .await
                {
                    Ok(()) => {
                        tracing::warn!(
                            "deploy application invalidation listener returned; resubscribing"
                        );
                        delay = backoff(failures);
                        failures = failures.min(7).saturating_add(1);
                    }
                    Err(error) => {
                        if started.elapsed() >= Duration::from_secs(30) {
                            failures = 0;
                        }
                        tracing::warn!(%error, "deploy application invalidation listener disconnected; retrying");
                        delay = backoff(failures);
                        failures = failures.min(7).saturating_add(1);
                    }
                }
            }
        });
        (expire, listener)
    }
}

impl PolicyCache {
    pub fn with_routes(self: &Arc<Self>, manifest: sdkwork_web_core::HttpRouteManifest) {
        *self.routes.write().unwrap_or_else(|e| e.into_inner()) = Some(manifest);
    }
}

#[async_trait]
impl DeployAppPolicy for PolicyCache {
    async fn check_request(
        &self,
        principal: &WebRequestPrincipal,
        _routes: Option<&sdkwork_web_core::HttpRouteManifest>,
    ) -> Result<DeployApplication, DeployAppError> {
        self.check(principal.tenant_id(), principal.app_id()).await
    }

    async fn check(
        &self,
        tenant_id: &str,
        app_id: &str,
    ) -> Result<DeployApplication, DeployAppError> {
        let key = (tenant_id.to_owned(), app_id.to_owned());
        let start = self.lookup(&key);
        let result = match start {
            Lookup::Hit(application) => {
                if !application.as_ref().is_some_and(|app| self.is_enabled(app)) {
                    return application.ok_or(DeployAppError::NotFound);
                }
                return self.verify_hit(application, &key, tenant_id, app_id).await;
            }
            Lookup::Miss(generation) => {
                let slot = self
                    .refreshes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry(key.clone())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                    .clone();
                let _guard = match self
                    .timeout_call(async move { Ok(slot.lock_owned().await) })
                    .await
                {
                    Ok(guard) => guard,
                    Err(error) => return Err(DeployAppError::Unavailable(error)),
                };
                // A completed refresh is a valid coalescing result for waiters;
                // for a failed owner, bypass the start cache or fail closed.
                if self.backend.is_none()
                    && self
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .generation
                        != generation
                {
                    let key = (tenant_id.to_owned(), app_id.to_owned());
                    let snapshot = self
                        .owner_snapshot(&key.0, &key.1)
                        .await
                        .map_err(DeployAppError::Unavailable)?;
                    let revision = u64::from(snapshot.is_some());
                    if !self.commit_at_revision(
                        key.clone(),
                        snapshot.clone(),
                        None,
                        revision,
                        self.ttl.as_millis() as u64,
                    ) {
                        return Err(DeployAppError::Unavailable(
                            "deploy status changed during local refresh".into(),
                        ));
                    }
                    return snapshot.ok_or(DeployAppError::NotFound);
                }
                if self.backend.is_some() {
                    match self.lookup(&key) {
                        Lookup::Hit(application) => {
                            return self.verify_hit(application, &key, tenant_id, app_id).await
                        }
                        Lookup::Miss(_) => {
                            return match self.load(key.clone(), Some(generation)).await {
                                Ok(Some(value)) => Ok(value),
                                Ok(None) => Err(DeployAppError::NotFound),
                                Err(error) => Err(DeployAppError::Unavailable(error)),
                            }
                        }
                    }
                } else if self
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .generation
                    != generation
                {
                    self.load(key, None).await
                } else {
                    match self.lookup(&key) {
                        Lookup::Hit(application) => {
                            return self.verify_hit(application, &key, tenant_id, app_id).await
                        }
                        Lookup::Miss(generation) => self.load(key, Some(generation)).await,
                    }
                }
            }
        };
        match result {
            Ok(Some(app)) => Ok(app),
            Ok(None) => Err(DeployAppError::NotFound),
            Err(error) => Err(DeployAppError::Unavailable(error)),
        }
    }
    fn is_enabled(&self, app: &DeployApplication) -> bool {
        app.app_status == "ACTIVE"
    }
}
