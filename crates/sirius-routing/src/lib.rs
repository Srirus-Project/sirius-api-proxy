//! Chooses between the local node and its peers for each read: configuration, circuit breakers,
//! deadlines and shared in-flight queries.
//!
//! [`QueryService`] is the entry point. Below it are, from top to bottom: `router` with the order of
//! the nodes, the budget of a query and the rules of failover, [`metrics`] with what is counted about the
//! nodes, `node` with one attempt on one node, `breaker` with the health of a node, and `execution` with
//! the answer. A module only uses modules below it. The local node is only known by its port,
//! `LocalExecutor`, and never as a game client.

mod breaker;
mod config;
mod execution;
pub mod metrics;
mod node;
mod router;
mod service;

pub use config::{Config, Settings, TargetConfig};
pub use execution::Execution;
pub use service::QueryService;

/// A local node and settings for the tests of every crate that routes queries.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod tests;

/// For the test that records what every error means between nodes.
#[cfg(any(test, feature = "test-support"))]
pub use execution::{failure_error, target_fault};
