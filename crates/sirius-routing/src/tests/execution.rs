//! The mapping of peer failures.

use crate::execution::failure_error;
use sirius_core::error::AppError;
use sirius_internal::peer::Failure;

#[test]
fn peer_maintenance_round_trips_through_the_observation() {
    let failure: Failure = AppError::Maintenance(2).into();
    assert!(matches!(failure, Failure::Game { grpc_status: 2 }));
    assert!(matches!(
        failure_error(Failure::Game { grpc_status: 2 }, true),
        AppError::Maintenance(2)
    ));
    assert!(matches!(
        failure_error(Failure::Game { grpc_status: 2 }, false),
        AppError::Grpc(2)
    ));
}
