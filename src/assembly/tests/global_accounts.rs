//! Accounts of Global regions: one SDK identity across a deployment of all regions, and what the
//! routes answer with it.

use crate::{
    assembly::fixtures::{
        client,
        global::{env, status},
        region_around,
    },
    config::fixtures::{global_config, regional_config},
};
use hyper::Request;
use serde_json::json;
use sirius_core::{
    error::AppError,
    region::Region,
    rpc::{PLAYER_DATA, PLAYER_LOGIN, PROFILE, VERSION as V, WHOAMI},
};
use sirius_game::GameClient;
use sirius_testkit::{
    game_server::{count, fixture, framed, paths, Reply},
    global_game::{upstream, Upstream},
    http::body,
    protocol::message,
    replies::whoami_reply,
    sdk::{app_key_env, identity_file, sdk_mock, UID},
};
use tower::ServiceExt;

#[tokio::test]
async fn multi_region_jp_hk_en_kr_keep_accounts_and_sessions_isolated() {
    use crate::config::DeploymentConfig;
    let dir = tempfile::tempdir().unwrap();
    // One SDK identity, one independent player per Global server.
    let identity = identity_file(dir.path(), json!({}));
    let sdk = sdk_mock().await;
    let mut clients = Vec::new();
    let mut fixtures = Vec::new();
    let mut scripts = Vec::new();
    for region in [Region::Hk, Region::En, Region::Kr] {
        let script = Upstream::new(region.name());
        let f = upstream(script.clone()).await;
        scripts.push(script);
        let c = GameClient::for_test(global_config(region, &f, &sdk, &identity).game_settings());
        clients.push(c);
        fixtures.push(f);
    }
    // JP keeps static credentials, Whoami before GetPlayerData and no Global headers.
    let id = format!("SIRIUS_TEST_ID_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&id, "jp-player");
    std::env::set_var(format!("{id}_KEY"), "jp-secret");
    let mut jp_cfg = regional_config(Region::Jp);
    jp_cfg.player_id_env = Some(id.clone());
    jp_cfg.player_credential_env = Some(format!("{id}_KEY"));
    let mut data = Reply::version();
    data.bytes = framed(message("app.player.GetPlayerDataResponse", json!({})));
    let jp_f = fixture(vec![Reply::version(), whoami_reply("jp-player"), data]).await;
    let jp = client(&jp_f, jp_cfg.clone());
    jp.call(PLAYER_DATA, json!({})).await.unwrap();
    let jp_seen = paths(&jp_f);
    assert_eq!(jp_seen, [V, WHOAMI, PLAYER_DATA]);
    for (_, headers, _) in jp_f.received.lock().unwrap().iter().skip(1) {
        assert_eq!(headers["x-player-id"], "jp-player");
        assert_eq!(headers["x-platform"], "ios");
        assert!(!headers.contains_key("x-player-bid"));
        assert!(!headers.contains_key("x-resource-version"));
    }
    for (c, f) in clients.iter().zip(&fixtures) {
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        assert_eq!(paths(f), [V, PLAYER_LOGIN, PLAYER_DATA]);
    }
    assert_eq!(sdk.count(sirius_global_sdk::CACHE_LOGIN), 3);
    for (region, f) in ["hk", "en", "kr"].iter().zip(&fixtures) {
        let received = f.received.lock().unwrap();
        assert_eq!(received[2].1["x-player-id"], format!("PLAYERID-{region}"));
        assert_eq!(
            received[2].1["x-player-credential"],
            format!("SECRETCRED-{region}-1")
        );
        assert_eq!(received[1].1["x-player-bid"], UID);
    }
    // A failure in one region does not touch the others.
    let expired = (16, "TOKEN_ILLEGAL");
    let errors = &scripts[1].call_errors;
    errors.lock().unwrap().push_back(expired);
    assert!(clients[1].call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(status(&clients[0])["session_state"], "active");
    assert_eq!(status(&clients[1])["session_state"], "relogin_pending");
    // The same shapes validate as one four-region deployment.
    let key = app_key_env();
    let path = identity.display().to_string().replace('\\', "/");
    let yaml = format!(
        r#"listen: 127.0.0.1:0
regions:
  jp:
    region: jp
    environment: release
    endpoint: https://api.example
    client_version: 1.0.3
    api_token_env: {jp_api}
    internal_token_env: {jp_internal}
    player_id_env: {id}
    player_credential_env: {id}_KEY
    default_cdn_root: https://cdn.example
    cdn_credential_env: {{"https://cdn.example": SIRIUS_UNUSED}}
{globals}"#,
        jp_api = jp_cfg.api_token_env,
        jp_internal = jp_cfg.internal_token_env,
        globals = [("hk", "https://l12-prod-hk-all-gs-sirius.gamerfusiontech.com"),
                   ("en", "https://l14-prod-va-all-gs-sirius.bilibiligame.net"),
                   ("kr", "https://l14-prod-kr-all-gs-sirius.bilibiligame.net")]
            .iter()
            .map(|(r, endpoint)| format!(
                "  {r}:\n    region: {r}\n    environment: release\n    endpoint: {endpoint}\n    client_version: 1.0.1\n    api_token_env: SIRIUS_{r}_API\n    internal_token_env: SIRIUS_{r}_INTERNAL\n    default_cdn_root: https://cdn.example/prod/{r}_fixture\n    cdn_credential_env: {{}}\n    accounts:\n      - name: {r}-guest\n        global_identity_file: \"{path}\"\n    global_login:\n      sdk_app_key_env: {key}\n      login_min_interval_seconds: 600\n"
            ))
            .collect::<String>()
    );
    let deployment = DeploymentConfig::parse(&yaml).unwrap();
    let DeploymentConfig::Multi(multi) = &deployment else {
        panic!("multi-region expected");
    };
    assert_eq!(multi.regions.len(), 4);
    assert!(multi.regions["kr"].accounts[0]
        .global_identity_file
        .is_some());
    // Global accounts require the session lock.
    assert!(DeploymentConfig::parse(&yaml.replacen(
        "    global_login:",
        "    session_lock: false\n    global_login:",
        1
    ))
    .is_err());
    // An identity file on the JP profile is rejected.
    let jp_static = format!("    player_id_env: {id}\n    player_credential_env: {id}_KEY\n");
    assert!(yaml.contains(&jp_static));
    assert!(DeploymentConfig::parse(&yaml.replacen(
        &jp_static,
        &format!(
            "    accounts:\n      - name: jp-guest\n        global_identity_file: \"{path}\"\n"
        ),
        1
    ))
    .is_err());
}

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
    let app = region_around(&e.cfg, c.clone()).router("api", "internal");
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
    let app = region_around(&e.cfg, c.clone()).router("api", "internal");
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
