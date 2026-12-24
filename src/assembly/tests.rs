//! Services with several parts: regions beside each other, their routes, their workers and the
//! standalone registry. What one crate does alone is tested in that crate.
//!
//! These tests stay in one binary with those of `config` and `cli`, because the locks of the testkit
//! and the gates of the process for Master reads only work within one process.

mod accounts;
mod capabilities;
mod compression;
mod contracts;
mod credentials;
mod deployment;
mod diagnostics;
mod dispatch_worker;
mod global_accounts;
mod health;
mod internal_listener;
mod log_context;
mod master_publication;
mod master_routes;
mod master_sync;
mod master_update;
mod metrics;
mod regions;
mod routes;
mod secrets;
mod workers;
