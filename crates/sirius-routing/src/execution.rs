//! The answer to a query, and what its error says about the node that gave it.
use serde_json::Value;
use sirius_core::error::AppError;
use sirius_internal::{observation::Observation, peer::Failure};

#[derive(Clone)]
pub struct Execution {
    pub result: Result<Value, AppError>,
    /// What the node that answered last saw of the game.
    pub observation: Observation,
}
impl Execution {
    /// No node has answered.
    pub(crate) fn error(error: AppError) -> Self {
        Self {
            result: Err(error),
            observation: Observation::default(),
        }
    }
}
/// Whether an error counts against the node that answered with it: the node is degraded and an
/// unauthenticated read may go to the next one. Every other error is the answer to the request.
pub fn target_fault(error: &AppError) -> bool {
    match error {
        AppError::Transport
        | AppError::Proxy
        | AppError::Timeout
        | AppError::Protocol
        | AppError::PeerIdentityMismatch
        | AppError::PeerAccountUnavailable
        | AppError::AccountUnavailable
        | AppError::UnsupportedRegionOperation => true,
        AppError::NodeUnavailable
        | AppError::ProtocolDefinition
        | AppError::Config(_)
        | AppError::Settings(_)
        | AppError::InvalidRequest
        | AppError::Unauthorized
        | AppError::Forbidden
        | AppError::AuthUnavailable
        | AppError::NotFound
        | AppError::UpstreamUnavailable
        | AppError::Grpc(_)
        | AppError::Maintenance(_)
        | AppError::SnapshotUnavailable
        | AppError::MasterUnavailable => false,
    }
}
/// The error of a failure that a peer reports. Its observation tells whether that was maintenance.
pub fn failure_error(failure: Failure, maintenance: bool) -> AppError {
    match failure {
        Failure::IdentityMismatch {} => AppError::PeerIdentityMismatch,
        Failure::UnsupportedOperation {} => AppError::UnsupportedRegionOperation,
        Failure::UnavailableBeforeDispatch {} => AppError::PeerAccountUnavailable,
        Failure::AccountUnavailable {} => AppError::AccountUnavailable,
        Failure::Timeout {} => AppError::Timeout,
        Failure::Transport {} => AppError::Transport,
        Failure::Protocol {} => AppError::Protocol,
        Failure::Game { grpc_status } if maintenance => AppError::Maintenance(grpc_status),
        Failure::Game { grpc_status } => AppError::Grpc(grpc_status),
        Failure::NotFound {} => AppError::NotFound,
    }
}
