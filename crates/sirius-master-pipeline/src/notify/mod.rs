//! Tells consumers that there is a new snapshot. A notice only wakes them: they fetch and verify the
//! manifest themselves, so an accepted one does not mean that a consumer has the snapshot.
//!
//! [`Worker`] announces the installed snapshot. A registry announces what it serves and uses
//! [`Targets`] directly.

mod config;
mod delivery;
mod targets;
mod worker;

pub use config::{Config, Settings, TargetConfig};
pub use delivery::{Error, Target};
pub use targets::Targets;
pub use worker::Worker;
