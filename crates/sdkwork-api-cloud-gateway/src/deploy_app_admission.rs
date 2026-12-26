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
    if std::env::var("SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL").ok().is_some_and(|url| !url.trim().is_empty()) {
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
    async fn snapshot(&self, tenant: &str, app: &str) -> Result<AdmissionSnapshot, String> { (**self).snapshot(tenant, app).await }
    async fn load(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String> { (**self).load(tenant, app).await }
    async fn listen(&self, invalidator: Invalidator) -> Result<(), String> { (**self).listen(invalidator).await }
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
                application: Some(DeployApplication { id: row.app_id, tenant_id: row.tenant_id, app_status: row.status }),
                revision: row.version, uuid: Some(row.uuid),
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
        let mut listener = sqlx::postgres::PgListener::connect_with(pool).await.map_err(|e| e.to_string())?;
        listener.listen(CHANNEL).await.map_err(|e| e.to_string())?;
        // A missed notification is covered by the bounded entry lifetime.
        // On reconnect, all entries are invalidated unconditionally.
        invalidator.clear();
        if let Err(error) = invalidator.shared_clear().await {
            tracing::warn!(%error, "shared deploy copies could not be cleared on listener reconnect; retrying the connection");
            return Err(error);
        }
        loop {
            let notification = listener.recv().await.map_err(|e| e.to_string())?;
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
        state.entries.remove(&(tenant.to_owned(), app.to_owned()));
        state.generation = state.generation.wrapping_add(1);
    }
    pub fn clear(&self) {
        let mut state = self.cache.state.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.clear();
        state.generation = state.generation.wrapping_add(1);
    }
    async fn shared_clear(&self) -> Result<(), String> {
        if self.cache.backend.is_none() { return Ok(()); }
        Err("a transactional application invalidation cannot clear all shared keys; per-application epoch fencing is required before reconnect".into())
    }
    pub async fn repopulate(&self, tenant: &str, app: &str) {
        self.invalidate(tenant, app);
        let generation = self.cache.state.lock().unwrap_or_else(|e| e.into_inner()).generation;
                    match self.cache.owner_snapshot(tenant, app).await {
            Ok(snapshot) => {
                let value = self.cache.validate_snapshot(tenant, app, &snapshot);
                if let Ok(value) = value { self.cache.commit((tenant.to_owned(), app.to_owned()), value, generation); }
            }
            Err(error) => tracing::warn!(%tenant, %app, %error, "deploy app status invalidation reload failed"),
        }
    }
}

#[derive(Clone)]
pub struct PolicyCache {
    source: Arc<dyn DeployAppSource>,
    state: Arc<Mutex<CacheState>>,
    ttl: Duration,
    capacity: usize,
    timeout: Duration,
    backend: Option<Arc<dyn RefreshBackend>>,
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
            routes: Arc::new(std::sync::RwLock::new(None)),
        })
    }

    pub fn invalidator(&self) -> Invalidator {
        Invalidator { cache: Arc::new(Self { source: Arc::clone(&self.source), state: Arc::clone(&self.state), ttl: self.ttl, capacity: self.capacity, timeout: self.timeout, backend: self.backend.clone(), routes: Arc::clone(&self.routes) }) }
    }

    pub async fn with_redis(self: &Arc<Self>, environment: &str) -> Result<Arc<Self>, String> {
        let url = std::env::var("SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL")
            .map_err(|_| "deploy status Redis requires SDKWORK_API_CLOUD_GATEWAY_WEB_REDIS_URL".to_owned())?;
        self.clone_with_redis(environment, url.trim()).await
    }
    pub async fn clone_with_redis(self: &Arc<Self>, environment: &str, url: &str) -> Result<Arc<Self>, String> {
        if url.trim().is_empty() { return Err("deploy status Redis URL must not be empty".into()); }
        let backend = RedisRefreshBackend::connect(url.trim(), environment).await?;
        let mut result = Self { backend: Some(Arc::new(backend)), ..self.clone_for_shared() };
        result.initialise_fresh();
        Ok(Arc::new(result))
    }
    fn initialise_fresh(&mut self) {
        self.state = Arc::new(Mutex::new(CacheState { entries: HashMap::new(), generation: 0 }));
    }
    fn clone_for_shared(self: &Arc<Self>) -> Self {
        Self { source: Arc::clone(&self.source), state: Arc::clone(&self.state), ttl: self.ttl,
            capacity: self.capacity,
            backend: self.backend.clone(),
            timeout: self.timeout, routes: Arc::clone(&self.routes) }
    }

    async fn load(&self, key: (String, String), generation: u64) -> Result<Option<DeployApplication>, String> {
        let (tenant, app) = (&key.0, &key.1);
        if let Some(backend) = &self.backend {
            match backend.read(tenant, app, self.ttl.as_millis() as u64).await {
                Ok(Some(snapshot)) if snapshot.revision > 0 && snapshot.uuid.is_some() => {
                    if let Some(value) = self.validate_snapshot(tenant, app, &snapshot)? {
                        self.commit_at_revision(key, Some(value.clone()), generation, snapshot.revision as u64, self.ttl.as_millis() as u64);
                        return Ok(Some(value));
                    }
                }
                Ok(_) => {}
                Err(_) => tracing::warn!(%tenant, %app, "deploy status shared cache unavailable; reloading owner"),
            }
        }
        let snapshot = self.owner_snapshot(tenant, app).await?;
        let Some(value) = self.validate_snapshot(tenant, app, &snapshot)? else {
            return Ok(None);
        };
        if snapshot.revision > 0 {
            if let Some(backend) = &self.backend {
                match backend.acquire_lease(tenant, app, self.timeout.as_millis() as u64).await {
                    Ok(Some(owner)) => {
                        let published = backend.publish(
                            crate::deploy_app_refresh::LeaseKey { tenant, app, owner: &owner },
                            &snapshot, self.ttl.as_millis() as u64,
                        ).await;
                        if published != Ok(true) {
                            tracing::warn!(%tenant, %app, "deploy status was not published to shared cache");
                        }
                    }
                    Ok(None) => tracing::debug!(%tenant, %app, "deploy status refresh already owned by another gateway"),
                    Err(error) => tracing::warn!(%tenant, %app, %error, "deploy status lease unavailable"),
                }
            }
        }
        self.commit_at_revision(key, Some(value.clone()), generation, u64::from(snapshot.revision > 0), self.ttl.as_millis() as u64);
        Ok(Some(value))
    }
    fn validate_snapshot(&self, tenant: &str, app: &str, snapshot: &AdmissionSnapshot) -> Result<Option<DeployApplication>, String> {
        let Some(loaded) = &snapshot.application else { return Ok(None); };
        if snapshot.revision < 0 || loaded.id != app || loaded.tenant_id != tenant
            || snapshot.uuid.as_deref().is_none_or(|uuid| uuid.is_empty())
            || !matches!(loaded.app_status.as_str(), "ACTIVE" | "DRAFT" | "PAUSED" | "ARCHIVED")
        { return Err("invalid deploy status owner snapshot".into()); }
        Ok(Some(loaded.clone()))
    }
    async fn owner_snapshot(&self, tenant: &str, app: &str) -> Result<AdmissionSnapshot, String> {
        let future = self.source.snapshot(tenant, app);
        tokio::time::timeout(self.timeout, future).await
            .map_err(|_| "deploy application lookup timed out".to_owned())?
    }
    pub async fn invalidate_shared(&self, tenant: &str, app: &str) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.entries.remove(&(tenant.to_owned(), app.to_owned()));
            state.generation = state.generation.wrapping_add(1);
        }
        if let Some(backend) = &self.backend {
            let future = backend.invalidate(tenant, app);
            tokio::time::timeout(self.timeout, future).await
                .map_err(|_| "deploy shared invalidation timed out".to_owned())??;
        }
        Ok(())
    }

    /// A test clock may scale the refresh period without changing production's
    /// 900-second default. Returns a task owned by the caller/test.
    pub fn start_periodic(self: &Arc<Self>, period: Duration, notify: Arc<tokio::sync::Notify>) -> tokio::task::JoinHandle<()> {
        let cache = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let expired: Vec<_> = {
                    let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
                    let keys: Vec<_> = state.entries.iter().filter(|(_, item)| item.expires_at <= Instant::now()).map(|(key, _)| key.clone()).collect();
                    for key in &keys { state.entries.remove(key); }
                    keys
                };
                for (tenant, app) in expired {
                    if let Err(error) = cache.refresh(&tenant, &app).await {
                        tracing::warn!(%tenant, %app, %error, "deploy application periodic refresh failed; old entry will not be served past its deadline");
                    }
                }
                notify.notify_one();
            }
        })
    }

    fn lookup(&self, key: &(String, String)) -> Lookup {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.get(key).filter(|entry| entry.expires_at > Instant::now()) {
            return Lookup::Hit(entry.application.clone());
        }
        state.entries.remove(key);
        Lookup::Miss(state.generation)
    }

    fn commit_at_revision(&self, key: (String, String), application: Option<DeployApplication>, generation: u64, revision: u64, ttl_ms: u64) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.generation != generation { return false; }
        if state.entries.get(&key).is_some_and(|entry| entry.revision > revision) { return false; }
        let now = Instant::now();
        state.entries.retain(|_, item| item.expires_at > now);
        if !state.entries.contains_key(&key) && state.entries.len() >= self.capacity {
            if let Some(oldest) = state.entries.iter().min_by_key(|(_, item)| item.expires_at).map(|(key, _)| key.clone()) {
                state.entries.remove(&oldest);
            }
        }
        state.entries.insert(key, Entry { application, expires_at: now + Duration::from_millis(ttl_ms).min(self.ttl), revision });
        true
    }

    pub async fn refresh(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String> {
        let key = (tenant.to_owned(), app.to_owned());
        let generation = self.state.lock().unwrap_or_else(|e| e.into_inner()).generation;
        self.load(key, generation).await
    }

    pub fn start_background(
        self: &Arc<Self>,
    ) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
        let expire = self.start_periodic(self.ttl, Arc::new(tokio::sync::Notify::new()));
        let listener_cache = Arc::clone(self);
        let listener = tokio::spawn(async move {
            loop {
                let invalidator = listener_cache.invalidator();
                if let Err(error) = listener_cache.source.listen(invalidator).await {
                    tracing::warn!(%error, "deploy application invalidation listener disconnected; retrying");
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => return,
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {},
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

    async fn check(&self, tenant_id: &str, app_id: &str) -> Result<DeployApplication, DeployAppError> {
        let key = (tenant_id.to_owned(), app_id.to_owned());
        let result = match self.lookup(&key) {
            Lookup::Hit(application) => return application.ok_or(DeployAppError::NotFound),
            Lookup::Miss(generation) => self.load(key, generation).await,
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
