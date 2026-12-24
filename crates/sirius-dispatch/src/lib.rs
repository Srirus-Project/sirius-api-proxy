//! Durable delivery of asset jobs to the asset updater.
//!
//! A [`worker`] asks its [`source`] what the game has, writes one identity for every configured target
//! into the [`outbox`] and carries each through its states with the client in [`jobs`]. Operators read
//! and repair the ledger through [`control`]; [`metrics`] has what the worker counts. Nothing here knows
//! the game or the HTTP routes.
//!
//! The ledger, its archive and the key of an identity are shared with the files and the asset updater
//! of earlier releases.

pub mod config;
pub mod control;
pub mod failure;
/// Identities and a source for the tests of every crate that uses the ledger or the worker.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
pub mod jobs;
pub mod metrics;
mod names;
pub mod outbox;
mod progress;
pub mod source;
#[cfg(test)]
mod tests;
pub mod worker;
