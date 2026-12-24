//! Failures of both stores as errors of a request.

use crate::errors::{database, store};
use sirius_core::error::AppError;
use sirius_master::error::MasterError;
use sirius_master_db::Error as DatabaseError;

#[test]
fn only_faults_of_the_request_are_told_apart_from_an_unusable_store() {
    assert!(matches!(store(MasterError::NotFound), AppError::NotFound));
    for error in [
        MasterError::Busy,
        MasterError::Io(std::io::Error::from(std::io::ErrorKind::NotFound)),
        MasterError::Format,
        MasterError::Limit,
        MasterError::Integrity,
        MasterError::Cipher,
        MasterError::Key,
    ] {
        let text = error.to_string();
        assert!(
            matches!(store(error), AppError::MasterUnavailable),
            "{text}"
        );
    }
    assert!(matches!(
        database(DatabaseError::NotFound),
        AppError::NotFound
    ));
    assert!(matches!(
        database(DatabaseError::InvalidRequest),
        AppError::InvalidRequest
    ));
    for error in [
        DatabaseError::Config,
        DatabaseError::Secret,
        DatabaseError::Snapshot,
        DatabaseError::Database,
        DatabaseError::Timeout,
        DatabaseError::Integrity,
    ] {
        let text = error.to_string();
        assert!(
            matches!(database(error), AppError::MasterUnavailable),
            "{text}"
        );
    }
}
