//! SDK refusals, SDK outages and login limits.

use crate::{
    client::GameClient,
    error::AppError,
    global_sdk,
    region::Region,
    tests::support::{
        count,
        global::{env, status},
        sdk::SDK_HTTP_ERROR,
        write_private,
    },
};
use serde_json::{json, Value};
use sirius_core::rpc::{PLAYER_DATA, PLAYER_LOGIN, SERVER_LIST, VERSION as V};

#[tokio::test]
async fn sdk_failures_stop_logins_and_captcha_needs_an_operator() {
    let e = env(Region::En).await;
    e.sdk
        .codes
        .lock()
        .unwrap()
        .push_back(global_sdk::CAPTCHA_CODE);
    let c = GameClient::for_test(e.cfg.game_settings());
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    let s = status(&c);
    assert_eq!(s["disabled"], true);
    assert_eq!(s["last_error_code"], "SDK_CAPTCHA");
    // No PlayerLogin (or Version) after an SDK refusal, and no SDK retry.
    assert_eq!(count(&e.f, PLAYER_LOGIN), 0);
    assert_eq!(e.sdk.requests.lock().unwrap().len(), 1);
    // A CAPTCHA is a refusal of the identity: a reload does not retry it before
    // sdk_refusal_retry_seconds; a restart without a state directory does.
    assert_eq!(s["sdk_session"], "refused");
    c.reload_accounts().await.unwrap();
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(status(&c)["last_error_code"], "SDK_CAPTCHA");
    assert!(status(&c).get("last_sdk_code").is_none());
    assert_eq!(e.sdk.requests.lock().unwrap().len(), 1);
    let restarted = GameClient::for_test(e.cfg.game_settings());
    restarted.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 2);
    assert!(status(&restarted).get("last_sdk_code").is_none());
}

#[tokio::test]
async fn sdk_refusal_reports_the_numeric_sdk_code_for_the_operator() {
    let e = env(Region::En).await;
    e.sdk.codes.lock().unwrap().push_back(500_001);
    let c = GameClient::for_test(e.cfg.game_settings());
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    let s = status(&c);
    assert_eq!(s["disabled"], true);
    assert_eq!(s["last_error_code"], "SDK_REFUSED");
    assert_eq!(s["last_sdk_code"], 500_001);
    assert_eq!(s["sdk_session"], "refused");
    // A reload does not retry a refused identity before sdk_refusal_retry_seconds.
    c.reload_accounts().await.unwrap();
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 1);
    assert_eq!(status(&c)["last_sdk_code"], 500_001);
    // A replaced identity file (new access key) starts a new SDK session.
    let path = e.cfg.accounts[0].global_identity_file.clone().unwrap();
    let mut identity: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    identity["sdk"]["access_key"] = json!("SECRETACCESSKEY-new");
    write_private(&path, &identity);
    c.reload_accounts().await.unwrap();
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(e.sdk.count(global_sdk::CACHE_LOGIN), 2);
    assert!(status(&c).get("last_sdk_code").is_none());
}

#[tokio::test]
async fn sdk_transient_failures_open_the_sdk_path_and_never_cool_the_account() {
    let e = env(Region::En).await;
    e.sdk
        .codes
        .lock()
        .unwrap()
        .extend([SDK_HTTP_ERROR, SDK_HTTP_ERROR]);
    let c = GameClient::for_test(e.cfg.game_settings());
    let sdk_path = |c: &GameClient| c.account_status().unwrap()["sdk_path"].clone();
    assert_eq!(sdk_path(&c)["state"], "closed");
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    let s = status(&c);
    assert_eq!(s["consecutive_failures"], 0);
    assert_eq!(s["cooldown_remaining_seconds"], 0);
    assert_eq!(s["disabled"], false);
    assert_eq!(s["last_error_code"], "SDK_PROTOCOL");
    assert_eq!(sdk_path(&c)["failures"], 1);
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(sdk_path(&c)["state"], "open");
    assert_eq!(status(&c)["consecutive_failures"], 0);
    // An open SDK path refuses before the SDK request and spends no login.
    let sdk_requests = e.sdk.requests.lock().unwrap().len();
    assert_eq!(status(&c)["logins_24h"], 2);
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::UpstreamUnavailable)
    ));
    assert_eq!(e.sdk.requests.lock().unwrap().len(), sdk_requests);
    assert_eq!(status(&c)["logins_24h"], 2);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 0);
    // The game path is untouched; a successful probe closes the SDK path.
    assert_eq!(c.account_status().unwrap()["path"]["state"], "closed");
    c.test_path(true).expire_for_test();
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(sdk_path(&c)["state"], "closed");
    assert_eq!(status(&c)["session_state"], "active");
}

#[tokio::test]
async fn open_game_path_refuses_global_calls_before_any_login() {
    let e = env(Region::Hk).await;
    let c = GameClient::for_test(e.cfg.game_settings());
    c.call(V, json!({})).await.unwrap();
    e.script
        .call_errors
        .lock()
        .unwrap()
        .extend([(14, ""), (14, "")]);
    for _ in 0..2 {
        assert!(matches!(
            c.call(SERVER_LIST, json!({})).await,
            Err(AppError::Grpc(14))
        ));
    }
    assert_eq!(c.account_status().unwrap()["path"]["state"], "open");
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::UpstreamUnavailable)
    ));
    assert_eq!(count(&e.f, PLAYER_LOGIN), 0);
    assert!(e.sdk.requests.lock().unwrap().is_empty());
    let s = status(&c);
    assert_eq!(s["logins_24h"], 0);
    assert_eq!(s["consecutive_failures"], 0);
    assert_eq!(s["session_state"], "none");
}

#[tokio::test]
async fn concurrent_device_and_login_rate_limits_defer_logins() {
    // CONCURRENT_DEVICE invalidates and cools down; reaching the limit disables.
    let mut e = env(Region::Hk).await;
    e.cfg.global_login.as_mut().unwrap().concurrent_device_limit = 2;
    let c = GameClient::for_test(e.cfg.game_settings());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "CONCURRENT_DEVICE"));
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    let s = status(&c);
    assert_eq!(s["session_state"], "cooling");
    assert_eq!(s["disabled"], false);
    assert!(s["cooldown_remaining_seconds"].as_u64().unwrap() > 0);
    let mut limited = e.cfg.clone();
    limited
        .global_login
        .as_mut()
        .unwrap()
        .concurrent_device_limit = 1;
    let c = GameClient::for_test(limited.game_settings());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "CONCURRENT_DEVICE"));
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    assert_eq!(status(&c)["disabled"], true);

    // Minimum login interval: a re-login inside the interval is deferred, not sent.
    e.cfg
        .global_login
        .as_mut()
        .unwrap()
        .login_min_interval_seconds = 3600;
    let c = GameClient::for_test(e.cfg.game_settings());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    let logins = count(&e.f, PLAYER_LOGIN);
    let sdk_requests = e.sdk.requests.lock().unwrap().len();
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert_eq!(count(&e.f, PLAYER_LOGIN), logins);
    assert_eq!(e.sdk.requests.lock().unwrap().len(), sdk_requests);
    let s = status(&c);
    assert_eq!(s["session_state"], "cooling");
    assert!(s["cooldown_remaining_seconds"].as_u64().unwrap() > 3500);
    // Reload re-enables accounts but keeps the login history, so it cannot bypass limits.
    c.reload_accounts().await.unwrap();
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert_eq!(count(&e.f, PLAYER_LOGIN), logins);

    // Daily cap.
    e.cfg
        .global_login
        .as_mut()
        .unwrap()
        .login_min_interval_seconds = 0;
    e.cfg.global_login.as_mut().unwrap().max_logins_per_day = 1;
    let c = GameClient::for_test(e.cfg.game_settings());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    let logins = count(&e.f, PLAYER_LOGIN);
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert_eq!(count(&e.f, PLAYER_LOGIN), logins);
    let s = status(&c);
    assert_eq!(s["logins_24h"], 1);
    assert!(s["cooldown_remaining_seconds"].as_u64().unwrap() > 86_000);
}
