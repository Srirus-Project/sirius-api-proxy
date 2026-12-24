//! The RPCs of the game this project knows, and facts about single calls. The build script of the
//! protocol codecs reads the same tables.
use crate::family::Family;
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
const GLOBAL_ROUTES: &[&str] = &[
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
}
