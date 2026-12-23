//! The RPCs of the game this project knows, and facts about single calls. The build script of the
//! protocol codecs reads the same tables.
use crate::{error::AppError, family::Family};
use serde_json::Value;

pub const VERSION: &str = "/app.masterdata.MasterdataService/Version";
pub const ANNOUNCEMENTS: &str = "/app.announcement.AnnouncementService/GetList";
pub const ANNOUNCEMENT: &str = "/app.announcement.AnnouncementService/Get";
pub const EVENT_RANKING: &str = "/app.event.EventService/GetRankingList";
pub const EVENT_DECK: &str = "/app.event.EventService/GetDeck";
pub const MUSIC_RANKING: &str = "/app.livemusic.LiveMusicService/GetRanking";
pub const CHALLENGE_RANKING: &str = "/app.event.EventService/GetChallengeMusicRanking";
pub const WHOAMI: &str = "/app.player.PlayerService/Whoami";
pub const PLAYER_DATA: &str = "/app.player.PlayerService/GetPlayerData";
pub const PROFILE: &str = "/app.friend.FriendService/FindByProfileID";
pub const ROUTES: &[&str] = &[
    VERSION,
    ANNOUNCEMENTS,
    ANNOUNCEMENT,
    PROFILE,
    EVENT_RANKING,
    EVENT_DECK,
    MUSIC_RANKING,
    CHALLENGE_RANKING,
    WHOAMI,
    PLAYER_DATA,
];

pub const SERVER_LIST: &str = "/app.playerlogin.PlayerLoginService/GetServerList";
/// Global login: exchanges an SDK identity for a game credential. Internal only, never public.
pub const PLAYER_LOGIN: &str = "/app.playerlogin.PlayerLoginService/PlayerLogin";
/// Public Global routes. Whoami is disabled on Global production and is never sent; the account
/// identity comes from the PlayerLogin response instead.
pub const GLOBAL_ROUTES: &[&str] = &[
    VERSION,
    SERVER_LIST,
    ANNOUNCEMENTS,
    ANNOUNCEMENT,
    PROFILE,
    EVENT_RANKING,
    EVENT_DECK,
    MUSIC_RANKING,
    CHALLENGE_RANKING,
    PLAYER_DATA,
];
const GLOBAL_CONTRACT: &[&str] = &[
    VERSION,
    SERVER_LIST,
    ANNOUNCEMENTS,
    ANNOUNCEMENT,
    PROFILE,
    EVENT_RANKING,
    EVENT_DECK,
    MUSIC_RANKING,
    CHALLENGE_RANKING,
    PLAYER_DATA,
    PLAYER_LOGIN,
];
/// Routes the proxy exposes for a protocol family.
pub fn for_family(family: Family) -> &'static [&'static str] {
    match family {
        Family::Jp => ROUTES,
        Family::Global => GLOBAL_ROUTES,
        Family::Cn => &[],
    }
}
/// Every RPC a family's bundle must provide: public routes plus internal login.
pub fn contract_for_family(family: Family) -> &'static [&'static str] {
    match family {
        Family::Jp => ROUTES,
        Family::Global => GLOBAL_CONTRACT,
        Family::Cn => &[],
    }
}
/// Whether the game needs an account for the call. Every other call is anonymous.
pub fn authenticated(route: &str) -> bool {
    matches!(
        route,
        PROFILE
            | EVENT_RANKING
            | EVENT_DECK
            | MUSIC_RANKING
            | CHALLENGE_RANKING
            | WHOAMI
            | PLAYER_DATA
    )
}
/// `PLAYER_NOT_FOUND` on a lookup of another player names the target, not the account's own
/// player: it must not drop the session or count toward disabling the account. Global: live
/// (2026-09-27) on profile and event_deck, any gRPC status. JP: static evidence only (iOS 1.0.3
/// client): FindByProfileID is the read whose wrapper expects PLAYER_NOT_FOUND, and the client
/// reads application codes only on gRPC 2 or 7.
pub fn target_not_found(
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
/// `x-sirius-error-code` of a request whose `x-master-version` is no longer current.
pub const MASTER_VERSION_MISMATCH: &str = "MASTER_VERSION_MISMATCH";
/// `x-sirius-error-code` of a request whose `x-client-version` the game no longer accepts.
pub const CLIENT_UPDATE_REQUIRED: &str = "CLIENT_UPDATE_REQUIRED";
/// Application codes that describe this proxy's version headers, not the game account: both
/// literals are in the JP 1.0.3 and Global 1.0.1 clients, next to their version check. They are
/// recognized whatever gRPC status comes with them, which is not statically known.
pub fn version_signal(code: Option<&str>) -> bool {
    matches!(code, Some(MASTER_VERSION_MISMATCH | CLIENT_UPDATE_REQUIRED))
}
/// Removes the fields of a ranking that describe the shared service account, not the queried
/// players. They never leave shared response storage, shared executions or the public API.
pub fn strip_account_fields(route: &str, value: &mut Value) {
    if matches!(route, MUSIC_RANKING | CHALLENGE_RANKING) {
        if let Some(object) = value.as_object_mut() {
            object.remove("myRank");
            object.remove("myScore");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    /// The two families differ only in the login, the server list and Whoami.
    #[test]
    fn every_family_has_its_own_rpc_table() {
        assert_eq!(for_family(Family::Jp), ROUTES);
        assert_eq!(contract_for_family(Family::Jp), ROUTES);
        let public = for_family(Family::Global);
        assert!(public.contains(&SERVER_LIST) && !public.contains(&WHOAMI));
        assert!(!public.contains(&PLAYER_LOGIN));
        let without = |table: &[&'static str], left_out: &[&str]| -> Vec<&'static str> {
            let kept = table.iter().filter(|route| !left_out.contains(route));
            kept.copied().collect()
        };
        assert_eq!(without(public, &[SERVER_LIST]), without(ROUTES, &[WHOAMI]));
        let contract = contract_for_family(Family::Global);
        assert_eq!(without(contract, &[PLAYER_LOGIN]), public);
        // Reserved: no call and no bundle can be derived from it.
        assert!(for_family(Family::Cn).is_empty() && contract_for_family(Family::Cn).is_empty());
    }

    #[test]
    fn only_rankings_with_account_fields_lose_them() {
        let ranking = json!({"myRank": 1, "myScore": 2, "ranking": [{"rank": 1}]});
        for route in [MUSIC_RANKING, CHALLENGE_RANKING] {
            let mut value = ranking.clone();
            strip_account_fields(route, &mut value);
            assert_eq!(value, json!({"ranking": [{"rank": 1}]}));
        }
        let mut other = ranking.clone();
        strip_account_fields(EVENT_RANKING, &mut other);
        assert_eq!(other, ranking);
        let mut text = json!("myRank");
        strip_account_fields(MUSIC_RANKING, &mut text);
        assert_eq!(text, "myRank");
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
