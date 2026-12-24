//! The optional PostgreSQL mirror of the Master store: verified, generic documents in the tables
//! of this service, written in single transactions, and the bounded reads of them.
//!
//! The statements, the lock of the writers, the key of a scope and the digest of a migration plan
//! are shared with the databases and the running copies of earlier releases.

mod config;
mod error;
mod history;
mod import;
mod migrate;
mod publish;
mod reader;
mod schema;
mod snapshot;
mod writer;

pub use config::Config;
pub use error::Error;
pub use history::{HistoryEntry, HistoryPage};
pub use import::Import;
pub use migrate::{migrate_history, MigrationReceipt};
pub use publish::{publish, verify_current, Receipt};
pub use reader::Reader;

/// Settings for the tests of every crate that uses the mirror.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod tests;

/// For the test that compares the digest with an independent vector.
#[cfg(any(test, feature = "test-support"))]
pub use migrate::migration_plan_digest;
