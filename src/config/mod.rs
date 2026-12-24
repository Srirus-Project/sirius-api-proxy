//! The YAML configuration of the service and of a region, and what every component gets of it.
//!
//! [`DeploymentConfig`] is the whole file, `load` finds and reads it. Building the parts is the work
//! of `assembly`, which knows this module and is unknown to it.
//!
//! The keys of a region are one flat mapping, [`Config`]. No component sees it: each one has a
//! settings type of its own beside its code, and `Config` builds that. The parts have three rules:
//!
//! - `check` of a section or of the settings looks at the text alone, never at the environment. It
//!   collects every problem with the path of its setting; `validate` answers with all of them.
//! - What a section names in the environment is read by a method that says so (`token`, `tokens`,
//!   `secrets`). Git, the databases, the client authorization, the cache, the proxies and the game
//!   client read theirs themselves: most of them need the content again for a later connection.
//! - Which variables a configuration names, whether they can be used and which of them may hold the
//!   same is decided in `credentials` and nowhere else.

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
mod yaml;

pub(crate) use deployment::{DeploymentConfig, MultiConfig, Process, Profile};
pub(crate) use deprecated_alias::warn_deprecated_alias;
pub(crate) use load::{
    config_path, read, read_for_command, read_import, read_logging, read_registry,
};
pub(crate) use region::Config;
#[cfg(test)]
pub(crate) use region::InternalTokenEnvs;

/// The version of this program. The crates of this workspace have none of their own.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
/// How this program names itself to the game and to the CDN.
pub(crate) const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
