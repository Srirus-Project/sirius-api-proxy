//! What a use of the mirror can fail with. No variant carries contents, settings or paths.

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Master database document not found")]
    NotFound,
    #[error("invalid Master database read request")]
    InvalidRequest,
    #[error("invalid Master database configuration")]
    Config,
    #[error("Master database secret unavailable")]
    Secret,
    #[error("Master source failed verification")]
    Snapshot,
    #[error("Master database operation failed")]
    Database,
    #[error("Master database operation timed out")]
    Timeout,
    #[error("Master database content conflicts with verified source")]
    Integrity,
}
impl From<sirius_postgres::Error> for Error {
    fn from(error: sirius_postgres::Error) -> Self {
        match error {
            sirius_postgres::Error::Password => Self::Secret,
            _ => Self::Config,
        }
    }
}
