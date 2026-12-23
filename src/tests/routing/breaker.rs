//! Cooldown transitions and the mapping of peer failures.

use crate::error::AppError;

#[test]
fn peer_maintenance_round_trips_through_the_observation() {
    let failure: crate::peer::Failure = AppError::Maintenance(2).into();
    assert!(matches!(
        failure,
        crate::peer::Failure::Game { grpc_status: 2 }
    ));
    assert!(matches!(
        crate::node_routing::failure_error(crate::peer::Failure::Game { grpc_status: 2 }, true),
        AppError::Maintenance(2)
    ));
    assert!(matches!(
        crate::node_routing::failure_error(crate::peer::Failure::Game { grpc_status: 2 }, false),
        AppError::Grpc(2)
    ));
}

#[test]
fn node_health_reports_each_transition_once() {
    let config = crate::node_routing::Config {
        failure_threshold: 2,
        ..Default::default()
    };
    assert_eq!(
        crate::node_routing::test_transitions(&config, &[true, true, true, false, true, false]),
        [
            "None",
            "CooldownStarted",
            "ProbeFailed",
            "Recovered",
            "None",
            "None"
        ]
    );
}
