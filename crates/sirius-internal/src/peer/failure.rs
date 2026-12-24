//! Why a node could not answer a query.
use serde::{Deserialize, Serialize};
use sirius_core::error::AppError;

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Failure {
    IdentityMismatch {},
    UnsupportedOperation {},
    AccountUnavailable {},
    UnavailableBeforeDispatch {},
    Timeout {},
    Transport {},
    Protocol {},
    Game { grpc_status: u16 },
    NotFound {},
}
impl From<AppError> for Failure {
    fn from(error: AppError) -> Self {
        match error {
            AppError::UnsupportedRegionOperation => Self::UnsupportedOperation {},
            // An open upstream path refuses before any game contact (defense in depth: the
            // executor already maps it to PeerAccountUnavailable).
            AppError::PeerAccountUnavailable | AppError::UpstreamUnavailable => {
                Self::UnavailableBeforeDispatch {}
            }
            AppError::AccountUnavailable => Self::AccountUnavailable {},
            AppError::Timeout => Self::Timeout {},
            AppError::Transport | AppError::Proxy => Self::Transport {},
            // Old receivers see the plain gRPC status; new ones use the reply's observation.
            AppError::Grpc(grpc_status) | AppError::Maintenance(grpc_status) => {
                Self::Game { grpc_status }
            }
            AppError::PeerIdentityMismatch => Self::IdentityMismatch {},
            AppError::NotFound => Self::NotFound {},
            // The caller's request was already checked and the token accepted; whatever else a
            // node cannot answer has no own kind in this contract version.
            AppError::NodeUnavailable
            | AppError::ProtocolDefinition
            | AppError::Config(_)
            | AppError::Settings(_)
            | AppError::InvalidRequest
            | AppError::Unauthorized
            | AppError::Forbidden
            | AppError::AuthUnavailable
            | AppError::Protocol
            | AppError::SnapshotUnavailable
            | AppError::MasterUnavailable => Self::Protocol {},
        }
    }
}
