//! The old path of the node routing, until its last user names `sirius-routing` itself.
#[cfg(test)]
pub(crate) use sirius_routing::{failure_error, target_fault};
pub use sirius_routing::{Config, Execution, QueryService, Settings, TargetConfig};
