//! Path failures seen through a client.

use super::memory_cache;
use crate::{
    client::VERSION,
    error::AppError,
    tests::support::{
        account_config, announcements_reply, api_region, client, config, empty_profile_reply,
        fixture, grpc_reply, maintenance_reply, pool_config, protocol_failure_reply,
        unavailable_reply, wait_for_requests, Reply,
    },
};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn single_account_path_faults_cool_only_that_account() {
    let mut cfg = pool_config();
    cfg.account_pool.cooldown_seconds = 60;
    let f = fixture(vec![
        Reply::version(),
        grpc_reply("14"),
        empty_profile_reply(),
        grpc_reply("14"),
    ])
    .await;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    for expected in [Err(AppError::Grpc(14)), Ok(()), Err(AppError::Grpc(14))] {
        let result = c
            .call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await
            .map(|_| ());
        assert_eq!(format!("{result:?}"), format!("{expected:?}"));
    }
    let status = c.account_status().unwrap();
    let seen = f.received.lock().unwrap();
    assert_eq!(seen[1].1["x-player-id"], "player-one");
    assert_eq!(seen[2].1["x-player-id"], "player-two");
    assert_eq!(seen[3].1["x-player-id"], "player-one");
    assert_eq!(status["accounts"][0]["consecutive_failures"], 2);
    assert!(
        status["accounts"][0]["cooldown_remaining_seconds"]
            .as_u64()
            .unwrap()
            > 50
    );
    assert_eq!(status["accounts"][1]["consecutive_failures"], 0);
    assert_eq!(status["path"]["state"], "closed");
    assert_eq!(status["path"]["failures"], 1);
}

#[tokio::test]
async fn grpc_8_and_13_stay_account_faults_and_never_open_the_path() {
    let mut cfg = pool_config();
    cfg.account_pool.failure_threshold = 1;
    let f = fixture(vec![Reply::version(), grpc_reply("13"), grpc_reply("8")]).await;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    for status in [13, 8] {
        let result = c
            .call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await;
        assert!(matches!(result, Err(AppError::Grpc(s)) if s == status));
    }
    let status = c.account_status().unwrap();
    for account in status["accounts"].as_array().unwrap() {
        assert_eq!(account["consecutive_failures"], 1);
        assert!(account["cooldown_remaining_seconds"].as_u64().unwrap() > 0);
    }
    assert_eq!(status["path"]["state"], "closed");
    assert_eq!(status["path"]["failures"], 0);
}

#[tokio::test]
async fn anonymous_path_faults_open_the_path_without_touching_accounts() {
    let f = fixture(vec![protocol_failure_reply(), protocol_failure_reply()]).await;
    let c = client(&f, pool_config());
    for _ in 0..2 {
        assert!(matches!(
            c.call(VERSION, json!({})).await,
            Err(AppError::Protocol)
        ));
    }
    let status = c.account_status().unwrap();
    assert_eq!(status["path"]["state"], "open");
    // The bootstrap Version of an authenticated call is refused before contact.
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::UpstreamUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
    let status = c.account_status().unwrap();
    for account in status["accounts"].as_array().unwrap() {
        assert_eq!(account["consecutive_failures"], 0);
        assert_eq!(account["active_calls"], 0);
    }
}

#[tokio::test]
async fn application_codes_on_grpc_14_are_answers_not_path_faults() {
    let f = fixture(vec![
        unavailable_reply(),
        unavailable_reply().header("x-sirius-error-code", "AEGIS_SERVER_FULL"),
        unavailable_reply(),
        maintenance_reply("14"),
    ])
    .await;
    let c = client(&f, config());
    let path = || c.account_status().unwrap()["path"].clone();
    assert!(c.call(VERSION, json!({})).await.is_err());
    assert_eq!(path()["failures"], 1);
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(path()["failures"], 0);
    assert!(c.call(VERSION, json!({})).await.is_err());
    assert_eq!(path()["failures"], 1);
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Maintenance(14))
    ));
    assert_eq!(path()["failures"], 0);
    assert_eq!(path()["state"], "closed");
}

#[tokio::test]
async fn cancelled_calls_and_queue_timeouts_record_no_path_fault() {
    // A probe cancelled before its deadline records nothing and releases the probe slot.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = Reply::version();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![
        protocol_failure_reply(),
        protocol_failure_reply(),
        blocked,
        Reply::version(),
    ])
    .await;
    let c = client(&f, config());
    for _ in 0..2 {
        assert!(c.call(VERSION, json!({})).await.is_err());
    }
    c.test_path(false).expire_for_test();
    let a = c.clone();
    let probe = tokio::spawn(async move { a.call(VERSION, json!({})).await });
    wait_for_requests(&f, 3).await;
    assert_eq!(c.account_status().unwrap()["path"]["state"], "probing");
    probe.abort();
    assert!(probe.await.unwrap_err().is_cancelled());
    let path = c.account_status().unwrap()["path"].clone();
    assert_eq!(
        (path["state"].as_str(), path["failures"].as_u64()),
        (Some("open"), Some(2))
    );
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(c.account_status().unwrap()["path"]["state"], "closed");
    gate.add_permits(1);

    // A call that waits for the account's session lock until its (routed) deadline never
    // reached the upstream: it is not a path fault.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![Reply::version(), blocked]).await;
    let mut cfg = account_config();
    cfg.node_routing = Some(crate::node_routing::Config {
        timeout_ms: 200,
        ..Default::default()
    });
    let region = api_region(&f, cfg);
    let c = region.client();
    c.call(VERSION, json!({})).await.unwrap();
    let a = c.clone();
    let first = tokio::spawn(async move {
        a.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await
    });
    wait_for_requests(&f, 2).await;
    assert!(matches!(
        region
            .queries()
            .call(crate::peer::Operation::Profile { profile_id: 2 })
            .await,
        Err(AppError::Timeout)
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["path"]["failures"], 0);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    assert_eq!(f.received.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn cache_hits_are_served_while_the_path_is_open() {
    let f = fixture(vec![
        announcements_reply(),
        protocol_failure_reply(),
        protocol_failure_reply(),
    ])
    .await;
    let mut cfg = config();
    cfg.response_cache = memory_cache(60_000);
    let c = client(&f, cfg);
    let cached = c
        .call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
        .await
        .unwrap();
    for _ in 0..2 {
        assert!(c.call(VERSION, json!({})).await.is_err());
    }
    assert_eq!(c.account_status().unwrap()["path"]["state"], "open");
    assert_eq!(
        c.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
            .await
            .unwrap(),
        cached
    );
    assert!(matches!(
        c.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":1}))
            .await,
        Err(AppError::UpstreamUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 3);
}
