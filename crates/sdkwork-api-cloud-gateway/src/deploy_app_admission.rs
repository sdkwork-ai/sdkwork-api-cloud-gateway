//! Gateway deployment: cache, source adapter, and outbound invalidation for the
//! framework-owned admission contract. Deploy's state machine stays with Deploy.

use async_trait::async_trait;
use sdkwork_web_core::{DeployAppError, DeployAppPolicy, DeployApplication, WebRequestPrincipal};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    if std::env::var("SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL")
        .ok()
        .is_some_and(|url| !url.trim().is_empty())
    {
        let cache = base.with_redis(environment).await?;
        cache.with_routes(routes.clone());
        Ok(cache)
    } else {
        base.with_routes(routes.clone());
        Ok(base)
    }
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
        Ok(AdmissionSnapshot { application, revision: 0, uuid: None })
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
#[async_trait]
impl DeployAppSource for sdkwork_intelligence_deploy_repository_sqlx::DeployRepository {
    async fn load(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String> {
        Ok(self.snapshot(tenant, app).await?.application)
    }
    async fn snapshot(&self, tenant: &str, app: &str) -> Result<AdmissionSnapshot, String> {
        use sdkwork_deploy_core::GatewayAdmissionSource;
        let snapshot = self.admission_snapshot(tenant, app).await?;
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
            None => AdmissionSnapshot { application: None, revision: 0, uuid: None },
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
            if let Err(error) = invalidator.cache.invalidate_shared(&tenant, &id).await {
                invalidator.invalidate(&tenant, &id);
                invalidator.cache.refreshes.lock().unwrap_or_else(|e| e.into_inner()).remove(&(tenant.clone(), id.clone()));
                // Probe the same transactional fence used by reads. Only
                // a confirmed Redis outage requests connection replacement.
                if let Some(backend) = &invalidator.cache.backend {
                    if invalidator.cache.timeout_call(backend.fence(&tenant, &id)).await.is_err() {
                        return Err("deploy invalidation transport lost".into());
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
        if let Some(backend) = &self.cache.backend {
            let future = backend.clear();
            tokio::time::timeout(self.cache.timeout, future)
                .await
                .map_err(|_| "deploy shared clear timed out".to_owned())??;
        }
        self.clear();
        Ok(())
    }
    pub async fn repopulate(&self, tenant: &str, app: &str) {
        let key=(tenant.to_owned(),app.to_owned());
        let generation=self.cache.state.lock().unwrap_or_else(|e| e.into_inner()).generation;
        let value=match self.cache.owner_snapshot(tenant,app).await {
            Ok(value)=>value,
            Err(error)=>{
                tracing::warn!(%tenant,%app,%error,"deploy app status invalidation reload failed");
                self.invalidate(tenant,app);
                return;
            }
        };
        if self.cache.backend.is_none() {
            let ttl=self.cache.ttl.as_millis() as u64;
            let revision=u64::from(value.is_some());
            self.cache.commit_at_revision(key,value,Some(generation),revision,ttl);
        }
    }
}

pub struct PolicyCache {
    source: Arc<dyn DeployAppSource>,
    state: Arc<Mutex<CacheState>>,
    ttl: Duration,
    capacity: usize,
    timeout: Duration,
    backend: Option<Arc<dyn RefreshBackend>>,
    refresh_lease: Mutex<Option<std::sync::Weak<PolicyCache>>>,
    refreshes: Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>>,
    routes: Arc<std::sync::RwLock<Option<sdkwork_web_core::HttpRouteManifest>>>,
}

struct CacheState {
    entries: HashMap<(String, String), Entry>,
    generation: u64,
}
#[derive(Clone)]
struct Entry {
    application: Option<DeployApplication>,
    expires_at: Instant,
    revision: u64,
}
enum Lookup {
    Hit(Option<DeployApplication>),
    Miss(u64),
}

impl PolicyCache {
    pub fn new(source: Arc<dyn DeployAppSource>, ttl_seconds: u64, capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            source,
            state: Arc::new(Mutex::new(CacheState { entries: HashMap::new(), generation: 0 })),
            ttl: Duration::from_secs(ttl_seconds),
            capacity,
            timeout: Duration::from_secs(2),
            backend: None,
            refresh_lease: Mutex::new(None),
            refreshes: Mutex::new(HashMap::new()),
            routes: Arc::new(std::sync::RwLock::new(None)),
        })
    }

    pub fn invalidator(self: &Arc<Self>) -> Invalidator {
        Invalidator { cache: Arc::clone(self) }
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
        let backend = RedisRefreshBackend::connect_staged(url.trim(), environment, self.clone()).await?;
        let mut result = self.clone_for_shared();
        result.backend = Some(Arc::new(backend));
        let result = Arc::new(result);
        *self.refresh_lease.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(&result));
        Ok(result)
    }
    fn initialise_fresh(&mut self) {
        self.state = Arc::new(Mutex::new(CacheState { entries: HashMap::new(), generation: 0 }));
    }
    fn clone_for_shared(self: &Arc<Self>) -> Self {
        let mut result = Self {
            source: Arc::clone(&self.source),
            state: Arc::new(Mutex::new(CacheState { entries: HashMap::new(), generation: 0 })),
            refreshes: Mutex::new(HashMap::new()),
            ttl: self.ttl,
            capacity: self.capacity,
            backend: self.backend.clone(),
            refresh_lease: Mutex::new(None),
            timeout: self.timeout,
            routes: Arc::clone(&self.routes),
        };
        result.initialise_fresh();
        result
    }

    async fn load(
        &self,
        key: (String, String),
        generation: Option<u64>,
    ) -> Result<Option<DeployApplication>, String> {
        let (tenant, app) = (&key.0, &key.1);
        let mut epoch = None;
        if let Some(backend) = &self.backend {
            let seq = match self.timeout_call(backend.fence(tenant, app)).await {
                Ok(seq) => seq,
                Err(_) => return self.owner_snapshot(tenant, app).await,
            };
            if let Ok(Some((snapshot, ttl))) =
                self.timeout_call(backend.read(tenant, app, self.ttl.as_millis() as u64)).await
            {
                if ttl > 0 && snapshot.revision > 0 && snapshot.uuid.is_some() {
                    if let Some(value) =
                        self.validate_snapshot(tenant, app, &snapshot).ok().flatten()
                    {
                        let revision = seq
                            .saturating_add(self.seq_offset())
                            .saturating_add(snapshot.revision as u64);
                        if self.commit_at_revision(
                            key.clone(),
                            Some(value.clone()),
                            generation,
                            revision,
                            ttl,
                        ) {
                            return Ok(Some(value));
                        }
                    }
                }
            }
            epoch = Some(seq);
            if let Ok(Some((snapshot, ttl))) =
                self.timeout_call(backend.read(tenant, app, self.ttl.as_millis() as u64)).await
            {
                if ttl > 0
                    && snapshot.uuid.is_some()
                    && !(snapshot.revision == 0 && snapshot.application.is_none())
                {
                    if let Ok(Some(value)) = self.validate_snapshot(tenant, app, &snapshot) {
                        self.commit_at_revision(
                            key,
                            Some(value.clone()),
                            generation,
                            snapshot.revision as u64,
                            ttl,
                        );
                        return Ok(Some(value));
                    }
                }
            }
        }
        let snapshot = match self.owner_snapshot(tenant, app).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                if self.backend.is_none() {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.entries.remove(&key);
                    state.generation = state.generation.wrapping_add(1);
                    return Err(error);
                }
                // Release the temporary miss token without overwriting the
                // prior application with an outage sentinel. A failed retry
                // remains unavailable rather than reviving stale ACTIVE data.
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = state.entries.get_mut(&key) {
                    entry.expires_at = Instant::now();
                }
                state.generation = state.generation.wrapping_add(1);
                return Err(error);
            }
        };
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
        let value = snapshot;
        if let (Some(backend), Some(before)) = (&self.backend, epoch) {
            if let Some(owner) =
                self.timeout_call(backend.acquire_lease(tenant, app, 10_000)).await?
            {
                let lease = crate::deploy_app_refresh::LeaseKey {
                    tenant,
                    app,
                    owner: &owner,
                    epoch: before,
                };
                let revision = before.saturating_add(self.seq_offset()).saturating_add(1);
                let snapshot = AdmissionSnapshot {
                    revision: revision as i64,
                    uuid: Some(format!("source-{revision}-{owner}")),
                    application: value.clone(),
                };
                let write = if value.is_some() {
                    let result = self.timeout_call(backend.publish_revision(
                        lease,
                        &snapshot,
                        self.ttl.as_millis() as u64,
                        revision as i64,
                    )).await;
                    if result.as_ref().is_ok_and(|published| !published) {
                        let _ = self.timeout_call(backend.invalidate(tenant, app)).await;
                    }
                    result
                } else {
                    self.timeout_call(backend.invalidate(tenant, app)).await.map(|()| true)
                };
                let release = self.timeout_call(backend.release(lease)).await;
                if let Err(error) = &write { eprintln!("DEPLOY_PUBLISH_FAILURE {error}"); }
                if let Err(error) = &release { eprintln!("DEPLOY_RELEASE_FAILURE {error}"); }
                if write.as_ref().is_err() || release.is_err() || !write.unwrap_or(false) {
                    return Err("deploy status could not commit shared state".into());
                }
            }
            let epochs = self.timeout_call(backend.fence(tenant, app)).await?;
            let revision = epochs
                .saturating_add(self.seq_offset())
                .saturating_add(u64::from(value.is_some()));
            if !self.commit_at_revision(
                key.clone(),
                value.clone(),
                None,
                revision,
                self.ttl.as_millis() as u64,
            ) {
                return Err("deploy status changed during publication".into());
            }
        }
        Ok(value)
    }
    async fn timeout_call<T>(
        &self,
        future: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        tokio::time::timeout(self.timeout, future)
            .await
            .map_err(|_| "deploy cache operation timed out".to_owned())?
    }
    fn seq_offset(&self) -> u64 {
        self.backend
            .as_ref()
            .and_then(|b| b.generation().parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_mul(u64::from(u32::MAX))
    }
    pub(crate) fn validate_snapshot(
        &self,
        tenant: &str,
        app: &str,
        snapshot: &AdmissionSnapshot,
    ) -> Result<Option<DeployApplication>, String> {
        let Some(loaded) = &snapshot.application else {
            return if snapshot.revision == 0 && snapshot.uuid.is_none() {
                Ok(None)
            } else {
                Err("invalid deploy status owner snapshot".into())
            };
        };
        if snapshot.revision < 0
            || loaded.id != app
            || loaded.tenant_id != tenant
            || snapshot.uuid.as_deref().is_none_or(|uuid| uuid.is_empty())
            || !matches!(loaded.app_status.as_str(), "ACTIVE" | "DRAFT" | "PAUSED" | "ARCHIVED")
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
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let expired: Vec<_> = {
                    let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
                    let keys: Vec<_> = state
                        .entries
                        .iter()
                        .filter(|(_, item)| item.expires_at <= Instant::now())
                        .map(|(key, _)| key.clone())
                        .collect();
                    for key in &keys {
                        state.entries.remove(key);
                    }
                    keys
                };
                for (tenant, app) in expired {
                    if let Err(error) = cache.refresh_entry(&tenant, &app).await {
                        tracing::warn!(%tenant, %app, %error, "deploy application periodic refresh failed; old entry will not be served past its deadline");
                    }
                }
                notify.notify_one();
            }
        })
    }

    fn lookup(&self, key: &(String, String)) -> Lookup {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) =
            state.entries.get(key).filter(|entry| entry.expires_at > Instant::now())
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
        let expires_at = Instant::now() + Duration::from_millis(ttl_ms).min(self.ttl);
        state.entries.insert(key, Entry { application, revision, expires_at });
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
        let _guard = self
            .timeout_call(async move { Ok(slot.lock_owned().await) })
            .await
            .map_err(|_| "deploy status refresh is busy".to_owned())?;
        self.load(key, None).await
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
            loop {
                let invalidator = listener_cache.invalidator();
                if let Err(error) = tokio::time::timeout(
                    Duration::from_secs(2),
                    listener_cache.source.listen(invalidator),
                )
                .await
                {
                    tracing::warn!(%error, "deploy application invalidation listener disconnected; retrying");
                    // Owner listener implementations return on disconnect or
                    // reconnect. A failed connection stays owned by this task.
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
        let result = match self.lookup(&key) {
            Lookup::Hit(application) => return application.ok_or(DeployAppError::NotFound),
            Lookup::Miss(generation) => {
                let slot = self.refreshes.lock().unwrap_or_else(|e| e.into_inner())
                    .entry(key.clone()).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone();
                let _guard = match self.timeout_call(async move { Ok(slot.lock_owned().await) }).await {
                    Ok(guard) => guard,
                    Err(error) => return Err(DeployAppError::Unavailable(error)),
                };
                // A completed refresh is a valid coalescing result for waiters;
                // for a failed owner, bypass the start cache or fail closed.
                if self.backend.is_none() && self.state.lock().unwrap_or_else(|e| e.into_inner()).generation != generation {
                    let key=(tenant_id.to_owned(),app_id.to_owned());
                    let snapshot=self.owner_snapshot(&key.0,&key.1).await.map_err(DeployAppError::Unavailable)?;
                    let revision=u64::from(snapshot.is_some());
                    if !self.commit_at_revision(key.clone(),snapshot.clone(),None,revision,self.ttl.as_millis() as u64) {
                        return Err(DeployAppError::Unavailable("deploy status changed during local refresh".into()));
                    }
                    return snapshot.ok_or(DeployAppError::NotFound);
                }
                match self.lookup(&key) {
                    Lookup::Hit(application) => return application.ok_or(DeployAppError::NotFound),
                    Lookup::Miss(generation) => self.load(key, Some(generation)).await,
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
