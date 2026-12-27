//! Distributed L2 publication and leases. Owners publish whole snapshots under
//! an epoch-checked lease; readers check the namespace generation and freshness.
//! Cache hits remain subject to the local freshness deadline and fail closed.

use crate::deploy_app_admission::cache_capacity;
use crate::deploy_app_admission::{
    AdmissionSnapshot, DeployAppSource, PolicyCache, RefreshBackend as CacheRefreshBackend,
};
use async_trait::async_trait;
use redis::Script;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[async_trait]
pub trait RefreshBackend: Send + Sync {
    async fn read(
        &self,
        tenant: &str,
        app: &str,
        max_ttl_ms: u64,
    ) -> Result<Option<(AdmissionSnapshot, u64)>, String>;
    async fn acquire_lease(
        &self,
        tenant: &str,
        app: &str,
        lease_ms: u64,
    ) -> Result<Option<String>, String>;
    async fn publish(
        &self,
        key: LeaseKey<'_>,
        snapshot: &AdmissionSnapshot,
        ttl_ms: u64,
    ) -> Result<bool, String>;
    async fn publish_revision(
        &self,
        key: LeaseKey<'_>,
        snapshot: &AdmissionSnapshot,
        ttl_ms: u64,
        revision: i64,
    ) -> Result<bool, String>;
    async fn release(&self, key: LeaseKey<'_>) -> Result<(), String>;
    async fn invalidate(&self, tenant: &str, app: &str) -> Result<(), String>;
    /// Per-key invalidation stamp. Unlike the presence of a value, this stamp
    /// survives a refresh of a key with no application row (negative cache).
    async fn fence(&self, tenant: &str, app: &str) -> Result<u64, String>;
    async fn clear(&self) -> Result<(), String>;
    fn foreign_epoch(&self) -> String;
    fn generation(&self) -> String;
}

#[async_trait]
impl CacheRefreshBackend for RedisRefreshBackend {
    async fn read(
        &self,
        tenant: &str,
        app: &str,
        max_ttl_ms: u64,
    ) -> Result<Option<(AdmissionSnapshot, u64)>, String> {
        if tenant.is_empty() || app.is_empty() {
            return Err("incomplete deploy cache key".into());
        }
        let row: Option<(String, String)> = self
            .command(
                &self.scripts[0],
                READ,
                &[
                    self.key(tenant, app, "value"),
                    self.key(tenant, app, "epoch"),
                    self.key("", "", "generation"),
                ],
                (max_ttl_ms,),
            )
            .await?;
        let Some((encoded, remaining)) = row else {
            return Ok(None);
        };
        if encoded.is_empty() || remaining.is_empty() {
            return Err("invalid deploy cache record".into());
        }
        let remaining: u64 = remaining
            .parse()
            .map_err(|_| "invalid deploy cache TTL".to_owned())?;
        if remaining == 0 || remaining > max_ttl_ms || remaining > 86_400_000 {
            return Err("invalid deploy cache TTL".into());
        }
        let snapshot: AdmissionSnapshot =
            serde_json::from_str(&encoded).map_err(|_| "invalid deploy cache record".to_owned())?;
        if snapshot.uuid.as_deref().is_none_or(str::is_empty)
            || snapshot
                .application
                .as_ref()
                .is_some_and(|a| a.tenant_id != tenant || a.id != app)
        {
            return Err("invalid deploy cache identity".into());
        }
        Ok(Some((snapshot, remaining)))
    }
    async fn acquire_lease(
        &self,
        tenant: &str,
        app: &str,
        lease_ms: u64,
    ) -> Result<Option<String>, String> {
        if tenant.is_empty() || app.is_empty() || !(1..=120_000).contains(&lease_ms) {
            return Err("invalid deploy lease parameters".into());
        }
        let mut random = [0u8; 16];
        getrandom::getrandom(&mut random)
            .map_err(|_| "deploy lease identity unavailable".to_owned())?;
        let owner = random
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
            .to_ascii_uppercase();
        let lease_key = self.key(tenant, app, "lease");
        let acquired: i64 = self
            .command(&self.scripts[1], ACQUIRE, &[lease_key], (&owner, lease_ms))
            .await?;
        Ok((acquired == 1).then_some(owner))
    }
    async fn publish(
        &self,
        key: LeaseKey<'_>,
        snapshot: &AdmissionSnapshot,
        ttl_ms: u64,
    ) -> Result<bool, String> {
        self.publish_revision(key, snapshot, ttl_ms, snapshot.revision)
            .await
    }
    async fn publish_revision(
        &self,
        key: LeaseKey<'_>,
        snapshot: &AdmissionSnapshot,
        ttl_ms: u64,
        revision: i64,
    ) -> Result<bool, String> {
        if !(1..=86_400_000).contains(&ttl_ms)
            || revision <= 0
            || key.owner.is_empty()
            || (key.epoch == 0 && snapshot.application.is_some())
            || snapshot.uuid.as_deref().is_none_or(str::is_empty)
            || self
                .policy
                .validate_snapshot(key.tenant, key.app, snapshot)
                .is_err()
        {
            return Err("invalid deploy publication".into());
        }
        let mut snapshot = snapshot.clone();
        snapshot.revision = if snapshot.application.is_none() {
            0
        } else {
            revision
        };
        let encoded = serde_json::to_string(&snapshot)
            .map_err(|_| "deploy cache record encoding failed".to_owned())?;
        let published: i64 = self
            .command(
                &self.scripts[2],
                PUBLISH,
                &[
                    self.key(key.tenant, key.app, "lease"),
                    self.key(key.tenant, key.app, "value"),
                    self.key(key.tenant, key.app, "epoch"),
                    self.key("", "", "generation"),
                ],
                (key.owner, encoded, ttl_ms, key.epoch),
            )
            .await?;
        Ok(published == 1)
    }
    async fn release(&self, key: LeaseKey<'_>) -> Result<(), String> {
        let _ = self.release_key(key).await?;
        Ok(())
    }
    async fn invalidate(&self, tenant: &str, app: &str) -> Result<(), String> {
        if tenant.is_empty() || app.is_empty() {
            return Err("incomplete deploy invalidation key".into());
        }
        let _: i64 = self
            .command(
                &self.scripts[4],
                INVALIDATE,
                &[
                    self.key(tenant, app, "value"),
                    self.key(tenant, app, "epoch"),
                ],
                &[""],
            )
            .await?;
        Ok(())
    }
    fn foreign_epoch(&self) -> String {
        self.foreign_epoch.clone()
    }
    fn generation(&self) -> String {
        self.foreign_epoch.clone()
    }
    async fn fence(&self, tenant: &str, app: &str) -> Result<u64, String> {
        if tenant.is_empty() || app.is_empty() {
            return Err("incomplete deploy invalidation key".into());
        }
        let result: i64 = self
            .command(
                &self.scripts[4],
                INVALIDATE,
                &[
                    self.key(tenant, app, "value"),
                    self.key(tenant, app, "epoch"),
                ],
                &[""],
            )
            .await?;
        result.try_into().map_err(|_| "invalid deploy epoch".into())
    }
    async fn clear(&self) -> Result<(), String> {
        let cleared: i64 = self.command(
            &self.scripts[5],
            "local generation=redis.call('INCR',KEYS[1]); local keys=redis.call('KEYS',ARGV[1]); for _, key in ipairs(keys) do redis.call('DEL',key) end; return generation",
            &[self.key("", "", "generation")],
            (&format!("{}:*", self.prefix),),
        ).await?;
        let _ = cleared;
        Ok(())
    }
}
#[derive(Clone, Copy)]
pub struct LeaseKey<'a> {
    pub tenant: &'a str,
    pub app: &'a str,
    pub owner: &'a str,
    pub epoch: u64,
}
const READ: &str = r#"
local v = redis.call('GET', KEYS[1])
if not v then return nil end
local epoch = redis.call('GET', KEYS[2])
local generation = redis.call('GET', KEYS[3]) or '0'
if not epoch then return nil end
if #generation > 24 or not string.match(generation, '^[0-9]+$') then return nil end
if not string.find(cjson.encode({epoch,generation}), '"'..generation..'"', 1, true) then return nil end
local ttl = redis.call('PTTL', KEYS[1])
if ttl <= 0 then return nil end
if ttl > tonumber(ARGV[1]) then return redis.error_reply('deploy cache TTL exceeds configured maximum') end
return {v, tostring(ttl)}
"#;
const ACQUIRE: &str = r#"
if redis.call('SET', KEYS[1], ARGV[1], 'NX', 'PX', ARGV[2]) then return 1 end
return 0
"#;
const PUBLISH: &str = r#"
if redis.call('GET', KEYS[1]) ~= ARGV[1] then return 0 end
if redis.call('GET', KEYS[3]) ~= ARGV[4] then return 0 end
if redis.call('PTTL', KEYS[1]) <= 0 then return 0 end
local generation = redis.call('GET', KEYS[4]) or '0'
if #generation > 24 or not string.match(generation, '^[0-9]+$') then return 0 end
if not string.find(cjson.encode({ARGV[4],generation}), '"'..generation..'"', 1, true) then return 0 end
local snapshot = cjson.decode(ARGV[2])
local rev = type(snapshot.revision) == 'string' and tonumber(snapshot.revision) or snapshot.revision
if type(rev) ~= 'number' or rev < 0 or rev ~= math.floor(rev) then return 0 end
local is_absent = snapshot.application == nil or snapshot.application == cjson.null
if is_absent and (rev ~= 0 or type(snapshot.uuid) ~= 'string' or not string.match(snapshot.uuid, '^absent%-[1-9][0-9]*$')) then return 0 end
local stored = redis.call('SET', KEYS[2], ARGV[2], 'NX', 'PX', ARGV[3])
if not stored then
    local current = tonumber(cjson.decode(redis.call('GET', KEYS[2])).revision)
    if current == nil or current > rev then return 0 end
    local current=tonumber(cjson.decode(redis.call('GET', KEYS[2])).revision)
    if current == nil or not (is_absent and current == 0 or not is_absent and current <= rev) then return 0 end
    redis.call('SET', KEYS[2], ARGV[2], 'PX', ARGV[3])
end
redis.call('DEL', KEYS[1])
return 1
"#;
const RELEASE: &str = r#"
if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('DEL', KEYS[1]) end
return 0
"#;
const INVALIDATE: &str = r#"
redis.call('DEL', KEYS[1])
return redis.call('INCR', KEYS[2])
"#;
const CLEAR: &str = r#"
return redis.call('INCR', KEYS[1])
"#;

#[derive(Clone)]
pub struct RedisRefreshBackend {
    conn: redis::aio::ConnectionManager,
    prefix: Arc<str>,
    scripts: [Script; 6],
    foreign_epoch: String,
    policy: Arc<crate::deploy_app_admission::PolicyCache>,
}
impl RedisRefreshBackend {
    async fn expire_records(
        &self,
        tenant: &str,
        app: &str,
        max_ttl: Duration,
    ) -> Result<(), String> {
        let ttl = i64::try_from(max_ttl.as_millis())
            .unwrap_or(i64::MAX)
            .clamp(1, 86_400_000);
        let _: i64 = self.command(&self.scripts[0],
            "local ttl=redis.call('PTTL',KEYS[1]); if ttl > tonumber(ARGV[1]) then redis.call('PEXPIRE',KEYS[1],ARGV[1]) end; return ttl",
            &[self.key(tenant, app, "value")], (ttl,)).await?;
        Ok(())
    }
    pub async fn connect(
        url: &str,
        environment: &str,
        source: Arc<dyn DeployAppSource>,
        ttl_sec: u64,
        capacity: usize,
    ) -> Result<Self, String> {
        let policy = PolicyCache::new(source, ttl_sec, capacity);
        let mut backend = Self::connect_staged(url.trim(), environment, policy.clone()).await?;
        backend.policy = policy.clone_with_redis(url.trim(), environment).await?;
        Ok(backend)
    }
    pub(crate) async fn connect_staged(
        url: &str,
        environment: &str,
        policy: Arc<PolicyCache>,
    ) -> Result<Self, String> {
        if environment.trim().is_empty()
            || environment.chars().count() > 64
            || !environment
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err("deploy status cache needs an isolated alphanumeric, dash or underscore environment namespace".into());
        }
        let client: redis::Client = redis::Client::open(url)
            .map_err(|_| "deploy status cache Redis URL is invalid".to_owned())?;
        let config = redis::aio::ConnectionManagerConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(2)))
            .set_response_timeout(Some(Duration::from_secs(2)))
            .set_number_of_retries(0);
        let conn: redis::aio::ConnectionManager = tokio::time::timeout(
            Duration::from_secs(3),
            redis::aio::ConnectionManager::new_with_config(client.clone(), config.clone()),
        )
        .await
        .map_err(|_| "deploy status cache Redis connection timed out".to_owned())?
        .map_err(|_| "deploy status cache Redis connection failed".to_owned())?;
        let mut client = tokio::time::timeout(
            Duration::from_secs(2),
            redis::aio::ConnectionManager::new_with_config(client, config),
        )
        .await
        .map_err(|_| "deploy cache Redis metadata connection timeout".to_owned())?
        .map_err(|_| "deploy cache Redis metadata connection failed".to_owned())?;
        let generation: Option<String> = tokio::time::timeout(
            Duration::from_secs(2),
            redis::cmd("GET")
                .arg(format!(
                    "sdkwork:gateway:deploy-status:v1:{environment}:generation::"
                ))
                .query_async(&mut client),
        )
        .await
        .map_err(|_| "deploy cache Redis generation timeout".to_owned())?
        .map_err(|_| "deploy cache Redis generation failed".to_owned())?;
        let foreign_epoch = generation.as_deref().unwrap_or("0").to_owned();
        if foreign_epoch.is_empty()
            || foreign_epoch.len() > 24
            || !foreign_epoch.bytes().all(|b| b.is_ascii_digit())
        {
            return Err("invalid deploy cache Redis generation".into());
        }
        // Never overwrite an existing marker during connection initialization.
        // Older versions wrote more than one namespace key; publishing fences
        // the canonical marker before every shared write, so stale candidates
        // are harmless and can still be reset explicitly with clear().
        Ok(Self {
            conn,
            prefix: Arc::from(format!("sdkwork:gateway:deploy-status:v1:{environment}")),
            scripts: [READ, ACQUIRE, PUBLISH, RELEASE, INVALIDATE, CLEAR].map(Script::new),
            policy,
            foreign_epoch,
        })
    }
    fn key(&self, tenant: &str, app: &str, kind: &str) -> String {
        // Namespace generation has no tenant or application component.
        if kind == "generation" {
            return format!("{prefix}:generation::", prefix = self.prefix);
        }
        format!("{}:{kind}:{}:{}", self.prefix, tenant, app)
    }
    async fn release_key(&self, key: LeaseKey<'_>) -> Result<i64, String> {
        let lease = self.key(key.tenant, key.app, "lease");
        self.command(&self.scripts[3], RELEASE, &[lease], (key.owner,))
            .await
    }
    async fn eval<T: redis::FromRedisValue>(
        conn: &mut (impl redis::aio::ConnectionLike + Send),
        script: &str,
        keys: &[String],
        args: impl redis::ToRedisArgs,
    ) -> Result<T, String> {
        // One server-side evaluation; never retry an ambiguous write.
        let mut command = redis::Cmd::new();
        command.arg("EVAL").arg(script).arg(keys.len());
        for key in keys {
            command.arg(key);
        }
        args.write_redis_args(&mut command);
        let raw = conn.req_packed_command(&command);
        let value = tokio::time::timeout(Duration::from_secs(2), raw)
            .await
            .map_err(|_| "deploy cache Redis timeout".to_owned())?
            .map_err(|_| "deploy cache Redis transport failed".to_owned())?;
        redis::from_redis_value::<T>(value)
            .map_err(|_| "deploy status cache Redis command failed".to_owned())
    }
    async fn command<T: redis::FromRedisValue>(
        &self,
        _script: &Script,
        script_text: &str,
        keys: &[String],
        args: impl redis::ToRedisArgs,
    ) -> Result<T, String> {
        let mut conn = self.conn.clone();
        Self::eval(&mut conn, script_text, keys, args).await
    }
}
