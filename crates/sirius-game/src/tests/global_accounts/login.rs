//! PlayerLogin, relogin and the signals that disable or cool down an account.

use crate::{
    tests::support::{
        config, count,
        global::{env, global_pool, status},
        paths, public_call,
        sdk::{ACCESS_KEY, ID_TOKEN, REFRESHED_ID_TOKEN, UDID, UID, UNITY_ID},
    },
    GameClient,
};
use hyper::header::HeaderMap;
use prost_reflect::DynamicMessage;
use serde_json::json;
use sirius_core::{
    error::AppError,
    region::Region,
    rpc::{EVENT_RANKING, PLAYER_DATA, PLAYER_LOGIN, VERSION as V, WHOAMI},
};
use std::time::Duration;

fn x_headers(headers: &HeaderMap) -> std::collections::BTreeSet<String> {
    headers
        .keys()
        .map(|k| k.as_str().to_owned())
        .filter(|k| k.starts_with("x-"))
        .collect()
}

#[tokio::test]
async fn verify_performs_one_cache_login_and_one_player_login() {
    let e = env(Region::En).await;
    let c = GameClient::for_test(e.cfg.clone());
    let summary = c.verify_global_account("en-guest", false).await.unwrap();
    assert_eq!(summary["player_login"], "ok");
    assert_eq!(summary["sdk_cache_login"], "ok");
    assert_eq!(summary["new_player"], true);
    assert_eq!(summary["cp_server_name"], "global server");
    assert_eq!(summary["player_pin"], "unset");
    assert!(summary.get("player_id").is_none());
    let text = summary.to_string();
    for secret in [
        UID,
        ACCESS_KEY,
        ID_TOKEN,
        "SECRETCRED",
        "PLAYERID",
        UDID,
        UNITY_ID,
    ] {
        assert!(!text.contains(secret), "{secret}");
    }
    assert_eq!(e.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    assert_eq!(e.sdk.count(sirius_global_sdk::TOURIST_LOGIN), 0);
    assert_eq!(paths(&e.f), [PLAYER_LOGIN]);
    let shown = GameClient::for_test(e.cfg.clone())
        .verify_global_account("en-guest", true)
        .await
        .unwrap();
    assert_eq!(shown["player_id"], "PLAYERID-en");
    assert!(matches!(
        c.verify_global_account("missing", false).await,
        Err(AppError::NotFound)
    ));
    let jp = GameClient::for_test(config());
    assert!(matches!(
        jp.verify_global_account("x", false).await,
        Err(AppError::UnsupportedRegionOperation)
    ));
}

#[tokio::test]
async fn lazy_login_happens_once_for_concurrent_calls_with_verified_headers() {
    let e = env(Region::Hk).await;
    let c = GameClient::for_test(e.cfg.clone());
    assert_eq!(status(&c)["session_state"], "none");
    // No login before the first authenticated request.
    assert!(e.f.received.lock().unwrap().is_empty());
    let calls = (0..10)
        .map(|_| {
            let c = c.clone();
            tokio::spawn(async move { c.call(PLAYER_DATA, json!({})).await })
        })
        .collect::<Vec<_>>();
    for call in calls {
        assert_eq!(call.await.unwrap().unwrap()["chatReportUsedToday"], 3);
    }
    assert_eq!(e.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    assert_eq!(count(&e.f, V), 1);
    assert_eq!(count(&e.f, PLAYER_DATA), 10);
    assert_eq!(count(&e.f, WHOAMI), 0);
    let received = e.f.received.lock().unwrap();
    let login = received.iter().find(|r| r.0 == PLAYER_LOGIN).unwrap();
    // PlayerLogin: exactly the client's login headers, no player or version headers.
    assert_eq!(
        x_headers(&login.1),
        [
            "x-client-version",
            "x-platform",
            "x-player-bid",
            "x-request-id"
        ]
        .map(String::from)
        .into()
    );
    assert_eq!(login.1["x-player-bid"], UID);
    assert_eq!(login.1["x-platform"], "android");
    assert_eq!(login.1["x-client-version"], "1.0.1");
    // The SDK app_ver follows the configured client version.
    {
        let requests = e.sdk.requests.lock().unwrap();
        let cache = requests
            .iter()
            .find(|r| r.0 == sirius_global_sdk::CACHE_LOGIN)
            .unwrap();
        assert_eq!(cache.2["app_ver"], "1.0.1");
    }
    let request = DynamicMessage::decode(
        global_pool()
            .get_message_by_name("app.playerlogin.PlayerLoginRequest")
            .unwrap(),
        &login.2[5..],
    )
    .unwrap();
    let request = serde_json::to_value(request).unwrap();
    assert_eq!(
        request,
        json!({"sdkUid": UID, "sdkAccessToken": ACCESS_KEY, "deviceModel": "Fixture SM-FIXTURE",
               "operatingSystem": "Android OS 12 / API-32 (FIXTURE)", "clientVersion": "1.0.1",
               "uuid": {"identifier": UNITY_ID}, "clientPackage": "com.bilibili.sirius",
               "globalChannelId": 2001, "brandId": 5, "areaId": 6, "idToken": REFRESHED_ID_TOKEN})
    );
    // Authenticated reads: the header set verified live for GetPlayerData.
    for data in received.iter().filter(|r| r.0 == PLAYER_DATA) {
        assert_eq!(
            x_headers(&data.1),
            [
                "x-client-version",
                "x-master-version",
                "x-platform",
                "x-player-bid",
                "x-player-credential",
                "x-player-id",
                "x-request-id",
                "x-resource-version",
            ]
            .map(String::from)
            .into()
        );
        assert_eq!(data.1["x-player-bid"], UID);
        assert_eq!(data.1["x-player-id"], "PLAYERID-hk");
        assert_eq!(data.1["x-player-credential"], "SECRETCRED-hk-1");
        assert_eq!(data.1["x-master-version"], "master-hk");
        assert_eq!(data.1["x-resource-version"], "1.0.0.104");
        assert_eq!(data.1["x-platform"], "android");
    }
    // Anonymous Global calls still carry no account headers.
    let version = received.iter().find(|r| r.0 == V).unwrap();
    assert!(!version.1.contains_key("x-player-bid"));
    assert!(!version.1.contains_key("x-player-credential"));
    drop(received);
    let s = status(&c);
    assert_eq!(s["session_state"], "active");
    assert_eq!(s["logins_24h"], 1);
    assert!(s["last_login_at"].is_string());
}

#[tokio::test]
async fn token_signals_relogin_without_replay_and_repeated_failure_disables() {
    let e = env(Region::En).await;
    let c = GameClient::for_test(e.cfg.clone());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::Grpc(16))
    ));
    // The failed logical request is not replayed.
    assert_eq!(count(&e.f, PLAYER_DATA), 2);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    let s = status(&c);
    assert_eq!(s["session_state"], "relogin_pending");
    assert_eq!(s["last_error_code"], "TOKEN_ILLEGAL");
    assert_eq!(s["disabled"], false);
    // TOKEN_*: the next request revalidates the SDK identity, then logs in again.
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(e.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 2);
    let last = e.f.received.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(last["x-player-credential"], "SECRETCRED-en-2");
    assert_eq!(status(&c)["session_state"], "active");
    assert!(status(&c).get("last_error_code").is_none());
    // PLAYER_NOT_*: a new PlayerLogin without another SDK request.
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((5, "PLAYER_NOT_FOUND"));
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(e.sdk.count(sirius_global_sdk::CACHE_LOGIN), 2);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 3);
    // gRPC 16 without an application code is a token failure too; failing again right
    // after the fresh login disables the account for an operator.
    e.script
        .call_errors
        .lock()
        .unwrap()
        .extend([(16, ""), (16, "TOKEN_MISSING")]);
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(count(&e.f, PLAYER_LOGIN), 4);
    assert_eq!(status(&c)["disabled"], true);
    let before = e.f.received.lock().unwrap().len();
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert_eq!(e.f.received.lock().unwrap().len(), before);
    assert_eq!(count(&e.f, WHOAMI), 0);
}

#[tokio::test]
async fn looked_up_player_not_found_keeps_the_session_and_answers_not_found() {
    let e = env(Region::Hk).await;
    let c = GameClient::for_test(e.cfg.clone());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    // Live 2026-09-27: another region's (or an unknown) profile ID answers gRPC 2 with
    // PLAYER_NOT_FOUND about the target. Repeating it must not disable the account.
    for _ in 0..3 {
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((2, "PLAYER_NOT_FOUND"));
        assert!(matches!(
            public_call(
                &c,
                sirius_internal::peer::Operation::Profile {
                    profile_id: 99999999999
                }
            )
            .await,
            Err(AppError::NotFound)
        ));
    }
    let s = status(&c);
    assert_eq!(s["session_state"], "active");
    assert_eq!(s["disabled"], false);
    assert!(s.get("last_error_code").is_none());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    let last = e.f.received.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(last["x-player-credential"], "SECRETCRED-hk-1");
    // Other codes on a lookup still describe the account's own session.
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    assert!(matches!(
        public_call(
            &c,
            sirius_internal::peer::Operation::Profile {
                profile_id: 99999999999
            }
        )
        .await,
        Err(AppError::Grpc(16))
    ));
    assert_eq!(status(&c)["session_state"], "relogin_pending");
}

#[tokio::test]
async fn maintenance_during_player_login_is_maintenance_not_an_account_failure() {
    let e = env(Region::En).await;
    e.script
        .login_errors
        .lock()
        .unwrap()
        .push_back((2, "UNDER_MAINTENANCE"));
    let c = GameClient::for_test(e.cfg.clone());
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::Maintenance(2))
    ));
    let s = status(&c);
    assert_eq!(s["disabled"], false);
    assert_ne!(s["session_state"], "cooling");
    // Across peers it stays a game outcome, not a node fault.
    let failure: sirius_internal::peer::Failure = AppError::Maintenance(2).into();
    assert!(matches!(
        failure,
        sirius_internal::peer::Failure::Game { grpc_status: 2 }
    ));
    c.call(PLAYER_DATA, json!({})).await.unwrap();
}

#[tokio::test]
async fn ban_disables_and_login_queue_cools_down_without_polling() {
    for (errors, calls, expected) in [
        (vec![(7, "BAN_ACCOUNT")], vec![], "disabled"),
        (vec![], vec![(7, "BAN_BILLING")], "disabled"),
        (vec![(8, "AEGIS_QUEUE")], vec![], "cooling"),
        (vec![(14, "AEGIS_SERVER_FULL")], vec![], "cooling"),
    ] {
        let e = env(Region::Kr).await;
        e.script.login_errors.lock().unwrap().extend(errors.clone());
        e.script.call_errors.lock().unwrap().extend(calls.clone());
        let c = GameClient::for_test(e.cfg.clone());
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        let s = status(&c);
        assert_eq!(s["session_state"], expected, "{errors:?} {calls:?}");
        assert_eq!(
            s["last_error_code"],
            errors.iter().chain(&calls).next().unwrap().1
        );
        if expected == "cooling" {
            let remaining = s["cooldown_remaining_seconds"].as_u64().unwrap();
            assert!((890..=900).contains(&remaining), "{remaining}");
        } else {
            assert_eq!(s["disabled"], true);
        }
        let before = e.f.received.lock().unwrap().len();
        let sdk_before = e.sdk.requests.lock().unwrap().len();
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
        assert_eq!(e.f.received.lock().unwrap().len(), before);
        assert_eq!(e.sdk.requests.lock().unwrap().len(), sdk_before);
    }
}

#[tokio::test]
async fn response_cache_scope_survives_credential_rotation() {
    let mut e = env(Region::En).await;
    e.cfg.response_cache = serde_json::from_value(json!({"backend": "memory", "ttl_ms": 60000,
        "max_entries": 100, "max_bytes": 1000000, "max_entry_bytes": 100000}))
    .unwrap();
    let c = GameClient::for_test(e.cfg.clone());
    let ranking = json!({"eventId": "12", "ranks": [1]});
    c.call(EVENT_RANKING, ranking.clone()).await.unwrap();
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(count(&e.f, PLAYER_LOGIN), 2);
    // The rotated credential does not change the account's cache scope.
    c.call(EVENT_RANKING, ranking).await.unwrap();
    assert_eq!(count(&e.f, EVENT_RANKING), 1);
}

#[tokio::test]
async fn global_mismatch_keeps_session_and_account_and_logins_never_carry_versions() {
    let e = env(Region::Hk).await;
    let c = GameClient::for_test(e.cfg.clone());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    let push = |status: u16, code: &'static str| {
        e.script
            .call_errors
            .lock()
            .unwrap()
            .push_back((status, code))
    };
    push(16, "MASTER_VERSION_MISMATCH");
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::Grpc(16))
    ));
    // The next call refreshes Version first, without the rejected header; the game still
    // announces the same version, so refreshes back off instead of repeating per call.
    push(16, "MASTER_VERSION_MISMATCH");
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    let s = status(&c);
    assert_eq!(s["disabled"], false);
    assert_eq!(s["session_state"], "active");
    assert_eq!(s["last_error_code"], "MASTER_VERSION_MISMATCH");
    assert_eq!(s["consecutive_failures"], 0);
    assert_eq!(count(&e.f, V), 2);
    assert!(c.version_state_for_test().await.2);
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(count(&e.f, V), 2);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    assert_eq!(e.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    // A relogin after the retry window, once the version is due for a refresh again.
    c.age_version_for_test(Duration::from_secs(601)).await;
    push(16, "TOKEN_ILLEGAL");
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(count(&e.f, PLAYER_LOGIN), 2);
    let received = e.f.received.lock().unwrap();
    let versions = received
        .iter()
        .filter(|r| r.0 == V)
        .map(|r| r.1.contains_key("x-master-version"))
        .collect::<Vec<_>>();
    // The second mismatch left the version suspect until a Version call succeeds.
    assert_eq!(versions, [false, false, false]);
    for login in received.iter().filter(|r| r.0 == PLAYER_LOGIN) {
        assert!(!login.1.contains_key("x-master-version"));
        assert!(!login.1.contains_key("x-resource-version"));
    }
    assert_eq!(count_in(&received, WHOAMI), 0);
}

fn count_in(received: &[(String, HeaderMap, Vec<u8>)], path: &str) -> usize {
    received.iter().filter(|r| r.0 == path).count()
}

#[tokio::test]
async fn global_login_client_update_required_does_not_disable() {
    let e = env(Region::En).await;
    let refused = (16, "CLIENT_UPDATE_REQUIRED");
    e.script.login_errors.lock().unwrap().push_back(refused);
    let c = GameClient::for_test(e.cfg.clone());
    // Only the first call logs in: see `outdated_client`.
    for _ in 0..2 {
        assert!(matches!(
            c.call(PLAYER_DATA, json!({})).await,
            Err(AppError::AccountUnavailable)
        ));
    }
    let s = status(&c);
    assert_eq!(s["disabled"], false);
    assert_eq!(s["last_error_code"], "CLIENT_UPDATE_REQUIRED");
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    c.age_version_for_test(Duration::from_secs(601)).await;
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    // The SDK identity was never marked stale: one cache.login for two PlayerLogins.
    assert_eq!(e.sdk.count(sirius_global_sdk::CACHE_LOGIN), 1);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 2);
    assert_eq!(count(&e.f, V), 2);
    assert_eq!(status(&c)["session_state"], "active");
}
