//! Installs what another service, the owner, publishes: its manifest is pinned, and only the tables
//! that the installed snapshot does not have are loaded.
//!
//! [`Syncer::update_once`] is one pass, [`Syncer::run`] repeats it.

mod config;
mod error;
mod owner;
mod syncer;
mod worker;

pub use config::{Config, Settings};
pub use error::Error;
pub use syncer::{Details, Syncer};
