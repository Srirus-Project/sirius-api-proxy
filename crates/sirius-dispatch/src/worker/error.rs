//! Why a worker cannot be built.
use crate::{jobs, outbox};
use sirius_core::error::AppError;
use std::fmt;

#[derive(thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Settings(#[from] AppError),
    #[error(transparent)]
    Client(#[from] jobs::Error),
    /// The state directory is in use, damaged or from another configuration.
    #[error(transparent)]
    Outbox(#[from] outbox::Error),
}
/// The program ends with this text of the error, which names the cause without this type.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Settings(error) => fmt::Debug::fmt(error, f),
            Self::Client(error) => fmt::Debug::fmt(error, f),
            Self::Outbox(error) => fmt::Debug::fmt(error, f),
        }
    }
}
