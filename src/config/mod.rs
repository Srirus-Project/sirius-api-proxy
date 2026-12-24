//! The YAML configuration of the service and of a region, and what every component gets of it.
//!
//! [`DeploymentConfig`] is the whole file, `load` finds and reads it. Building the parts is the work
//! of `assembly`, which knows this module and is unknown to it.
//!
//! The keys of a region are one flat mapping, [`Config`]. No component sees it: each one has a
//! settings type of its own beside its code, and `Config` builds that. The parts have three rules:
//!
//! - `validate` of a section or of the settings looks at the text alone, never at the environment.
//! - What a section names in the environment is read by a method that says so (`token`, `tokens`,
//!   `secrets`). Git, the databases, the client authorization, the cache, the proxies and the game
//!   client read theirs themselves: most of them need the content again for a later connection.
//! - Which credentials may be the same is decided in `credentials` and nowhere else.

pub(crate) mod credentials;
mod deployment;
mod deprecated_alias;
#[cfg(test)]
pub(crate) mod fixtures;
mod load;
mod region;
#[cfg(test)]
mod tests;
mod validate;

#[cfg(test)]
pub(crate) use deployment::MultiConfig;
pub(crate) use deployment::{DeploymentConfig, Process};
pub(crate) use deprecated_alias::warn_deprecated_alias;
pub(crate) use load::{config_path, read};
pub(crate) use region::Config;

/// The version of this program. The crates of this workspace have none of their own.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
/// How this program names itself to the game and to the CDN.
pub(crate) const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
