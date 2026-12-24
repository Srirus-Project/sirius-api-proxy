//! The codes that the game sends beside its answers, and those that mean something for every account.
use hyper::header::HeaderMap;
use serde_json::Value;
use sirius_core::{
    error::AppError,
    family::Family,
    rpc::{EVENT_DECK, PROFILE},
};

/// `x-sirius-error-code` of every call while the game is under maintenance.
pub(crate) const UNDER_MAINTENANCE: &str = "UNDER_MAINTENANCE";
/// `x-sirius-error-code` of a request whose `x-master-version` is no longer current.
pub(crate) const MASTER_VERSION_MISMATCH: &str = "MASTER_VERSION_MISMATCH";
/// `x-sirius-error-code` of a request whose `x-client-version` the game no longer accepts.
pub(crate) const CLIENT_UPDATE_REQUIRED: &str = "CLIENT_UPDATE_REQUIRED";
/// Application codes that describe this proxy's version headers, not the game account: both
/// literals are in the JP 1.0.3 and Global 1.0.1 clients, next to their version check. They are
/// recognized whatever gRPC status comes with them, which is not statically known.
pub(crate) fn version_signal(code: Option<&str>) -> bool {
    matches!(code, Some(MASTER_VERSION_MISMATCH | CLIENT_UPDATE_REQUIRED))
}
/// `PLAYER_NOT_FOUND` on a lookup of another player names the target, not the account's own
/// player: it must not drop the session or count toward disabling the account. Global: live
/// (2026-09-27) on profile and event_deck, any gRPC status. JP: static evidence only (iOS 1.0.3
/// client): FindByProfileID is the read whose wrapper expects PLAYER_NOT_FOUND, and the client
/// reads application codes only on gRPC 2 or 7.
pub(crate) fn target_not_found(
    family: Family,
    route: &str,
    response: &Result<Value, AppError>,
    code: Option<&str>,
) -> bool {
    let matched = match family {
        Family::Global => {
            matches!(route, PROFILE | EVENT_DECK) && matches!(response, Err(AppError::Grpc(_)))
        }
        Family::Jp => route == PROFILE && matches!(response, Err(AppError::Grpc(2 | 7))),
        Family::Cn => false,
    };
    matched && code == Some("PLAYER_NOT_FOUND")
}
/// The text of a header or trailer of an answer.
pub(crate) fn header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers.get(key)?.to_str().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sirius_core::rpc::{PLAYER_DATA, WHOAMI};

    #[test]
    fn target_not_found_is_region_route_status_and_code_specific() {
        let grpc = |status| Err(AppError::Grpc(status));
        let code = Some("PLAYER_NOT_FOUND");
        for route in [PROFILE, EVENT_DECK] {
            for status in [2, 5, 7] {
                assert!(target_not_found(Family::Global, route, &grpc(status), code));
            }
        }
        assert!(target_not_found(Family::Jp, PROFILE, &grpc(2), code));
        assert!(target_not_found(Family::Jp, PROFILE, &grpc(7), code));
        for status in [3, 5, 13, 14, 16] {
            assert!(!target_not_found(Family::Jp, PROFILE, &grpc(status), code));
        }
        assert!(!target_not_found(Family::Jp, EVENT_DECK, &grpc(2), code));
        for route in [PROFILE, EVENT_DECK] {
            assert!(!target_not_found(Family::Cn, route, &grpc(2), code));
        }
        for family in [Family::Global, Family::Jp, Family::Cn] {
            for route in [PROFILE, EVENT_DECK, WHOAMI, PLAYER_DATA] {
                for response in [
                    Err(AppError::Maintenance(2)),
                    Err(AppError::Timeout),
                    Ok(json!({})),
                ] {
                    assert!(!target_not_found(family, route, &response, code));
                }
                for other in [None, Some("PLAYER_NOT_EXISTS")] {
                    assert!(!target_not_found(family, route, &grpc(2), other));
                }
            }
            for route in [WHOAMI, PLAYER_DATA] {
                assert!(!target_not_found(family, route, &grpc(2), code));
            }
        }
    }

    #[test]
    fn version_signals_are_exactly_the_two_header_codes() {
        assert!(version_signal(Some("MASTER_VERSION_MISMATCH")));
        assert!(version_signal(Some("CLIENT_UPDATE_REQUIRED")));
        for other in [
            None,
            Some(""),
            Some("UNDER_MAINTENANCE"),
            Some("PLAYER_NOT_FOUND"),
        ] {
            assert!(!version_signal(other));
        }
    }
}
