//! Why a bundle, an RPC or a message was refused.
use crate::source::SourceError;
use sirius_core::{error::AppError, family::Family};

/// Each variant is one kind of cause. The texts name files, RPCs and fields of a bundle, never a
/// value of a message, because messages carry data of players and accounts.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error(transparent)]
    Source(#[from] SourceError),
    /// The bundle is valid, but it was made for the regions of another family.
    #[error("the bundle belongs to the family {}, not to {}", .found.name(), .expected.name())]
    Family { expected: Family, found: Family },
    #[error("the bundle does not define the RPC {0}")]
    MissingRpc(String),
    /// Something the proxy sends or reads is missing, or has another name, type or cardinality.
    #[error("{0} does not match the contract")]
    Contract(String),
    /// Something a running client uses is gone or has changed its meaning.
    #[error("{0} is not compatible with the active bundle")]
    Incompatible(String),
    #[error("the request does not fit its message type")]
    Request,
    #[error("the response does not fit its message type")]
    Response,
}
impl From<ProtocolError> for AppError {
    fn from(error: ProtocolError) -> Self {
        match error {
            ProtocolError::Source(_)
            | ProtocolError::Family { .. }
            | ProtocolError::MissingRpc(_)
            | ProtocolError::Contract(_)
            | ProtocolError::Incompatible(_) => Self::ProtocolDefinition,
            ProtocolError::Request => Self::InvalidRequest,
            ProtocolError::Response => Self::Protocol,
        }
    }
}
