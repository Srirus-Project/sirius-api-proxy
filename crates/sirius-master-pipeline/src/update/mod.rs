//! Installs the Master version that the game announces, from the manifest and the encrypted files on
//! the CDN of the region. There are no ZIP candidates and there is no automatic registration.
//!
//! [`MasterUpdater::update_once`] is one pass, [`MasterUpdater::run`] repeats it.

mod backoff;
mod config;
mod download;
mod error;
mod updater;
mod worker;

#[cfg(test)]
pub(crate) use backoff::Backoff;
pub use config::{MasterUpdateConfig, Secrets, Settings};
pub use error::UpdateError;
pub use updater::MasterUpdater;
