//! The port through which the updater learns which Master data the game has.
use sirius_core::future::BoxFuture;

/// What one VERSION answer of the game announced.
///
/// Deliberately not Debug or Serialize: this holds a CDN password.
#[derive(Clone, PartialEq, Eq)]
pub struct MasterTarget {
    /// Safe as a path component.
    pub version: String,
    /// Asset version of the same answer, when the game reported one.
    pub resource_version: Option<String>,
    pub root: String,
    /// The configured password for `root`. `None` when there is none, or when the game announced
    /// another one.
    pub password: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TargetError {
    /// A state of the game, not a fault of the updater.
    #[error("the game is under maintenance")]
    Maintenance,
    #[error("the game announced no usable Master version")]
    Unavailable,
}

/// The game of one region.
pub trait MasterTargetSource: Send + Sync {
    /// Asks the game now. The whole target comes from that one answer.
    fn current(&self) -> BoxFuture<'_, Result<MasterTarget, TargetError>>;
}
