//! The standalone Master registry: serves the publications of one scope from a directory or a
//! database, and, with an owner, takes them from another service. Does not know the game, its
//! protocol or the API service.
//!
//! The program that a registry is part of reads the [`Config`], judges it with [`Config::validate`],
//! reads the [`Secrets`] that it names, and decides which of them may be the same. [`prepare`] then
//! builds the parts. Listening and running the two workers is again the task of the program.
//!
//! The modules, lowest first, each of which only uses modules before it: `config`; `source` with the
//! reads of both backends; `owner` and `notifier`, the workers; `routes` for consumers, `internal` for
//! operators and `health` for a monitoring system; `service`, which joins them.

mod config;
mod health;
mod internal;
mod notifier;
mod owner;
mod routes;
mod service;
mod source;

pub use config::{Backend, Config, InternalTokenEnvs, OwnerConfig, Secrets};
pub use notifier::Notifier;
pub use owner::Owner;
pub use service::{prepare, Prepared, Program};

/// Configurations for the tests of every crate that starts a registry.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod tests;
