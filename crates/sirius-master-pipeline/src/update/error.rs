//! Why there is no new snapshot. No text contains a URL, a credential or a part of an answer.
use crate::target::TargetError;
use sirius_master::error::MasterError;
use sirius_net::download::DownloadError;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("Master updater configuration is invalid")]
    Config,
    #[error("Master version or approved CDN credential is unavailable")]
    Target,
    /// The text, which the status document shows, is that of `Target`.
    #[error("Master version or approved CDN credential is unavailable")]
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
    Master,
}
impl From<TargetError> for UpdateError {
    fn from(error: TargetError) -> Self {
        match error {
            TargetError::Maintenance => Self::Maintenance,
            TargetError::Unavailable => Self::Target,
        }
    }
}
impl From<MasterError> for UpdateError {
    fn from(_: MasterError) -> Self {
        Self::Master
    }
}
impl From<DownloadError> for UpdateError {
    fn from(error: DownloadError) -> Self {
        match error {
            DownloadError::Policy => Self::Config,
            DownloadError::Interrupted => Self::Download,
            DownloadError::Http(status) => Self::Http(status),
            DownloadError::TooLarge => Self::Master,
        }
    }
}
