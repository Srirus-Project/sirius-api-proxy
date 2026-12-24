//! The headers of each kind of call as a game server receives them. The transcripts of `game_wire`
//! pin their values; this pins their order, which a transcript leaves out.

use crate::{
    tests::support::{
        announcements_reply, client, empty_profile_reply, fixture, global, master_version_reply,
        single_account_config, whoami_reply, Fixture,
    },
    GameClient,
};
use serde_json::json;
use sirius_core::{
    region::Region,
    rpc::{ANNOUNCEMENTS, PLAYER_DATA, PLAYER_LOGIN, PROFILE, SERVER_LIST, VERSION, WHOAMI},
};

/// What every request begins with.
const EVERY: [&str; 8] = [
    "content-type",
    "user-agent",
    "te",
    "grpc-accept-encoding",
    "grpc-timeout",
    "x-platform",
    "x-client-version",
    "x-request-id",
];

/// The headers of every request in the order of their arrival, without the common ones.
fn own_headers(f: &Fixture) -> Vec<(String, Vec<String>)> {
    let received = f.received.lock().unwrap();
    let own = received.iter().map(|(route, headers, _)| {
        let names = headers
            .keys()
            .map(|name| name.as_str().to_owned())
            .filter(|name| name != "content-length")
            .collect::<Vec<_>>();
        assert_eq!(names[..EVERY.len()], EVERY, "{route}");
        (route.clone(), names[EVERY.len()..].to_vec())
    });
    own.collect()
}

fn expect(route: &str, names: &[&str]) -> (String, Vec<String>) {
    let names = names.iter().map(|name| name.to_string());
    (route.into(), names.collect())
}

#[tokio::test]
async fn jp_calls_send_the_headers_of_their_kind_in_a_fixed_order() {
    let f = fixture(vec![
        announcements_reply(),
        master_version_reply("v1"),
        master_version_reply("v1"),
        announcements_reply(),
        whoami_reply("player-one"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, single_account_config());
    let announcements = || c.call(ANNOUNCEMENTS, json!({"selectedTab":0}));
    announcements().await.unwrap();
    for _ in 0..2 {
        c.call(VERSION, json!({})).await.unwrap();
    }
    announcements().await.unwrap();
    c.call(WHOAMI, json!({})).await.unwrap();
    c.call(PROFILE, json!({"playerProfileId":"1"}))
        .await
        .unwrap();
    let player = ["x-master-version", "x-player-id", "x-player-credential"];
    assert_eq!(
        own_headers(&f),
        [
            expect(ANNOUNCEMENTS, &[]),
            expect(VERSION, &[]),
            expect(VERSION, &["x-master-version"]),
            expect(ANNOUNCEMENTS, &["x-master-version"]),
            expect(WHOAMI, &player),
            expect(PROFILE, &player),
        ]
    );
}

#[tokio::test]
async fn global_calls_send_the_headers_of_their_kind_in_a_fixed_order() {
    let e = global::env(Region::En).await;
    let c = GameClient::for_test(e.cfg.clone());
    c.call(SERVER_LIST, json!({})).await.unwrap();
    for _ in 0..2 {
        c.call(VERSION, json!({})).await.unwrap();
    }
    c.call(SERVER_LIST, json!({})).await.unwrap();
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(
        own_headers(&e.f),
        [
            expect(SERVER_LIST, &[]),
            expect(VERSION, &[]),
            expect(VERSION, &["x-master-version"]),
            expect(SERVER_LIST, &["x-master-version"]),
            expect(PLAYER_LOGIN, &["x-player-bid"]),
            expect(
                PLAYER_DATA,
                &[
                    "x-master-version",
                    "x-player-id",
                    "x-player-credential",
                    "x-resource-version",
                    "x-player-bid",
                ]
            ),
        ]
    );
}
