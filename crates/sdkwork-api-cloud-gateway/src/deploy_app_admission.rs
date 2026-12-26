//! Gateway deployment: cache, source adapter, and outbound invalidation for the
//! framework-owned admission contract. Deploy's state machine stays with Deploy.

use async_trait::async_trait;
use sdkwork_web_core::{DeployAppError, DeployAppPolicy, DeployApplication, WebRequestPrincipal};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LOAD_SQL: &str = "SELECT CAST(a.id AS TEXT), CAST(a.tenant_id AS TEXT), a.app_status \
    FROM deploy_app a WHERE CAST(a.id AS TEXT) = $1 AND CAST(a.tenant_id AS TEXT) = $2 \
      AND a.deleted_at IS NULL";
const CHANNEL: &str = "sdkwork_deploy_app_changed";
pub const RUNTIME_MIGRATION: &str = "/backend/v3/api/apps";

#[async_trait]
pub trait DeployAppSource: Send + Sync {
    async fn load(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String>;
    async fn listen(&self, invalidator: Invalidator) -> Result<(), String> {
        let _ = invalidator;
        std::future::pending().await
    }
}

pub struct IamDeployCredentialValidator {
    issuers: Vec<String>,
}

impl IamDeployCredentialValidator {
    pub fn new(issuers: Vec<String>) -> Self { Self { issuers } }
}

#[async_trait]
impl sdkwork_web_core::DeployAppCredentialValidator for IamDeployCredentialValidator {
    async fn validate(
        &self,
        tenant: &str,
        app: &str,
        session: &str,
        raw_auth: &str,
        raw_access: &str,
    ) -> Result<(), sdkwork_web_core::WebFrameworkError> {
        let mut credential = sdkwork_iam_web_adapter::validated_deploy_credential(raw_auth, raw_access)
            .map_err(sdkwork_web_core::WebFrameworkError::invalid_credentials)?;
        if credential.tenant_id != tenant || credential.app_id != app || credential.session_id != session
            || credential.auth_audience != app || credential.access_audience != app
            || credential.auth_app_id != app || credential.access_app_id != app
            || credential.issuer != "sdkwork-iam-local"
            || !self.issuers.iter().any(|issuer| issuer == &credential.issuer)
            || credential.token_version != 1
        {
            return Err(sdkwork_web_core::WebFrameworkError::invalid_credentials("Dual-token deploy binding or issuer does not match"));
        }
        Ok(())
        // The admission gate reads its cache only after this validator has run.
    }
}

#[async_trait]
impl DeployAppSource for PgPool {
    async fn load(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String> {
        sqlx::query_as::<_, (String, String, String)>(LOAD_SQL)
            .bind(app).bind(tenant)
            .fetch_optional(self).await
            .map(|row| row.map(|(id, tenant_id, app_status)| DeployApplication { id, tenant_id, app_status }))
            .map_err(|error| error.to_string())
    }

    async fn listen(&self, invalidator: Invalidator) -> Result<(), String> {
        let mut listener = sqlx::postgres::PgListener::connect_with(self).await.map_err(|e| e.to_string())?;
        listener.listen(CHANNEL).await.map_err(|e| e.to_string())?;
        // A missed notification is covered by the bounded entry lifetime.
        // On reconnect, all entries are invalidated unconditionally.
        let cache = &invalidator.cache;
        let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.clear();
        state.generation = state.generation.wrapping_add(1);
        drop(state);
        loop {
            let notification = listener.recv().await.map_err(|e| e.to_string())?;
            let changed: Change = serde_json::from_str(notification.payload()).map_err(|_| "malformed deploy application change notification".to_owned())?;
            if changed.deploy_application_id > 0 && changed.tenant_id > 0 && changed.version > 0 {
                // Revalidate immediately; Deploy may publish the change before its transaction commits.
                // SELECT does not block on the uncommitted row in the caller's connection.
                tokio::time::sleep(Duration::from_millis(50)).await;
                invalidator.invalidate(&changed.tenant_id.to_string(), &changed.deploy_application_id.to_string());
            }
        }
    }
}

/// Shared PostgreSQL source adapters are independent of the gateway's cache.
/// Consumers can replace the cache or this transport without replacing the policy.
pub struct PostgresDeployAppSource {
    pool: PgPool,
}

impl PostgresDeployAppSource {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[async_trait]
impl DeployAppSource for PostgresDeployAppSource {
    async fn load(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String> {
        self.pool.load(tenant, app).await
    }
    async fn listen(&self, invalidator: Invalidator) -> Result<(), String> {
        self.pool.listen(invalidator).await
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
        self.cache.state.lock().unwrap_or_else(|e| e.into_inner()).entries.remove(&(tenant.to_owned(), app.to_owned()));
    }
}

#[derive(Clone)]
pub struct PolicyCache {
    source: Arc<dyn DeployAppSource>,
    state: Arc<Mutex<CacheState>>,
    ttl: Duration,
    capacity: usize,
    timeout: Duration,
    notify: Option<tokio::sync::Notify>,
    routes: std::sync::RwLock<Option<sdkwork_web_core::HttpRouteManifest>>,
}

struct CacheState {
    entries: HashMap<(String, String), Entry>,
    generation: u64,
}
#[derive(Clone)]
struct Entry {
    result: Result<Option<DeployApplication>, String>,
    expires_at: Instant,
}
enum Lookup {
    Hit(Result<Option<DeployApplication>, String>),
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
            notify: None,
            routes: std::sync::RwLock::new(None),
        })
    }

    pub fn invalidator(&self) -> Invalidator {
        Invalidator { cache: Arc::new(self.clone()) }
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
            return Lookup::Hit(entry.result.clone());
        }
        state.entries.remove(key);
        state.generation = state.generation.wrapping_add(1);
        Lookup::Miss(state.generation)
    }

    fn commit(&self, key: (String, String), result: Result<Option<DeployApplication>, String>, generation: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.generation != generation { return; }
        state.entries.retain(|_, item| item.expires_at > Instant::now());
        if state.entries.len() >= self.capacity {
            if let Some(oldest) = state.entries.iter().min_by_key(|(_, item)| item.expires_at.as_nanos()).map(|(key, _)| key.clone()) {
                state.entries.remove(&oldest);
            }
        }
        state.entries.insert(key, Entry { result, expires_at: Instant::now() + self.ttl });
    }

    pub async fn refresh(&self, tenant: &str, app: &str) -> Result<Option<DeployApplication>, String> {
        let key = (tenant.to_owned(), app.to_owned());
        let generation = self.state.lock().unwrap_or_else(|e| e.into_inner()).generation;
        let result = tokio::time::timeout(self.timeout, self.source.load(tenant, app)).await
            .map_err(|_| "deploy application lookup timed out".to_owned())?;
        self.commit(key, result.clone(), generation);
        result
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
        routes: Option<&sdkwork_web_core::HttpRouteManifest>,
    ) -> Result<DeployApplication, DeployAppError> {
        let own_management = matches!(principal.tenant_id(), "100001" | "1")
            && principal.organization_scope() == "0"
            && principal.tenancy.login_scope == sdkwork_web_core::WebLoginScope::Tenant
            && routes.is_some_and(|routes| routes.routes().iter().any(|route| route.path.starts_with(RUNTIME_MIGRATION)))
            && self.routes.read().unwrap_or_else(|e| e.into_inner()).as_ref()
                .is_some_and(|routes| routes.routes().iter().any(|route| route.path.starts_with(RUNTIME_MIGRATION)));
        if own_management {
            return Ok(DeployApplication {
                id: principal.app_id().to_owned(),
                tenant_id: principal.tenant_id().to_owned(),
                app_status: "ACTIVE".to_owned(),
            });
        }
        self.check(principal.tenant_id(), principal.app_id()).await
    }

    async fn check(&self, tenant_id: &str, app_id: &str) -> Result<DeployApplication, DeployAppError> {
        let key = (tenant_id.to_owned(), app_id.to_owned());
        let result = match self.lookup(&key) {
            Lookup::Hit(result) => result,
            Lookup::Miss(generation) => {
                let result = tokio::time::timeout(self.timeout, self.source.load(tenant_id, app_id)).await
                    .map_err(|_| "deploy application lookup timed out".to_owned())?;
                self.commit(key, result.clone(), generation);
                result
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
