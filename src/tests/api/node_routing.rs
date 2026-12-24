//! Routing between services that answer through their real routes.

use crate::{
    api,
    client::VERSION,
    error::AppError,
    tests::support::{
        account_config, api_region, body, client, config, empty_profile_reply, fixture,
        idle_region, peer_http_server, peer_request, peer_send, protocol_failure_reply,
        routing_mock, routing_target, wait_for_requests, Reply,
    },
};
use hyper::Request;
use serde_json::json;
use sirius_internal::{executor::LocalExecutor, peer::Operation};
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn open_path_answers_peers_unavailable_before_dispatch_and_routing_fails_over() {
    assert!(matches!(
        crate::peer::Failure::from(AppError::UpstreamUnavailable),
        crate::peer::Failure::UnavailableBeforeDispatch {}
    ));
    let f = fixture(vec![protocol_failure_reply(), protocol_failure_reply()]).await;
    let c = client(&f, config());
    for _ in 0..2 {
        assert!(c.call(VERSION, json!({})).await.is_err());
    }
    let sha = c.protocol_status().unwrap().sha256;
    assert!(matches!(
        c.clone().run(&Operation::Version {}, Some(sha)).await,
        Err(AppError::PeerAccountUnavailable)
    ));
    let app = crate::peer::router(c.clone(), "/internal/v1/peer", "peer".into());
    let request = peer_request(c.identity().unwrap(), json!({"type":"version"}));
    let reply = body(peer_send(app, "peer", request).await).await;
    assert_eq!(
        reply["outcome"],
        json!({"status":"failure","kind":{"type":"unavailable_before_dispatch"}})
    );
    assert_eq!(f.received.lock().unwrap().len(), 2);

    // A router whose local path is open fails an authenticated read over to the remote.
    let upstream = fixture(vec![Reply::version(), empty_profile_reply()]).await;
    let remote = client(&upstream, account_config());
    let (url, server) = peer_http_server(crate::peer::router(
        remote,
        "/internal/v1/peer",
        "node-secret".into(),
    ))
    .await;
    let local = fixture(vec![protocol_failure_reply(), protocol_failure_reply()]).await;
    let mut cfg = account_config();
    cfg.node_routing = Some(crate::node_routing::Config {
        targets: vec![routing_target("remote", url, 10)],
        ..Default::default()
    });
    let region = api_region(&local, cfg);
    let front = region.client();
    for _ in 0..2 {
        assert!(front.call(VERSION, json!({})).await.is_err());
    }
    assert!(region
        .queries()
        .call(crate::peer::Operation::Profile { profile_id: 1 })
        .await
        .is_ok());
    assert_eq!(local.received.lock().unwrap().len(), 2);
    assert_eq!(upstream.received.lock().unwrap().len(), 2);
    assert_eq!(
        front.account_status().unwrap()["accounts"][0]["consecutive_failures"],
        0
    );
    server.abort();
}

#[tokio::test]
async fn node_routing_public_system_uses_remote_observation_without_contaminating_local_state() {
    let upstream = fixture(vec![Reply::version()]).await;
    let remote = client(&upstream, config());
    let (url, server) = peer_http_server(crate::peer::router(
        remote,
        "/internal/v1/peer",
        "node-secret".into(),
    ))
    .await;
    let local = fixture(vec![]).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![routing_target("remote", url, 10)],
        ..Default::default()
    });
    let region = api_region(&local, cfg);
    let front = region.client().clone();
    let app = api::router(region, "api".into(), "internal".into());
    let result = app
        .oneshot(
            Request::get("/api/v1/system")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(result.status(), 200);
    let value = body(result).await;
    assert_eq!(value["status"], "available");
    assert_eq!(value["observation"]["master_version"], "master-fixture");
    assert!(front.observation().await.master_version.is_none());
    assert!(front.snapshot().await.is_err());
    assert!(local.received.lock().unwrap().is_empty());
    assert_eq!(upstream.received.lock().unwrap().len(), 1);
    server.abort();
}

#[tokio::test]
async fn node_routing_local_account_rejection_fails_over_before_game_dispatch() {
    let upstream = fixture(vec![Reply::version(), empty_profile_reply()]).await;
    let remote = client(&upstream, account_config());
    let (url, server) = peer_http_server(crate::peer::router(
        remote,
        "/internal/v1/peer",
        "node-secret".into(),
    ))
    .await;
    let local = fixture(vec![]).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        targets: vec![routing_target("remote", url, 10)],
        ..Default::default()
    });
    let front = api_region(&local, cfg);
    assert!(front
        .queries()
        .call(crate::peer::Operation::Profile { profile_id: 1 })
        .await
        .is_ok());
    assert!(local.received.lock().unwrap().is_empty());
    assert_eq!(upstream.received.lock().unwrap().len(), 2);
    server.abort();
}

#[tokio::test]
async fn node_routing_real_executor_token_or_path_mismatch_fails_over_to_local() {
    // 401: another credential; 404: the executor serves regional paths only.
    for (prefix, token) in [
        ("/internal/v1/peer", "other-node-secret"),
        ("/internal/v1/jp/peer", "node-secret"),
    ] {
        let upstream = fixture(vec![]).await;
        let remote = client(&upstream, account_config());
        let (url, server) =
            peer_http_server(crate::peer::router(remote, prefix, token.into())).await;
        let local = fixture(vec![Reply::version(), empty_profile_reply()]).await;
        let mut cfg = account_config();
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: Some(10),
            targets: vec![routing_target("remote", url, 0)],
            ..Default::default()
        });
        let front = api_region(&local, cfg);
        assert!(front
            .queries()
            .call(crate::peer::Operation::Profile { profile_id: 1 })
            .await
            .is_ok());
        assert!(upstream.received.lock().unwrap().is_empty());
        assert_eq!(local.received.lock().unwrap().len(), 2);
        assert_eq!(front.queries().status()["targets"][0]["failures"], 1);
        server.abort();
    }
}

#[tokio::test]
async fn node_routing_local_priority_tie_and_incoming_peer_never_forward() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let seen = Arc::new(AtomicUsize::new(0));
    let (url, server) = routing_mock("remote", Arc::new(AtomicUsize::new(0)), seen.clone()).await;
    let local = fixture(vec![Reply::version(), Reply::version()]).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        targets: vec![routing_target("remote", url, 0)],
        ..Default::default()
    });
    let front = api_region(&local, cfg.clone());
    assert_eq!(
        front
            .queries()
            .call(crate::peer::Operation::Version {})
            .await
            .unwrap()["version"],
        "master-fixture"
    );
    cfg.node_routing.as_mut().unwrap().targets[0].priority = -1;
    let front = api_region(&local, cfg);
    assert_eq!(
        front
            .queries()
            .call(crate::peer::Operation::Version {})
            .await
            .unwrap()["node"],
        "remote"
    );
    let front = front.client();
    let app = crate::peer::router(front.clone(), "/internal/v1/peer", "peer".into());
    let request = peer_request(front.identity().unwrap(), json!({"type":"version"}));
    assert_eq!(peer_send(app, "peer", request).await.status(), 200);
    assert_eq!(seen.load(Ordering::Relaxed), 1);
    assert_eq!(local.received.lock().unwrap().len(), 2);
    server.abort();
}

#[tokio::test]
async fn node_routing_public_ranking_strips_remote_account_fields() {
    use std::sync::atomic::AtomicUsize;
    let (url, server) = routing_mock(
        "remote",
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![routing_target("remote", url, 0)],
        ..Default::default()
    });
    let app = api::router(idle_region(&cfg), "api".into(), "internal".into());
    let response = app
        .oneshot(
            Request::get("/api/v1/songs/1/rankings")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let data = body(response).await;
    assert_eq!(data["node"], "remote");
    assert!(data.get("myRank").is_none());
    assert!(data.get("myScore").is_none());
    server.abort();
}

/// A call that waits for the account's session lock until its routed deadline never reached the
/// upstream.
#[tokio::test]
async fn a_routed_deadline_behind_a_busy_account_is_no_path_fault() {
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
        a.call(sirius_core::rpc::PROFILE, json!({"playerProfileId":"1"}))
            .await
    });
    wait_for_requests(&f, 2).await;
    assert!(matches!(
        region
            .queries()
            .call(sirius_internal::peer::Operation::Profile { profile_id: 2 })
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
