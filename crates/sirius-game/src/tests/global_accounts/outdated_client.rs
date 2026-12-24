//! No login while the game demands a newer client.

use crate::{
    tests::support::{
        count,
        global::{env, status, Env},
    },
    GameClient,
};
use serde_json::json;
use sirius_core::{
    error::AppError,
    region::Region,
    rpc::{PLAYER_DATA, PLAYER_LOGIN, SERVER_LIST, VERSION},
};
use sirius_testkit::capture::lines;
use std::{sync::Arc, time::Duration};

const REFUSED: (u16, &str) = (16, "CLIENT_UPDATE_REQUIRED");

/// A call that needs no account learns of the demand.
async fn demand_a_newer_client(e: &Env, c: &Arc<GameClient>) {
    e.script.call_errors.lock().unwrap().push_back(REFUSED);
    let result = c.call(SERVER_LIST, json!({})).await;
    assert!(matches!(result, Err(AppError::Grpc(16))));
}

#[tokio::test]
async fn an_outdated_client_spends_no_login_until_a_version_call_succeeds() {
    let e = env(Region::En).await;
    let c = GameClient::for_test(e.cfg.clone());
    c.call(VERSION, json!({})).await.unwrap();
    let events = lines(async {
        demand_a_newer_client(&e, &c).await;
        for _ in 0..3 {
            assert!(matches!(
                c.call(PLAYER_DATA, json!({})).await,
                Err(AppError::AccountUnavailable)
            ));
        }
    })
    .await;
    // The demand is logged, and not every call that it stops.
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].contains("raise client_version"), "{events:?}");
    let s = status(&c);
    assert_eq!(s["last_error_code"], "CLIENT_UPDATE_REQUIRED");
    assert_eq!(s["logins_24h"], 0);
    assert_eq!(s["disabled"], false);
    assert_eq!(s["session_state"], "none");
    assert_eq!(e.sdk.count(sirius_global_sdk::CACHE_LOGIN), 0);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 0);
    // The versions become too old, so the next call renews them first.
    c.age_version_for_test(Duration::from_secs(601)).await;
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(count(&e.f, VERSION), 2);
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    let s = status(&c);
    assert_eq!(s["logins_24h"], 1);
    assert_eq!(s["session_state"], "active");
    assert!(s["last_error_code"].is_null());
}

#[tokio::test]
async fn an_account_with_a_session_works_on_while_the_client_is_outdated() {
    let e = env(Region::En).await;
    let c = GameClient::for_test(e.cfg.clone());
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    demand_a_newer_client(&e, &c).await;
    // Its own call may be refused for the same reason without ending the session.
    e.script.call_errors.lock().unwrap().push_back(REFUSED);
    assert!(matches!(
        c.call(PLAYER_DATA, json!({})).await,
        Err(AppError::Grpc(16))
    ));
    c.call(PLAYER_DATA, json!({})).await.unwrap();
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    assert_eq!(status(&c)["session_state"], "active");
}
