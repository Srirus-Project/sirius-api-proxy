//! Reads of the store on disk for a request that waits for them.
use crate::errors;
use sirius_core::error::AppError;
use sirius_master::{admission::Admission, error::MasterError};

/// Runs `read` on a thread that may block. `admission` is held until it ends, even if the request is
/// cancelled before.
pub async fn read<T: Send + 'static>(
    admission: Option<Admission>,
    read: impl FnOnce() -> Result<T, MasterError> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(move || {
        let _admission = admission;
        read()
    })
    .await
    .map_err(|_| AppError::MasterUnavailable)?
    .map_err(errors::store)
}
