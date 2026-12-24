//! The cache in front of the calls: which answers are kept, for how long and by whom they are
//! renewed.
use crate::{
    config::{Config, Route},
    entry::{encode, Cached},
    memory::Memory,
    redis::Redis,
    stripes::Stripes,
};
use serde_json::Value;
use sirius_core::error::AppError;
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::OwnedMutexGuard;

pub struct Cache {
    /// `None` when the cache is disabled.
    storage: Option<Storage>,
    fills: Stripes,
    refreshes: Stripes,
}
struct Storage {
    backend: Backend,
    ttl_ms: u64,
    route_ttl_ms: BTreeMap<Route, u64>,
    stale_ms: u64,
    max_entry_bytes: usize,
}
enum Backend {
    Memory(Memory),
    Redis(Redis),
}
impl Storage {
    fn new(config: Config) -> Result<Option<Self>, AppError> {
        Ok(match config {
            Config::Disabled => None,
            Config::Memory {
                ttl_ms,
                stale_while_revalidate_ms,
                route_ttl_ms,
                max_entries,
                max_bytes,
                max_entry_bytes,
            } => Some(Self {
                backend: Backend::Memory(Memory::new(max_entries, max_bytes)),
                ttl_ms,
                route_ttl_ms,
                stale_ms: stale_while_revalidate_ms,
                max_entry_bytes,
            }),
            Config::Redis {
                url_env,
                namespace,
                ttl_ms,
                stale_while_revalidate_ms,
                route_ttl_ms,
                max_entry_bytes,
                operation_timeout_ms,
            } => Some(Self {
                backend: Backend::Redis(Redis::new(
                    &url_env,
                    namespace,
                    max_entry_bytes,
                    Duration::from_millis(operation_timeout_ms),
                )?),
                ttl_ms,
                route_ttl_ms,
                stale_ms: stale_while_revalidate_ms,
                max_entry_bytes,
            }),
        })
    }
    async fn put(&self, key: String, value: &Value, ttl: u64) {
        let Some(bytes) = encode(value, ttl, self.stale_ms) else {
            return;
        };
        if bytes.len() > self.max_entry_bytes {
            return;
        }
        match &self.backend {
            Backend::Memory(memory) => memory.put(key, bytes),
            Backend::Redis(redis) => {
                let keep = ttl.saturating_add(self.stale_ms);
                redis.put(&key, bytes, keep).await;
            }
        }
    }
}
impl Cache {
    pub fn new(config: Config) -> Result<Self, AppError> {
        config.validate()?;
        Ok(Self {
            storage: Storage::new(config)?,
            fills: Stripes::new(),
            refreshes: Stripes::new(),
        })
    }
    /// The lifetime of answers of the RPC, if they are kept at all.
    pub fn ttl(&self, rpc: &str) -> Option<u64> {
        let route = Route::from_rpc(rpc)?;
        let storage = self.storage.as_ref()?;
        let ttl = *storage.route_ttl_ms.get(&route).unwrap_or(&storage.ttl_ms);
        (ttl > 0).then_some(ttl)
    }
    pub fn stale_window(&self) -> u64 {
        self.storage.as_ref().map_or(0, |storage| storage.stale_ms)
    }
    pub fn try_refresh_guard(&self, key: &str) -> Option<OwnedMutexGuard<()>> {
        self.refreshes.try_lock(key)
    }
    /// Bounded striped locks coalesce fills within one region/process.
    pub async fn fill_guard(&self, key: &str) -> OwnedMutexGuard<()> {
        self.fills.lock(key).await
    }
    /// The value of a fresh entry.
    pub async fn get(&self, key: &str) -> Option<Value> {
        self.get_with_state(key)
            .await
            .filter(|entry| !entry.stale)
            .map(|entry| entry.value)
    }
    /// A retained entry, fresh or stale.
    pub async fn get_with_state(&self, key: &str) -> Option<Cached> {
        match &self.storage.as_ref()?.backend {
            Backend::Memory(memory) => memory.get(key),
            Backend::Redis(redis) => redis.get(key).await,
        }
    }
    /// The first retained entry (fresh or stale) among `keys`, in order.
    pub async fn get_any_with_state(&self, keys: &[String]) -> Option<Cached> {
        match &self.storage.as_ref()?.backend {
            Backend::Memory(memory) => keys.iter().find_map(|key| memory.get(key)),
            Backend::Redis(redis) => redis.first(keys).await,
        }
    }
    /// Keeps the value for the lifetime that applies without a route.
    pub async fn put(&self, key: String, value: &Value) {
        if let Some(storage) = &self.storage {
            storage.put(key, value, storage.ttl_ms).await;
        }
    }
    pub async fn put_route(&self, rpc: &str, key: String, value: &Value) {
        if let (Some(storage), Some(ttl)) = (&self.storage, self.ttl(rpc)) {
            storage.put(key, value, ttl).await;
        }
    }
}
