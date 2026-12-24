//! Public and internal routes on a Global region.

use crate::{
    api,
    client::GameClient,
    error::AppError,
    region::Region,
    tests::support::{
        body, count,
        global::{env, status},
        region_around,
        sdk::{identity_file, UID},
    },
};
use hyper::Request;
use serde_json::json;
use sirius_core::rpc::{PLAYER_DATA, PLAYER_LOGIN, PROFILE, WHOAMI};
use tower::ServiceExt;

#[tokio::test]
async fn account_identity_comes_from_player_login_and_whoami_is_never_sent() {
    let mut e = env(Region::Kr).await;
    let dir = tempfile::tempdir().unwrap();
    let pinned = identity_file(
        dir.path(),
        json!({"kr": {"expected_player_id": "PLAYERID-kr"}}),
    );
    e.cfg.accounts[0].global_identity_file = Some(pinned);
    let c = GameClient::for_test(e.cfg.game_settings());
    let app = api::router(
        region_around(&e.cfg, c.clone()),
        "api".into(),
        "internal".into(),
    );
    for path in [
        "/internal/v1/accounts/kr-guest/identity",
        "/internal/v1/account",
        "/internal/v1/accounts/kr-guest/player-data",
        "/internal/v1/account/player-data",
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::get(path)
                    .header("authorization", "Bearer internal")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{path}");
        let value = body(response).await;
        if path.ends_with("identity") || path.ends_with("account") {
            assert_eq!(value, json!({"playerId": "PLAYERID-kr"}));
        }
    }
    assert_eq!(count(&e.f, WHOAMI), 0);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    assert_eq!(count(&e.f, PLAYER_DATA), 2);
    // A pinned identity that logs into another player disables the account.
    let dir = tempfile::tempdir().unwrap();
    e.cfg.accounts[0].global_identity_file = Some(identity_file(
        dir.path(),
        json!({"kr": {"expected_player_id": "someone-else"}}),
    ));
    let c = GameClient::for_test(e.cfg.game_settings());
    assert!(matches!(
        c.call(WHOAMI, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert_eq!(status(&c)["last_error_code"], "PLAYER_MISMATCH");
    assert_eq!(status(&c)["disabled"], true);
    assert_eq!(count(&e.f, WHOAMI), 0);
}

#[tokio::test]
async fn public_global_operations_use_the_verified_routes() {
    let e = env(Region::En).await;
    let c = GameClient::for_test(e.cfg.game_settings());
    let app = api::router(
        region_around(&e.cfg, c.clone()),
        "api".into(),
        "internal".into(),
    );
    let get = |path: &'static str| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    Request::get(path)
                        .header("authorization", "Bearer api")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            (response.status(), body(response).await)
        }
    };
    let (code, value) = get("/api/v1/players/by-profile-id/9007199254740993").await;
    assert_eq!(code, 200);
    assert_eq!(value["playerProfile"]["profileId"], "9007199254740993");
    let (code, value) = get("/api/v1/events/12/rankings?ranks=1").await;
    assert_eq!(code, 200);
    assert_eq!(value["ranking"][0]["point"], 10);
    let (code, value) = get("/api/v1/servers").await;
    assert_eq!(code, 200);
    // The descriptor's `areaID` keeps its public `areaId` key.
    assert_eq!(
        value,
        json!({"servers": [{"name": "EN Region", "areaId": "3"}]})
    );
    let (_, value) = get("/api/v1/system").await;
    let routes = value["supported_rpcs"].as_array().unwrap();
    assert!(routes.contains(&json!(PROFILE)) && routes.contains(&json!(PLAYER_DATA)));
    assert!(!routes.contains(&json!(WHOAMI)) && !routes.contains(&json!(PLAYER_LOGIN)));
    let (_, value) = get("/api/v1/regions").await;
    let en = value["regions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["region"] == "en")
        .unwrap()
        .clone();
    assert_eq!(en["capability"], "global_proxy");
    for (operation, expected) in [
        ("version", "live_verified"),
        ("servers", "live_verified"),
        ("account_login", "live_verified"),
        ("player_data", "live_verified"),
        ("account_identity", "implemented_unverified"),
        ("profile", "live_verified"),
        ("event_ranking", "implemented_unverified"),
        ("event_deck", "implemented_unverified"),
        ("music_ranking", "live_verified"),
        ("challenge_ranking", "implemented_unverified"),
        ("announcements", "live_verified"),
    ] {
        assert_eq!(en["operations"][operation], expected, "{operation}");
    }
    let cn = value["regions"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(cn["capability"], "reserved");
    assert_eq!(cn["operations"]["profile"], "reserved");
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    assert_eq!(count(&e.f, WHOAMI), 0);
    // Profile and ranking requests carry the Global account headers.
    let received = e.f.received.lock().unwrap();
    let profile = received.iter().find(|r| r.0 == PROFILE).unwrap();
    assert_eq!(profile.1["x-player-bid"], UID);
    assert_eq!(profile.1["x-resource-version"], "1.0.0.104");
}
