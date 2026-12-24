//! Why there is no new snapshot. The status document shows these texts.
use crate::status::store_code;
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

/// An [`Error`] as long as the pass that failed runs. To a caller every failure of the store is the
/// same, to an operator it is not.
pub(super) enum Fault {
    Known(Error),
    Store(MasterError),
    /// Work in the background ended without a result.
    Internal,
}
impl Fault {
    /// For the status document and the log. Where the meaning is the same, so is the code of the
    /// updater.
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::Known(Error::Download) => "request_failed",
            Self::Known(Error::Timeout) => "timeout",
            Self::Known(Error::Integrity) => "integrity",
            Self::Known(Error::Changed) => "source_changed",
            Self::Known(Error::Storage) => "storage",
            Self::Store(error) => store_code(error),
            Self::Internal => "internal",
        }
    }
}
impl From<Error> for Fault {
    fn from(error: Error) -> Self {
        Self::Known(error)
    }
}
impl From<MasterError> for Fault {
    fn from(error: MasterError) -> Self {
        Self::Store(error)
    }
}
impl From<Fault> for Error {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Known(error) => error,
            Fault::Store(_) | Fault::Internal => Self::Storage,
        }
    }
}
