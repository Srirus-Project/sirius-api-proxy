//! The cache in front of the calls: which answers are kept, for how long and by whom they are
//! renewed.
use crate::{
    config::{Config, Route},
    entry::{encode, Cached},
    memory::Memory,
    metrics::{Metrics, Stored},
    redis::{Redis, Unavailable},
    stripes::Stripes,
};
use serde_json::Value;
use sirius_core::{error::AppError, region::Region};
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::OwnedMutexGuard;

pub struct Cache {
    /// `None` when the cache is disabled.
    storage: Option<Storage>,
    fills: Stripes,
    refreshes: Stripes,
    metrics: Metrics,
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
    fn new(config: Config, region: Region) -> Result<Option<Self>, AppError> {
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
                    region,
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
    async fn get(&self, key: &str) -> Result<Option<Cached>, Unavailable> {
        match &self.backend {
            Backend::Memory(memory) => Ok(memory.get(key)),
            Backend::Redis(redis) => redis.get(key).await,
        }
    }
    async fn first(&self, keys: &[String]) -> Result<Option<Cached>, Unavailable> {
        match &self.backend {
            Backend::Memory(memory) => Ok(keys.iter().find_map(|key| memory.get(key))),
            Backend::Redis(redis) => redis.first(keys).await,
        }
    }
    async fn put(&self, key: String, value: &Value, ttl: u64) -> Stored {
        let bytes = encode(value, ttl, self.stale_ms);
        let Some(bytes) = bytes.filter(|bytes| bytes.len() <= self.max_entry_bytes) else {
            return Stored::TooLarge;
        };
        match &self.backend {
            Backend::Memory(memory) => memory.put(key, bytes),
            Backend::Redis(redis) => {
                let keep = ttl.saturating_add(self.stale_ms);
                if let Err(Unavailable) = redis.put(&key, bytes, keep).await {
                    return Stored::Unavailable;
                }
            }
        }
        Stored::Kept
    }
}
impl Cache {
    /// `region` is only a name for the log and the metrics. The keys have to tell regions apart.
    pub fn new(config: Config, region: Region) -> Result<Self, AppError> {
        config.validate()?;
        Ok(Self {
            storage: Storage::new(config, region)?,
            fills: Stripes::new(),
            refreshes: Stripes::new(),
            metrics: Metrics::new(region),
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
    /// The value of a fresh entry, for a caller that has looked before: whether another call has stored it
    /// in the meantime.
    pub async fn get(&self, rpc: &str, key: &str) -> Option<Value> {
        let found = self.storage.as_ref()?.get(key).await;
        self.metrics.looked_again(rpc, &found);
        let entry = found.ok().flatten().filter(|entry| !entry.stale)?;
        Some(entry.value)
    }
    /// A retained entry, fresh or stale. A server that fails has none.
    pub async fn get_with_state(&self, rpc: &str, key: &str) -> Option<Cached> {
        let found = self.storage.as_ref()?.get(key).await;
        self.metrics.looked_up(rpc, &found);
        found.ok().flatten()
    }
    /// The first retained entry (fresh or stale) among `keys`, in order.
    pub async fn get_any_with_state(&self, rpc: &str, keys: &[String]) -> Option<Cached> {
        let found = self.storage.as_ref()?.first(keys).await;
        self.metrics.looked_up(rpc, &found);
        found.ok().flatten()
    }
    /// Keeps the value for the lifetime that applies to the RPC, if its answers are kept at all.
    pub async fn put_route(&self, rpc: &str, key: String, value: &Value) {
        if let (Some(storage), Some(ttl)) = (&self.storage, self.ttl(rpc)) {
            let stored = storage.put(key, value, ttl).await;
            self.metrics.stored(rpc, stored);
        }
    }
}
