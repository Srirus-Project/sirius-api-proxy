//! Path failures seen through a client.

use crate::{
    tests::support::{
        account_config, announcements_reply, blackhole_relay, client, config, empty_profile_reply,
        fixture, grpc_reply, maintenance_reply, memory_cache, pool_config, profile_call,
        protocol_failure_reply, unavailable_reply, wait_for_requests, Reply,
    },
    GameClient,
};
use serde_json::json;
use sirius_core::{
    error::AppError,
    rpc::{ANNOUNCEMENTS, PROFILE, VERSION},
};
use std::{sync::Arc, time::Duration};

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
            .call(PROFILE, json!({"playerProfileId":"1"}))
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
        let result = c.call(PROFILE, json!({"playerProfileId":"1"})).await;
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
        c.call(PROFILE, json!({"playerProfileId":"1"})).await,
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

    // A call that waits for the account's session lock until its caller gives up never reached
    // the upstream: it is not a path fault.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![Reply::version(), blocked]).await;
    let c = client(&f, account_config());
    c.call(VERSION, json!({})).await.unwrap();
    let a = c.clone();
    let first = tokio::spawn(async move { profile_call(&a).await });
    wait_for_requests(&f, 2).await;
    let waiting = c.call(PROFILE, json!({"playerProfileId":"2"}));
    assert!(tokio::time::timeout(Duration::from_millis(200), waiting)
        .await
        .is_err());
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
        .call(ANNOUNCEMENTS, json!({"selectedTab":0}))
        .await
        .unwrap();
    for _ in 0..2 {
        assert!(c.call(VERSION, json!({})).await.is_err());
    }
    assert_eq!(c.account_status().unwrap()["path"]["state"], "open");
    assert_eq!(
        c.call(ANNOUNCEMENTS, json!({"selectedTab":0}))
            .await
            .unwrap(),
        cached
    );
    assert!(matches!(
        c.call(ANNOUNCEMENTS, json!({"selectedTab":1})).await,
        Err(AppError::UpstreamUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 3);
}

/// The answer of a proxy: a page without a gRPC status.
fn error_page(http_status: u16, content_type: &str) -> Reply {
    let mut page = Reply::version().header("content-type", content_type);
    page.http_status = http_status;
    page.trailers.clear();
    page.bytes = b"<html>must-not-leak</html>".to_vec();
    page
}

#[tokio::test]
async fn an_error_page_that_never_ends_is_refused_by_its_headers() {
    for (http_status, content_type) in [
        (502, "text/html"),
        (200, "text/html"),
        // The type alone does not make it an answer of the game.
        (503, "application/grpc"),
    ] {
        let mut page = error_page(http_status, content_type)
            .header("x-server-time", "2026-12-24T00:00:00Z")
            .header("x-sirius-error-code", "PAGE_OF_A_PROXY");
        page.endless = true;
        let f = fixture(vec![page, Reply::version()]).await;
        let relay = blackhole_relay(&f.url).await;
        let mut cfg = config();
        cfg.upstream.anonymous_attempts = 3;
        cfg.endpoint = relay.url.clone();
        let c = GameClient::for_test(cfg);
        let refused = c.call(VERSION, json!({}));
        let refused = tokio::time::timeout(Duration::from_secs(5), refused).await;
        // Not repeated, although a connection that breaks is.
        assert!(matches!(refused.unwrap(), Err(AppError::Protocol)));
        assert_eq!(f.received.lock().unwrap().len(), 1);
        let path = c.account_status().unwrap()["path"].clone();
        assert_eq!(path["failures"], 1, "{http_status} {content_type}");
        // What the headers say is known as before.
        let seen = c.observation().await;
        assert_eq!(seen.server_time.as_deref(), Some("2026-12-24T00:00:00Z"));
        assert_eq!(seen.application_code.as_deref(), Some("PAGE_OF_A_PROXY"));
        assert_eq!(seen.grpc_status, None);
        // Only the stream of the page is gone, not its connection.
        c.call(VERSION, json!({})).await.unwrap();
        assert_eq!(relay.accepts(), 1);
        assert_eq!(c.account_status().unwrap()["path"]["failures"], 0);
    }
}

#[tokio::test]
async fn an_oversized_error_page_is_a_path_fault_and_an_oversized_answer_is_none() {
    let mut page = error_page(502, "text/html");
    page.bytes = vec![b' '; 4096];
    let mut answer = Reply::version();
    answer.bytes = vec![0; 4096];
    let f = fixture(vec![Reply::version(), page, answer]).await;
    let mut cfg = config();
    cfg.upstream.max_response_bytes = 1024;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    // The answer neither counts nor ends the streak.
    for failures in [1, 1] {
        let refused = c.call(VERSION, json!({})).await;
        assert!(matches!(refused, Err(AppError::Protocol)));
        assert_eq!(c.account_status().unwrap()["path"]["failures"], failures);
    }
}

#[tokio::test]
async fn an_answer_of_headers_alone_is_judged_by_its_grpc_status() {
    let mut refusal = Reply::version()
        .header("grpc-status", "16")
        .header("x-sirius-error-code", "FIXTURE_CODE");
    refusal.bytes.clear();
    refusal.trailers.clear();
    let f = fixture(vec![unavailable_reply(), refusal]).await;
    let c = client(&f, config());
    for (status, failures) in [(14, 1), (16, 0)] {
        let refused = c.call(VERSION, json!({})).await;
        assert!(matches!(refused, Err(AppError::Grpc(s)) if s == status));
        assert_eq!(c.account_status().unwrap()["path"]["failures"], failures);
    }
    let code = c.observation().await.application_code;
    assert_eq!(code.as_deref(), Some("FIXTURE_CODE"));
}
