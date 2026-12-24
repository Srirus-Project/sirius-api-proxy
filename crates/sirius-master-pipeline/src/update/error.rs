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
    /// Nothing was tried. Only the loop of the worker waits.
    #[error("Master version failed repeatedly; its next attempt waits")]
    Held,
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
            Self::Held => "held",
        }
    }
    /// Whether the CDN has nothing usable for the announced version, so that another attempt is likely
    /// to end alike. Neither a CDN that is out of reach or overloaded nor a full disk belongs here: a
    /// version must not wait for something else that is repaired already.
    pub(super) fn blames_version(&self) -> bool {
        match self {
            Self::Http(status) => !matches!(status, 429 | 500..=599),
            Self::Master(error) => matches!(
                error,
                MasterError::Format
                    | MasterError::Limit
                    | MasterError::Integrity
                    | MasterError::Cipher
            ),
            _ => false,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_blames_the_version_unless_the_cdn_is_overloaded_or_broken() {
        for (status, blames) in [
            (400, true),
            (403, true),
            (404, true),
            (410, true),
            (428, true),
            (429, false),
            (430, true),
            (499, true),
            (500, false),
            (503, false),
            (599, false),
        ] {
            let error = UpdateError::from(DownloadError::Http(status));
            assert_eq!(error.blames_version(), blames, "{status}");
        }
        for error in [
            UpdateError::Download,
            UpdateError::Timeout,
            UpdateError::Changed,
            UpdateError::Target,
            UpdateError::Maintenance,
            UpdateError::Internal,
            UpdateError::Master(MasterError::Busy),
        ] {
            assert!(!error.blames_version(), "{error:?}");
        }
        for error in [
            MasterError::Format,
            MasterError::Limit,
            MasterError::Integrity,
            MasterError::Cipher,
        ] {
            assert!(UpdateError::Master(error).blames_version());
        }
    }
}
