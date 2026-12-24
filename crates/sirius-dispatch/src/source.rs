//! The port through which the worker learns which resources the game has.
use sirius_core::{error::AppError, future::BoxFuture};
use sirius_internal::snapshot::ResourceSnapshot;

/// The resources of one region.
pub trait SnapshotSource: Send + Sync {
    /// Asks the game now. An older snapshot is never returned in place of an answer, and
    /// [`AppError::Maintenance`] tells that the game is not expected to have one.
    fn refresh(&self) -> BoxFuture<'_, Result<ResourceSnapshot, AppError>>;
}
