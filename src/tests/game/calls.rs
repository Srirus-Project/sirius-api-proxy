//! Unary calls: headers, trailers, limits, retries and coalescing.

use crate::{
    client::{GameClient, ANNOUNCEMENT, VERSION},
    error::AppError,
    tests::support::{
        account_config, announcements_reply, client, config, copy_protocol_bundle,
        edit_version_proto, empty_profile_reply, fixture, framed, message, public_call,
        ranking_reply, unavailable_reply, wait_for_requests, whoami_reply, Reply,
    },
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn h2_unary_reads_trailers_and_sends_only_anonymous_headers() {
    let f = fixture(vec![Reply::version()]).await;
    let c = client(&f, config());
    assert_eq!(
        c.call(VERSION, json!({})).await.unwrap()["version"],
        "master-fixture"
    );
    let seen = f.received.lock().unwrap();
    assert_eq!(seen[0].0, VERSION);
    assert_eq!(seen[0].1["x-platform"], "ios");
    assert!(seen[0].1.contains_key("x-request-id"));
    assert!(!seen[0].1.contains_key("x-player-credential"));
    assert_eq!(seen[0].2, [0, 0, 0, 0, 0]);
}

#[tokio::test]
async fn malformed_or_missing_grpc_status_is_not_success() {
    let mut missing = Reply::version();
    missing.trailers.clear();
    let mut malformed = Reply::version();
    malformed.bytes[4] = 255;
    let mut compressed = Reply::version();
    compressed.bytes[0] = 1;
    let mut http_error = Reply::version();
    http_error.http_status = 403;
    for reply in [missing, malformed, compressed, http_error] {
        let f = fixture(vec![reply]).await;
        let c = client(&f, config());
        assert!(matches!(
            c.call(VERSION, json!({})).await,
            Err(AppError::Protocol)
        ));
    }
}

#[tokio::test]
async fn announcement_serializes_nested_int64_and_enums() {
    let mut reply = Reply::version();
    reply.bytes = framed(message(
        "app.announcement.GetResponse",
        json!({"announcement":{"id":"9007199254740993","category":"MAINTENANCE","title":"Maintenance"}}),
    ));
    let f = fixture(vec![reply]).await;
    let c = client(&f, config());
    let v = c
        .call(ANNOUNCEMENT, json!({"id":"9007199254740993"}))
        .await
        .unwrap();
    assert_eq!(v["announcement"]["id"], "9007199254740993");
    assert_eq!(v["announcement"]["category"], "MAINTENANCE");
}

#[tokio::test]
async fn deadline_bounds_stalled_body_and_marks_snapshot_stale() {
    let mut reply = Reply::version();
    reply.delay = Duration::from_millis(300);
    let f = fixture(vec![reply]).await;
    let mut c = client(&f, config());
    GameClient::set_test_timeout(&mut c, Duration::from_millis(50));
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Timeout)
    ));
    assert_eq!(c.observation().await.grpc_status, None);
}

#[tokio::test]
async fn oversized_response_is_rejected_before_protobuf_decode() {
    let mut reply = Reply::version();
    reply.bytes = vec![0; 8 * 1024 * 1024 + 1];
    let f = fixture(vec![reply]).await;
    let c = client(&f, config());
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Protocol)
    ));
}

#[tokio::test]
async fn global_sends_android_headers_and_needs_an_account_for_player_routes() {
    let mut reply = Reply::version();
    reply.bytes = framed(vec![0x0a, 1, b'm', 0x12, 1, b'r']);
    let f = fixture(vec![reply]).await;
    let mut cfg = config();
    cfg.region = crate::region::Region::En;
    cfg.client_version = "1.0.1".into();
    cfg.endpoint = f.url.clone();
    let c = GameClient::for_test(cfg.game_settings());
    assert!(matches!(
        c.call(sirius_core::rpc::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::AccountUnavailable)
    ));
    assert!(f.received.lock().unwrap().is_empty());
    assert_eq!(
        c.call(VERSION, json!({})).await.unwrap()["resourceVersion"],
        "r"
    );
    let seen = f.received.lock().unwrap();
    assert_eq!(seen[0].1["x-platform"], "android");
    assert_eq!(seen[0].1["x-client-version"], "1.0.1");
    assert!(!seen[0].1.contains_key("x-player-credential"));
}

#[tokio::test]
async fn anonymous_retry_policy_is_bounded_and_preserves_one_deadline() {
    let f = fixture(vec![
        unavailable_reply(),
        unavailable_reply(),
        Reply::version(),
    ])
    .await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 3;
    cfg.upstream.retry_delay_ms = 20;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    {
        let seen = f.received.lock().unwrap();
        assert_eq!(seen.len(), 3);
        let budgets: Vec<u64> = seen
            .iter()
            .map(|r| {
                r.1["grpc-timeout"]
                    .to_str()
                    .unwrap()
                    .strip_suffix('m')
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect();
        assert!(budgets[0] <= 20_000 && budgets[0] > budgets[1] && budgets[1] > budgets[2]);
        assert!(seen
            .iter()
            .all(|r| !r.1.contains_key("x-player-credential")));
        assert_ne!(seen[0].1["x-request-id"], seen[1].1["x-request-id"]);
    }
    let f = fixture(vec![unavailable_reply(), unavailable_reply()]).await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 2;
    cfg.upstream.retry_delay_ms = 1;
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
    let f = fixture(vec![unavailable_reply()]).await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 5;
    cfg.upstream.retry_delay_ms = 1000;
    cfg.upstream.timeout_ms = 100;
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Timeout)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn retry_policy_never_replays_maintenance_or_authenticated_calls() {
    let f = fixture(vec![
        unavailable_reply().header("x-sirius-error-code", "UNDER_MAINTENANCE")
    ])
    .await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 5;
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Maintenance(14))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 1);
    let f = fixture(vec![Reply::version(), unavailable_reply()]).await;
    let mut cfg = account_config();
    cfg.upstream.anonymous_attempts = 5;
    assert!(matches!(
        client(&f, cfg)
            .call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn inflight_limit_queues_calls_inside_their_deadline_and_returns_permits() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut first_reply = Reply::version();
    first_reply.gate = Some(gate.clone());
    // A different key: identical concurrent Version calls would share one execution instead.
    let mut slow = announcements_reply();
    slow.delay = Duration::from_millis(400);
    let f = fixture(vec![first_reply, slow, Reply::version()]).await;
    let mut cfg = config();
    cfg.session_lock = false;
    cfg.upstream.max_inflight = 1;
    cfg.upstream.timeout_ms = 300;
    let c = client(&f, cfg);
    let a = c.clone();
    let first = tokio::spawn(async move { a.call(VERSION, json!({})).await });
    wait_for_requests(&f, 1).await;
    let a = c.clone();
    let second = tokio::spawn(async move {
        a.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.received.lock().unwrap().len(), 1);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    assert!(matches!(second.await.unwrap(), Err(AppError::Timeout)));
    let budget: u64 = f.received.lock().unwrap()[1].1["grpc-timeout"]
        .to_str()
        .unwrap()
        .strip_suffix('m')
        .unwrap()
        .parse()
        .unwrap();
    assert!(budget < 250); // queue time was not reset before sending
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(f.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn identical_anonymous_reads_share_one_rpc_without_response_cache() {
    // Success and failure are both shared; the cache is disabled (the default).
    for failed in [false, true] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut reply = if failed {
            unavailable_reply()
        } else {
            Reply::version()
        };
        reply.gate = Some(gate.clone());
        let f = fixture(vec![reply]).await;
        let cfg = config();
        assert!(matches!(
            cfg.response_cache,
            crate::response_cache::Config::Disabled
        ));
        let c = client(&f, cfg);
        let calls = (0..20)
            .map(|n| {
                let c = c.clone();
                tokio::spawn(async move {
                    if n % 2 == 0 {
                        c.call(VERSION, json!({})).await
                    } else {
                        public_call(&c, crate::peer::Operation::Version {}).await
                    }
                })
            })
            .collect::<Vec<_>>();
        wait_for_requests(&f, 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.add_permits(1);
        for call in calls {
            match call.await.unwrap() {
                Ok(value) if !failed => assert_eq!(value["version"], "master-fixture"),
                Err(AppError::Grpc(14)) if failed => {}
                other => panic!("unexpected outcome {other:?}"),
            }
        }
        assert_eq!(f.received.lock().unwrap().len(), 1);
        let observation = c.observation().await;
        assert_eq!(observation.grpc_status, Some(if failed { 14 } else { 0 }));
    }
}

#[tokio::test]
async fn ranking_coalescing_is_opt_in_and_private_routes_never_coalesce() {
    use crate::client::{MUSIC_RANKING, PROFILE, WHOAMI};
    for coalesce in [false, true] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut replies = vec![Reply::version()];
        for _ in 0..2 {
            let mut reply = ranking_reply(1);
            reply.gate = Some(gate.clone());
            replies.push(reply);
        }
        let f = fixture(replies).await;
        let mut cfg = account_config();
        cfg.session_lock = false;
        cfg.upstream.coalesce_public_reads = coalesce;
        let c = client(&f, cfg);
        c.call(VERSION, json!({})).await.unwrap();
        let calls = (0..2)
            .map(|_| {
                let c = c.clone();
                tokio::spawn(async move { c.call(MUSIC_RANKING, json!({"musicId":"1"})).await })
            })
            .collect::<Vec<_>>();
        wait_for_requests(&f, if coalesce { 2 } else { 3 }).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            f.received.lock().unwrap().len(),
            if coalesce { 2 } else { 3 }
        );
        gate.add_permits(2);
        for call in calls {
            let value = call.await.unwrap().unwrap();
            assert_eq!(value["players"][0]["score"], 1);
            // A shared ranking never carries the account-relative fields.
            assert_eq!(value.get("myRank").is_none(), coalesce);
        }
    }
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut replies = vec![Reply::version()];
    for _ in 0..2 {
        let mut reply = empty_profile_reply();
        reply.gate = Some(gate.clone());
        replies.push(reply);
    }
    for _ in 0..2 {
        let mut reply = whoami_reply("ranking-account");
        reply.gate = Some(gate.clone());
        replies.push(reply);
    }
    let f = fixture(replies).await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    cfg.upstream.coalesce_public_reads = true;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    let mut calls = Vec::new();
    for _ in 0..2 {
        let a = c.clone();
        calls.push(tokio::spawn(async move {
            a.call(PROFILE, json!({"playerProfileId":"1"})).await
        }));
    }
    wait_for_requests(&f, 3).await;
    for _ in 0..2 {
        let a = c.clone();
        calls.push(tokio::spawn(async move {
            a.call_account("default", WHOAMI).await
        }));
    }
    wait_for_requests(&f, 5).await;
    gate.add_permits(4);
    for call in calls {
        call.await.unwrap().unwrap();
    }
    assert_eq!(f.received.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn anonymous_slots_let_a_slow_version_overlap_other_anonymous_reads() {
    use crate::client::ANNOUNCEMENTS;
    for (session_lock, slots, overlaps) in [
        (true, None, true),
        (true, Some(1), false),
        // Without session_lock only max_inflight bounds anonymous calls, as before.
        (false, Some(1), true),
    ] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut version = Reply::version();
        version.gate = Some(gate.clone());
        let f = fixture(vec![version, announcements_reply()]).await;
        let mut cfg = config();
        cfg.session_lock = session_lock;
        cfg.upstream.anonymous_max_inflight = slots;
        let c = client(&f, cfg);
        let a = c.clone();
        let slow = tokio::spawn(async move { a.call(VERSION, json!({})).await });
        wait_for_requests(&f, 1).await;
        let a = c.clone();
        let list =
            tokio::spawn(async move { a.call(ANNOUNCEMENTS, json!({"selectedTab":0})).await });
        if overlaps {
            tokio::time::timeout(Duration::from_secs(2), list)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(!slow.is_finished());
            gate.add_permits(1);
        } else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(f.received.lock().unwrap().len(), 1);
            gate.add_permits(1);
            list.await.unwrap().unwrap();
        }
        slow.await.unwrap().unwrap();
        assert_eq!(f.received.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn flight_key_covers_protocol_generation_and_asserted_protocol() {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.protocol_directory = directory.path().into();
    let c = GameClient::for_test(cfg.game_settings());
    let sha = c.protocol_status().unwrap().sha256;
    let before = c.test_flight_key(VERSION, None);
    assert_eq!(before, c.test_flight_key(VERSION, None));
    assert_ne!(before, c.test_flight_key(VERSION, Some(&sha)));
    assert_ne!(before, c.test_flight_key(ANNOUNCEMENT, None));
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    assert_eq!(c.reload_protocol().await.unwrap().generation, 2);
    assert_ne!(before, c.test_flight_key(VERSION, None));
}

#[tokio::test]
async fn configured_response_limit_is_enforced_on_valid_wire_data() {
    let mut payload = message(
        "app.masterdata.VersionResponse",
        json!({"version":"fixture"}),
    );
    // An unknown length-delimited field is legal Protobuf; independent of decoder support.
    payload.extend_from_slice(&[0x12, 0x80, 0x10]);
    payload.extend(vec![b'x'; 2048]);
    for (limit, success) in [(1024, false), (4096, true)] {
        let mut reply = Reply::version();
        reply.bytes = framed(payload.clone());
        let f = fixture(vec![reply]).await;
        let mut cfg = config();
        cfg.upstream.max_response_bytes = limit;
        let result = client(&f, cfg).call(VERSION, json!({})).await;
        if success {
            assert_eq!(result.unwrap()["version"], "fixture");
        } else {
            assert!(matches!(result, Err(AppError::Protocol)));
        }
    }
}
