//! The Master snapshot store on disk: manifests, decoding, import, publication through CURRENT,
//! tables, history, retention, bundles and the process-wide read gates. No network, SQL or HTTP.
//!
//! The modules depend on each other in one direction only; `src/tests/modules.rs` holds their order.

pub mod admission;
pub mod bundle;
mod chain;
pub mod decoder;
pub mod error;
mod files;
pub mod history;
pub mod import;
pub mod json_shape;
pub mod limits;
pub mod manifest;
pub mod published;
pub mod retention;
mod rijndael;
pub mod snapshot;
pub mod store;
pub mod tables;

/// Snapshots, histories and encrypted tables for the tests of every crate that uses the store.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod tests;

/// For tests that check the records of the chain or measure the cipher alone.
#[cfg(any(test, feature = "test-support"))]
pub use {
    chain::{retention_boundary, Publication},
    rijndael::Rijndael256,
};
