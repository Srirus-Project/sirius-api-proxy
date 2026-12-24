//! Why there is no new snapshot. No text contains a URL, a credential or a part of an answer.
use crate::{status::store_code, target::TargetError};
use sirius_master::error::MasterError;
use sirius_net::download::DownloadError;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("Master updater configuration is invalid")]
    Config,
    #[error("Master version or approved CDN credential is unavailable")]
    Target,
    #[error("the game is under maintenance")]
    Maintenance,
    #[error("Master CDN request failed")]
    Download,
    #[error("Master CDN returned HTTP {0}")]
    Http(u16),
    #[error("Master update exceeded its deadline")]
    Timeout,
    #[error("Master version or CDN changed during update")]
    Changed,
    #[error("Master validation or storage failed")]
    Master(#[from] MasterError),
    /// Work in the background ended without a result.
    #[error("Master validation or storage failed")]
    Internal,
}
impl UpdateError {
    /// For the status document and the log.
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::Config => "configuration",
            Self::Target => "target_unavailable",
            Self::Maintenance => "maintenance",
            Self::Download => "request_failed",
            Self::Http(_) => "http_status",
            Self::Timeout => "timeout",
            Self::Changed => "source_changed",
            Self::Master(error) => store_code(error),
            Self::Internal => "internal",
        }
    }
    /// What the CDN answered, if that is the error.
    pub(super) fn http_status(&self) -> Option<u16> {
        match self {
            Self::Http(status) => Some(*status),
            _ => None,
        }
    }
}
impl From<TargetError> for UpdateError {
    fn from(error: TargetError) -> Self {
        match error {
            TargetError::Maintenance => Self::Maintenance,
            TargetError::Unavailable => Self::Target,
        }
    }
}
impl From<DownloadError> for UpdateError {
    fn from(error: DownloadError) -> Self {
        match error {
            DownloadError::Policy => Self::Config,
            DownloadError::Interrupted => Self::Download,
            DownloadError::Http(status) => Self::Http(status),
            DownloadError::TooLarge => Self::Master(MasterError::Limit),
        }
    }
}
