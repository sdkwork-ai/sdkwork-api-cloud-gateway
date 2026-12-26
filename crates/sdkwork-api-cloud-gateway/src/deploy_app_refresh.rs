//! Distributed L2 publication and leases. Owner version guards successful
//! publication; the backend applies only complete, bounded records. Cache hits
//! remain subject to the local freshness deadline and fail closed on errors.

use crate::deploy_app_admission::{AdmissionSnapshot, RefreshBackend as CacheRefreshBackend};
use async_trait::async_trait;
use redis::Script;
use std::{sync::Arc, time::Duration};

#[async_trait]
pub trait RefreshBackend: Send + Sync {
    async fn read(&self, tenant: &str, app: &str, max_ttl_ms: u64) -> Result<Option<AdmissionSnapshot>, String>;
    async fn acquire_lease(&self, tenant: &str, app: &str, lease_ms: u64) -> Result<Option<String>, String>;
    async fn publish(&self, key: LeaseKey<'_>, snapshot: &AdmissionSnapshot, ttl_ms: u64) -> Result<bool, String>;
    async fn release(&self, key: LeaseKey<'_>) -> Result<(), String>;
    async fn invalidate(&self, tenant: &str, app: &str) -> Result<(), String>;
}

#[async_trait]
impl CacheRefreshBackend for RedisRefreshBackend {
    async fn read(&self, tenant: &str, app: &str, max_ttl_ms: u64) -> Result<Option<AdmissionSnapshot>, String> {
        if tenant.is_empty() || app.is_empty() { return Err("incomplete deploy cache key".into()); }
        let row: Option<(String, String)> = self.command(&self.scripts[0], READ,
            &[self.key(tenant, app, "value")], (max_ttl_ms,)).await?;
        let Some((encoded, remaining)) = row else { return Ok(None); };
        let remaining: u64 = remaining.parse().map_err(|_| "invalid deploy cache TTL".to_owned())?;
        if remaining == 0 || remaining > max_ttl_ms || remaining > 86_400_000 {
            return Err("invalid deploy cache TTL".into());
        }
        let snapshot: AdmissionSnapshot = serde_json::from_str(&encoded)
            .map_err(|_| "invalid deploy cache record".to_owned())?;
        if snapshot.uuid.as_deref().is_none_or(str::is_empty) { return Err("incomplete deploy cache identity".into()); }
        Ok(Some(snapshot))
    }
    async fn acquire_lease(&self, tenant: &str, app: &str, lease_ms: u64) -> Result<Option<String>, String> {
        if tenant.is_empty() || app.is_empty() || !(1..=120_000).contains(&lease_ms) {
            return Err("invalid deploy lease parameters".into());
        }
        let mut random = [0u8; 16];
        getrandom::getrandom(&mut random).map_err(|_| "deploy lease identity unavailable".to_owned())?;
        let owner = random.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let lease_key = self.key(tenant, app, "lease");
        let acquired: i64 = self.command(&self.scripts[1], ACQUIRE,
            &[lease_key], (&owner, lease_ms)).await?;
        Ok((acquired == 1).then_some(owner))
    }
    async fn publish(&self, key: LeaseKey<'_>, snapshot: &AdmissionSnapshot, ttl_ms: u64) -> Result<bool, String> {
        if !(1..=86_400_000).contains(&ttl_ms) || snapshot.revision <= 0 || snapshot.uuid.as_deref().is_none_or(str::is_empty) {
            return Err("invalid deploy publication".into());
        }
        let encoded = serde_json::to_string(snapshot).map_err(|_| "deploy cache record encoding failed".to_owned())?;
        let lease_key = self.lease_key(key);
        let value_key = self.key(key.tenant, key.app, "value");
        let published: i64 = self.command(&self.scripts[2], PUBLISH,
            &[lease_key, value_key], (key.owner, encoded, ttl_ms)).await?;
        Ok(published == 1)
    }
    async fn release(&self, key: LeaseKey<'_>) -> Result<(), String> {
        let lease_key = self.lease_key(key);
        let _: i64 = self.command(&self.scripts[3], RELEASE, &[lease_key], (key.owner,)).await?;
        Ok(())
    }
    async fn invalidate(&self, tenant: &str, app: &str) -> Result<(), String> {
        if tenant.is_empty() || app.is_empty() { return Err("incomplete deploy invalidation key".into()); }
        let _: i64 = self.command(&self.scripts[4], INVALIDATE, &[
            self.key(tenant, app, "value"), self.key(tenant, app, "lease"), self.key(tenant, app, "epoch"),
        ], (86_400_000_u64,)).await?;
        Ok(())
    }
}
#[derive(Clone, Copy)]
pub struct LeaseKey<'a> { pub tenant: &'a str, pub app: &'a str, pub owner: &'a str }

const READ: &str = r#"
local v = redis.call('GET', KEYS[1])
if not v then return nil end
local ttl = redis.call('PTTL', KEYS[1])
if ttl <= 0 or ttl > tonumber(ARGV[1]) then redis.call('DEL', KEYS[1]); return nil end
return {v, tostring(ttl)}
"#;
const ACQUIRE: &str = r#"
if redis.call('SET', KEYS[1], ARGV[1], 'NX', 'PX', ARGV[2]) then return 1 end
return 0
"#;
const PUBLISH: &str = r#"
if redis.call('GET', KEYS[1]) ~= ARGV[1] then return 0 end
redis.call('SET', KEYS[2], ARGV[2], 'PX', ARGV[3])
redis.call('DEL', KEYS[1])
return 1
"#;
const RELEASE: &str = r#"
if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('DEL', KEYS[1]) end
return 0
"#;
const INVALIDATE: &str = r#"
redis.call('DEL', KEYS[1], KEYS[2])
redis.call('INCR', KEYS[3])
redis.call('PEXPIRE', KEYS[3], ARGV[1])
return 1
"#;

#[derive(Clone)]
pub struct RedisRefreshBackend {
    conn: redis::aio::ConnectionManager,
    prefix: Arc<str>,
    scripts: [Script; 5],
}
impl RedisRefreshBackend {
    pub async fn connect(url: &str, environment: &str) -> Result<Self, String> {
        if environment.trim().is_empty() || environment.chars().count() > 64
            || !environment.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        { return Err("deploy status cache needs an isolated alphanumeric, dash or underscore environment namespace".into()); }
        let client: redis::Client = redis::Client::open(url).map_err(|_| "deploy status cache Redis URL is invalid".to_owned())?;
        let config = redis::aio::ConnectionManagerConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(2)))
            .set_response_timeout(Some(Duration::from_secs(2)))
            .set_number_of_retries(0);
        let conn: redis::aio::ConnectionManager = tokio::time::timeout(Duration::from_secs(3), redis::aio::ConnectionManager::new_with_config(client, config))
            .await.map_err(|_| "deploy status cache Redis connection timed out".to_owned())?
            .map_err(|_| "deploy status cache Redis connection failed".to_owned())?;
        Ok(Self { conn, prefix: Arc::from(format!("sdkwork:gateway:deploy-status:v1:{environment}")),
            scripts: [READ, ACQUIRE, PUBLISH, RELEASE, INVALIDATE].map(Script::new) })
    }
    fn key(&self, tenant: &str, app: &str, kind: &str) -> String { format!("{}:{kind}:{}:{}", self.prefix, tenant, app) }
    fn lease_key(&self, key: LeaseKey<'_>) -> String { self.key(key.tenant, key.app, "lease") }
    async fn command<T: redis::FromRedisValue>(&self, script: &Script, script_text: &str, keys: &[String], args: impl redis::ToRedisArgs) -> Result<T, String> {
        // A Redis script is atomic on the server; repeated EVALSHA fallback must
        // not retry a successful publication with stale data.
        let mut conn = self.conn.clone();
        let evalsha = redis::cmd("EVALSHA").arg(script.get_hash()).arg(keys.len()).arg(keys).arg(&args).clone();
        let future = evalsha.query_async::<T>(&mut conn);
        match tokio::time::timeout(Duration::from_secs(2), future).await
            .map_err(|_| "deploy status cache Redis command timed out".to_owned())?
        {
            Ok(value) => Ok(value),
            Err(error) if error.kind() == redis::ErrorKind::Server(redis::ServerErrorKind::NoScript) => {
                // SCRIPT LOAD only installs an inert script, never replays an
                // uncertain write. The single CAS-decorated evaluation follows.
                let mut conn = self.conn.clone();
                let eval_cmd = redis::cmd("EVAL").arg(script_text).arg(keys.len()).arg(keys).arg(&args).clone();
                let eval = eval_cmd.query_async::<T>(&mut conn);
                tokio::time::timeout(Duration::from_secs(2), eval).await
                    .map_err(|_| "deploy status cache Redis script timed out".to_owned())?
                    .map_err(|_| "deploy status cache Redis script failed".to_owned())
            }
            Err(_) => Err("deploy status cache Redis command failed".to_owned()),
        }
    }
}
