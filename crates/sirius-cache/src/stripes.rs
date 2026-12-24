//! A bounded number of locks for an unbounded number of keys.
use std::sync::Arc;
use tokio::sync::{Mutex, OwnedMutexGuard};

/// Keys that share a stripe wait for each other, which costs time but is never wrong.
pub(crate) struct Stripes(Vec<Arc<Mutex<()>>>);
impl Stripes {
    pub(crate) fn new() -> Self {
        Self((0..64).map(|_| Default::default()).collect())
    }
    pub(crate) async fn lock(&self, key: &str) -> OwnedMutexGuard<()> {
        self.stripe(key).lock_owned().await
    }
    pub(crate) fn try_lock(&self, key: &str) -> Option<OwnedMutexGuard<()>> {
        self.stripe(key).try_lock_owned().ok()
    }
    fn stripe(&self, key: &str) -> Arc<Mutex<()>> {
        let hash = key.bytes().fold(0usize, |h, byte| {
            h.wrapping_mul(31).wrapping_add(byte as usize)
        });
        self.0[hash % self.0.len()].clone()
    }
}
