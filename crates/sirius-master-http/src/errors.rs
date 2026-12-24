//! What the failures of the two stores mean for a client. Everything that is not the fault of the
//! request is the same 503, which does not say what is wrong with the store.
use sirius_core::error::AppError;
use sirius_master::error::MasterError;
use sirius_master_db::Error as DatabaseError;

pub(crate) fn store(error: MasterError) -> AppError {
    match error {
        MasterError::NotFound => AppError::NotFound,
        _ => AppError::MasterUnavailable,
    }
}
pub fn database(error: DatabaseError) -> AppError {
    match error {
        DatabaseError::NotFound => AppError::NotFound,
        DatabaseError::InvalidRequest => AppError::InvalidRequest,
        _ => AppError::MasterUnavailable,
    }
}
