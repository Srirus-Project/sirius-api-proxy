//! Facts about single RPCs.

use crate::error::AppError;
use serde_json::json;

#[test]
fn target_not_found_is_region_route_status_and_code_specific() {
    use crate::client::{target_not_found, EVENT_DECK, PLAYER_DATA, PROFILE, WHOAMI};
    let grpc = |status| Err(AppError::Grpc(status));
    let code = Some("PLAYER_NOT_FOUND");
    for route in [PROFILE, EVENT_DECK] {
        for status in [2, 5, 7] {
            assert!(target_not_found(true, route, &grpc(status), code));
        }
    }
    assert!(target_not_found(false, PROFILE, &grpc(2), code));
    assert!(target_not_found(false, PROFILE, &grpc(7), code));
    for status in [3, 5, 13, 14, 16] {
        assert!(!target_not_found(false, PROFILE, &grpc(status), code));
    }
    assert!(!target_not_found(false, EVENT_DECK, &grpc(2), code));
    for global in [true, false] {
        for route in [PROFILE, EVENT_DECK, WHOAMI, PLAYER_DATA] {
            for response in [
                Err(AppError::Maintenance(2)),
                Err(AppError::Timeout),
                Ok(json!({})),
            ] {
                assert!(!target_not_found(global, route, &response, code));
            }
            for other in [None, Some("PLAYER_NOT_EXISTS")] {
                assert!(!target_not_found(global, route, &grpc(2), other));
            }
        }
        for route in [WHOAMI, PLAYER_DATA] {
            assert!(!target_not_found(global, route, &grpc(2), code));
        }
    }
}
