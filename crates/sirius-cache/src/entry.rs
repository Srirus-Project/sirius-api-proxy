//! What a backend stores for a key: the value with the end of both of its lifetimes.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Cached {
    pub value: Value,
    /// Past its lifetime, but still within the window in which it may be served.
    pub stale: bool,
}
#[derive(Serialize, Deserialize)]
struct Entry {
    expires_ms: u64,
    #[serde(default)]
    retain_ms: u64,
    value: Value,
}
/// The stored form of a value that is fresh for `ttl` and kept for `stale` more milliseconds.
pub(crate) fn encode(value: &Value, ttl: u64, stale: u64) -> Option<Vec<u8>> {
    let expires_ms = now_ms().saturating_add(ttl);
    serde_json::to_vec(&Entry {
        expires_ms,
        retain_ms: expires_ms.saturating_add(stale),
        value: value.clone(),
    })
    .ok()
}
/// A stored entry that is still retained.
pub(crate) fn decode(bytes: &[u8]) -> Option<Cached> {
    let entry: Entry = serde_json::from_slice(bytes).ok()?;
    let now = now_ms();
    (entry.retain_ms.max(entry.expires_ms) > now).then_some(Cached {
        stale: entry.expires_ms <= now,
        value: entry.value,
    })
}
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
