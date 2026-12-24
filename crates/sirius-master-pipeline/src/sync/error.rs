//! Why there is no new snapshot. The status document shows these texts.
use sirius_master::error::MasterError;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Master owner request failed")]
    Download,
    #[error("Master synchronization timed out")]
    Timeout,
    #[error("Master owner manifest or file integrity failed")]
    Integrity,
    #[error("Master owner changed during synchronization")]
    Changed,
    #[error("Master consumer storage failed")]
    Storage,
}
impl From<MasterError> for Error {
    fn from(_: MasterError) -> Self {
        Self::Storage
    }
}
