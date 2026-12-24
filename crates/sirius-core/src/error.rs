//! The error every layer reports. How it looks over HTTP is decided in `sirius-http`.
use crate::{
    problems::{ConfigProblem, ConfigProblems},
    secret::SecretError,
};

#[derive(Debug, Clone, thiserror::Error)]
pub enum AppError {
    #[error("no node is currently available")]
    NodeUnavailable,
    #[error("local account unavailable before dispatch")]
    PeerAccountUnavailable,
    #[error("peer protocol identity changed before dispatch")]
    PeerIdentityMismatch,
    #[error("operation is not supported by the verified protocol for this region")]
    UnsupportedRegionOperation,
    #[error("proto bundle compilation or compatibility validation failed")]
    ProtocolDefinition,
    #[error("invalid configuration: {0}")]
    Config(&'static str),
    /// Settings that cannot be used, each with its path.
    #[error("invalid configuration:{}", .0.under_heading())]
    Settings(#[source] ConfigProblems),
    #[error("invalid request")]
    InvalidRequest,
    #[error("authentication required")]
    Unauthorized,
    #[error("not authorized for this region")]
    Forbidden,
    #[error("client authorization is temporarily unavailable")]
    AuthUnavailable,
    #[error("not found")]
    NotFound,
    #[error("no game account is currently available")]
    AccountUnavailable,
    /// The region's game path (or Global SDK path) is failing; refused before upstream contact.
    #[error("game upstream is temporarily unreachable")]
    UpstreamUnavailable,
    #[error("upstream request timed out")]
    Timeout,
    #[error("upstream transport failed")]
    Transport,
    #[error("upstream proxy rejected connection")]
    Proxy,
    #[error("invalid upstream protocol response")]
    Protocol,
    #[error("game returned gRPC status {0}")]
    Grpc(u16),
    /// A failed call whose response carried `UNDER_MAINTENANCE`; holds its gRPC status.
    #[error("game is under maintenance")]
    Maintenance(u16),
    #[error("resource snapshot is unavailable")]
    SnapshotUnavailable,
    #[error("Master snapshot is unavailable or invalid")]
    MasterUnavailable,
}

/// The text of `error`, followed by those of its causes that it does not repeat.
pub fn with_causes(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        let more = error.to_string();
        if !text.contains(&more) {
            text = format!("{text}: {more}");
        }
        cause = error.source();
    }
    text
}

impl From<ConfigProblems> for AppError {
    fn from(problems: ConfigProblems) -> Self {
        Self::Settings(problems)
    }
}
impl From<ConfigProblem> for AppError {
    fn from(problem: ConfigProblem) -> Self {
        Self::Settings(problem.into())
    }
}
/// For a caller that does not know which setting names the variable.
impl From<SecretError> for AppError {
    fn from(error: SecretError) -> Self {
        ConfigProblem::new("", error.to_string()).into()
    }
}
impl AppError {
    /// Stable machine-readable identifier; the message text may change between releases.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NodeUnavailable => "node_unavailable",
            Self::PeerAccountUnavailable => "peer_account_unavailable",
            Self::PeerIdentityMismatch => "peer_identity_mismatch",
            Self::UnsupportedRegionOperation => "unsupported_operation",
            Self::ProtocolDefinition => "protocol_definition_invalid",
            Self::Config(_) | Self::Settings(_) => "invalid_configuration",
            Self::InvalidRequest => "invalid_request",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::AuthUnavailable => "auth_unavailable",
            Self::NotFound => "not_found",
            Self::AccountUnavailable => "account_unavailable",
            Self::UpstreamUnavailable => "upstream_unavailable",
            Self::Timeout => "upstream_timeout",
            Self::Transport => "upstream_transport",
            Self::Proxy => "upstream_proxy",
            Self::Protocol => "upstream_protocol",
            Self::Grpc(_) => "upstream_grpc",
            Self::Maintenance(_) => "maintenance",
            Self::SnapshotUnavailable => "snapshot_unavailable",
            Self::MasterUnavailable => "master_unavailable",
        }
    }
}
