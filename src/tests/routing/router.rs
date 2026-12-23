//! Failover, deadlines and admission against mocked peers.

use crate::{
    client::GameClient,
    error::AppError,
    tests::support::{config, peer_http_server, routing_mock, routing_target},
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn node_routing_not_found_is_terminal_without_failover_or_cooldown() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let first_seen = Arc::new(AtomicUsize::new(0));
    let second_seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", Arc::new(AtomicUsize::new(5)), first_seen.clone()).await;
    let (second, b) =
        routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![
            routing_target("second", second, 20),
            routing_target("first", first, 10),
        ],
        failure_threshold: 1,
        cooldown_ms: 60000,
        ..Default::default()
    });
    let front = GameClient::new(cfg).unwrap();
    for n in 1..=2 {
        assert!(matches!(
            front
                .public_call(crate::peer::Operation::Profile { profile_id: 1 })
                .await,
            Err(AppError::NotFound)
        ));
        // A missing player is an answer, not a node fault: no failover, no cooldown.
        assert_eq!(first_seen.load(Ordering::Relaxed), n);
        assert_eq!(second_seen.load(Ordering::Relaxed), 0);
    }
    a.abort();
    b.abort();
}

#[tokio::test]
async fn node_routing_priorities_cooldown_single_probe_and_terminal_game_errors() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(1));
    let first_seen = Arc::new(AtomicUsize::new(0));
    let second_seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", mode.clone(), first_seen.clone()).await;
    let (second, b) =
        routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![
            routing_target("second", second, 20),
            routing_target("first", first, 10),
        ],
        failure_threshold: 1,
        cooldown_ms: 100,
        ..Default::default()
    });
    let front = GameClient::new(cfg).unwrap();
    for _ in 0..2 {
        assert_eq!(
            front
                .public_call(crate::peer::Operation::Version {})
                .await
                .unwrap()["node"],
            "second"
        );
    }
    assert_eq!(first_seen.load(Ordering::Relaxed), 1);
    tokio::time::sleep(Duration::from_millis(120)).await;
    mode.store(4, Ordering::Relaxed);
    let copy = front.clone();
    let probe = tokio::spawn(async move {
        copy.public_call(crate::peer::Operation::Version {})
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while first_seen.load(Ordering::Relaxed) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // Another key: identical Version calls would join the probe's execution instead.
    for _ in 0..5 {
        assert_eq!(
            front
                .public_call(crate::peer::Operation::Announcements { tab: 0 })
                .await
                .unwrap()["node"],
            "second"
        );
    }
    assert_eq!(first_seen.load(Ordering::Relaxed), 2);
    assert_eq!(probe.await.unwrap()["node"], "first");
    let previous = second_seen.load(Ordering::Relaxed);
    mode.store(2, Ordering::Relaxed);
    assert!(matches!(
        front.public_call(crate::peer::Operation::Version {}).await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(second_seen.load(Ordering::Relaxed), previous);
    assert_eq!(front.node_status()["targets"][0]["failures"], 0);
    a.abort();
    b.abort();
}

#[tokio::test]
async fn node_routing_does_not_replay_ambiguous_authenticated_query_but_can_skip_incompatible_peer()
{
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(1));
    let first_seen = Arc::new(AtomicUsize::new(0));
    let second_seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", mode.clone(), first_seen).await;
    let (second, b) =
        routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![
            routing_target("first", first, 0),
            routing_target("second", second, 10),
        ],
        ..Default::default()
    });
    let front = GameClient::new(cfg).unwrap();
    assert!(matches!(
        front
            .public_call(crate::peer::Operation::Profile { profile_id: 1 })
            .await,
        Err(AppError::Transport)
    ));
    assert_eq!(second_seen.load(Ordering::Relaxed), 0);
    mode.store(3, Ordering::Relaxed);
    assert_eq!(
        front
            .public_call(crate::peer::Operation::Profile { profile_id: 1 })
            .await
            .unwrap()["node"],
        "second"
    );
    a.abort();
    b.abort();
}

/// A peer that answers `status` with a body that must never be read or forwarded.
async fn status_mock(
    status: u16,
    seen: Arc<std::sync::atomic::AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    peer_http_server(axum::Router::new().route(
        "/internal/v1/peer/query",
        axum::routing::post(move || {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    axum::Json(json!({"secret":"never-forward"})),
                )
            }
        }),
    ))
    .await
}

#[tokio::test]
async fn node_routing_authenticated_read_fails_over_after_pre_dispatch_peer_status() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for &status in crate::peer_transport::PRE_DISPATCH_STATUSES {
        let first_seen = Arc::new(AtomicUsize::new(0));
        let (first, a) = status_mock(status, first_seen.clone()).await;
        let (second, b) = routing_mock(
            "second",
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        let mut cfg = config();
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: None,
            targets: vec![
                routing_target("first", first, 0),
                routing_target("second", second, 10),
            ],
            failure_threshold: 1,
            cooldown_ms: 60000,
            ..Default::default()
        });
        let front = GameClient::new(cfg).unwrap();
        let result = front
            .public_call(crate::peer::Operation::Profile { profile_id: 1 })
            .await
            .unwrap();
        assert_eq!(result["node"], "second", "{status}");
        assert_eq!(first_seen.load(Ordering::Relaxed), 1);
        let nodes = front.node_status();
        assert!(!result.to_string().contains("never-forward"));
        assert!(!nodes.to_string().contains("never-forward"));
        // Still a target fault: the node counts it and cools down.
        assert_eq!(nodes["targets"][0]["name"], "first");
        assert_eq!(nodes["targets"][0]["failures"], 1);
        assert!(
            nodes["targets"][0]["cooldown_remaining_ms"]
                .as_u64()
                .unwrap()
                > 0
        );
        a.abort();
        b.abort();
    }
}

#[tokio::test]
async fn node_routing_ambiguous_peer_statuses_stay_terminal_for_authenticated_reads() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for status in [307, 403, 408, 409, 429, 500, 502, 503, 504] {
        let second_seen = Arc::new(AtomicUsize::new(0));
        let (first, a) = status_mock(status, Arc::new(AtomicUsize::new(0))).await;
        let (second, b) =
            routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
        let mut cfg = config();
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: None,
            targets: vec![
                routing_target("first", first, 0),
                routing_target("second", second, 10),
            ],
            ..Default::default()
        });
        let front = GameClient::new(cfg).unwrap();
        assert!(
            matches!(
                front
                    .public_call(crate::peer::Operation::Profile { profile_id: 1 })
                    .await,
                Err(AppError::Transport)
            ),
            "{status}"
        );
        assert_eq!(second_seen.load(Ordering::Relaxed), 0);
        // Anonymous reads already fail over on any target fault.
        assert_eq!(
            front
                .public_call(crate::peer::Operation::Version {})
                .await
                .unwrap()["node"],
            "second"
        );
        a.abort();
        b.abort();
    }
}

#[tokio::test]
async fn node_routing_total_deadline_stops_before_next_target_and_recovers_admission() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mode = Arc::new(AtomicUsize::new(4));
    let seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", mode.clone(), Arc::new(AtomicUsize::new(0))).await;
    let (second, b) = routing_mock("second", Arc::new(AtomicUsize::new(0)), seen.clone()).await;
    let mut cfg = config();
    cfg.node_routing = Some(crate::node_routing::Config {
        local_priority: None,
        targets: vec![
            routing_target("first", first, 0),
            routing_target("second", second, 10),
        ],
        timeout_ms: 100,
        max_inflight: 1,
        ..Default::default()
    });
    let front = GameClient::new(cfg).unwrap();
    assert!(matches!(
        front.public_call(crate::peer::Operation::Version {}).await,
        Err(AppError::Timeout)
    ));
    assert_eq!(seen.load(Ordering::Relaxed), 0);
    mode.store(0, Ordering::Relaxed);
    assert_eq!(
        front
            .public_call(crate::peer::Operation::Version {})
            .await
            .unwrap()["node"],
        "first"
    );
    a.abort();
    b.abort();
}

#[tokio::test]
async fn node_routing_cancelled_request_releases_bounded_admission() {
    use crate::peer::Operation;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Announcements waits for the single admission permit; an identical Version joins the
    // first execution and takes it over when that caller goes away.
    let operations: [fn() -> Operation; 2] = [
        || Operation::Announcements { tab: 0 },
        || Operation::Version {},
    ];
    for second_operation in operations {
        let mode = Arc::new(AtomicUsize::new(4));
        let seen = Arc::new(AtomicUsize::new(0));
        let (url, server) = routing_mock("remote", mode.clone(), seen.clone()).await;
        let mut cfg = config();
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: None,
            max_inflight: 1,
            targets: vec![routing_target("remote", url, 0)],
            ..Default::default()
        });
        let front = GameClient::new(cfg).unwrap();
        let copy = front.clone();
        let first = tokio::spawn(async move { copy.public_call(Operation::Version {}).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while seen.load(Ordering::Relaxed) < 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let copy = front.clone();
        let second = tokio::spawn(async move { copy.public_call(second_operation()).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        mode.store(0, Ordering::Relaxed);
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), second)
                .await
                .unwrap()
                .unwrap()
                .unwrap()["node"],
            "remote"
        );
        assert_eq!(seen.load(Ordering::Relaxed), 2);
        server.abort();
    }
}

#[tokio::test]
async fn node_routing_coalesces_identical_public_reads_into_one_post() {
    use crate::peer::Operation;
    use std::sync::atomic::{AtomicUsize, Ordering};
    for ranking in [false, true] {
        let seen = Arc::new(AtomicUsize::new(0));
        let (url, server) =
            routing_mock("remote", Arc::new(AtomicUsize::new(4)), seen.clone()).await;
        let mut cfg = config();
        cfg.upstream.coalesce_public_reads = ranking;
        // One admission permit and a short deadline: joined callers must not queue for it.
        cfg.node_routing = Some(crate::node_routing::Config {
            local_priority: None,
            max_inflight: 1,
            timeout_ms: 1000,
            targets: vec![routing_target("remote", url, 0)],
            ..Default::default()
        });
        let front = GameClient::new(cfg).unwrap();
        let calls = (0..10)
            .map(|_| {
                let front = front.clone();
                tokio::spawn(async move {
                    front
                        .public_call(if ranking {
                            Operation::MusicRanking { music_id: 1 }
                        } else {
                            Operation::Version {}
                        })
                        .await
                })
            })
            .collect::<Vec<_>>();
        for call in calls {
            let value = call.await.unwrap().unwrap();
            assert_eq!(value["node"], "remote");
            assert_eq!(value.get("myRank").is_none(), ranking);
            assert_eq!(value.get("myScore").is_none(), ranking);
        }
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        server.abort();
    }
}
