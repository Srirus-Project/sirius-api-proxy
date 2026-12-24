//! The response cache with its memory and Redis backends. The only crate that links Redis.
//!
//! Callers supply credential/protocol-scoped digests as keys, never raw credentials. A backend
//! that is unavailable behaves like an empty one, so it never fails a request. The metrics tell the two
//! apart, and the log names each outage once.

mod cache;
mod config;
mod entry;
mod memory;
mod metrics;
mod outage;
mod redis;
mod stripes;
#[cfg(test)]
mod tests;

pub use cache::Cache;
pub use config::{Config, Route};
pub use entry::Cached;
