//! The port through which a node answers a query with its own game client.
use crate::{
    observation::Observation,
    peer::{Identity, Operation},
};
use serde_json::Value;
use sirius_core::{error::AppError, future::BoxFuture};
use std::sync::Arc;

/// The game access of this node. The router chooses between it and other nodes, the peer route
/// offers it to them, and neither has to know the game client.
pub trait LocalExecutor: Send + Sync {
    /// Who this node is, with the protocol bundle it uses now.
    fn identity(&self) -> Result<Identity, AppError>;
    /// Which bundle since the start that is, so that a reload also separates equal fingerprints.
    fn protocol_generation(&self) -> Result<u64, AppError>;
    /// Whether the region of this node has the operation.
    fn supports(&self, operation: &Operation) -> bool;
    /// Whether identical queries at the same time may share one execution.
    fn coalesces(&self, operation: &Operation) -> bool;
    /// What this node last saw of its game server.
    fn observation(&self) -> BoxFuture<'_, Observation>;
    /// Runs the operation.
    ///
    /// With the fingerprint of a protocol bundle it does so for a peer or for the router: another
    /// bundle is refused as `PeerIdentityMismatch`, and `PeerAccountUnavailable` says that nothing
    /// was sent to the game. After both the caller may ask the next node.
    fn run(
        self: Arc<Self>,
        operation: &Operation,
        protocol_sha256: Option<String>,
    ) -> BoxFuture<'static, Result<Value, AppError>>;
}
