//! Entries in this process, bounded in number and size.
use crate::entry::{decode, Cached};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

pub(crate) struct Memory {
    max_entries: usize,
    max_bytes: usize,
    entries: Mutex<Entries>,
}
/// Entries are shared handles, so a read parses outside the region-wide lock.
#[derive(Default)]
struct Entries {
    by_key: BTreeMap<String, Arc<[u8]>>,
    bytes: usize,
}
impl Memory {
    pub(crate) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
            entries: Default::default(),
        }
    }
    pub(crate) fn get(&self, key: &str) -> Option<Cached> {
        let bytes = self.entries.lock().ok()?.by_key.get(key)?.clone();
        let cached = decode(&bytes);
        if cached.is_none() {
            // Hard-expired: drop it unless a newer fill has replaced it meanwhile.
            let mut entries = self.entries.lock().ok()?;
            if entries
                .by_key
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(current, &bytes))
            {
                entries.by_key.remove(key);
                entries.bytes -= bytes.len();
            }
        }
        cached
    }
    pub(crate) fn put(&self, key: String, bytes: Vec<u8>) {
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if let Some(old) = entries.by_key.remove(&key) {
            entries.bytes -= old.len();
        }
        while entries.by_key.len() >= self.max_entries
            || entries.bytes + bytes.len() > self.max_bytes
        {
            let Some((_, removed)) = entries.by_key.pop_first() else {
                break;
            };
            entries.bytes -= removed.len();
        }
        entries.bytes += bytes.len();
        entries.by_key.insert(key, bytes.into());
    }
}
