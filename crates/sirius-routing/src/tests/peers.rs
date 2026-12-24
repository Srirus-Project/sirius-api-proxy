//! Failover, deadlines and admission against mocked peers.

use super::{peer, peers, routed};
use crate::{fixtures::FakeExecutor, Config};
use serde_json::json;
use sirius_core::error::AppError;
use sirius_internal::peer::{client::PRE_DISPATCH_STATUSES, Operation};
use sirius_testkit::{http::peer_http_server, peer::routing_mock};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

#[tokio::test]
async fn node_routing_not_found_is_terminal_without_failover_or_cooldown() {
    let first_seen = Arc::new(AtomicUsize::new(0));
    let second_seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", Arc::new(AtomicUsize::new(5)), first_seen.clone()).await;
    let (second, b) =
        routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
    let front = peers(Config {
        local_priority: None,
        targets: vec![peer("second", second, 20), peer("first", first, 10)],
        failure_threshold: 1,
        cooldown_ms: 60000,
        ..Default::default()
    });
    for n in 1..=2 {
        assert!(matches!(
            front.call(Operation::Profile { profile_id: 1 }).await,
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
    let mode = Arc::new(AtomicUsize::new(1));
    let first_seen = Arc::new(AtomicUsize::new(0));
    let second_seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", mode.clone(), first_seen.clone()).await;
    let (second, b) =
        routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
    let front = peers(Config {
        local_priority: None,
        targets: vec![peer("second", second, 20), peer("first", first, 10)],
        failure_threshold: 1,
        cooldown_ms: 100,
        ..Default::default()
    });
    for _ in 0..2 {
        assert_eq!(
            front.call(Operation::Version {}).await.unwrap()["node"],
            "second"
        );
    }
    assert_eq!(first_seen.load(Ordering::Relaxed), 1);
    tokio::time::sleep(Duration::from_millis(120)).await;
    mode.store(4, Ordering::Relaxed);
    let copy = front.clone();
    let probe = tokio::spawn(async move { copy.call(Operation::Version {}).await.unwrap() });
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
                .call(Operation::Announcements { tab: 0 })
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
        front.call(Operation::Version {}).await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(second_seen.load(Ordering::Relaxed), previous);
    assert_eq!(front.status()["targets"][0]["failures"], 0);
    a.abort();
    b.abort();
}

#[tokio::test]
async fn node_routing_does_not_replay_ambiguous_authenticated_query_but_can_skip_incompatible_peer()
{
    let mode = Arc::new(AtomicUsize::new(1));
    let first_seen = Arc::new(AtomicUsize::new(0));
    let second_seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", mode.clone(), first_seen).await;
    let (second, b) =
        routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
    let front = peers(Config {
        local_priority: None,
        targets: vec![peer("first", first, 0), peer("second", second, 10)],
        ..Default::default()
    });
    assert!(matches!(
        front.call(Operation::Profile { profile_id: 1 }).await,
        Err(AppError::Transport)
    ));
    assert_eq!(second_seen.load(Ordering::Relaxed), 0);
    mode.store(3, Ordering::Relaxed);
    assert_eq!(
        front
            .call(Operation::Profile { profile_id: 1 })
            .await
            .unwrap()["node"],
        "second"
    );
    a.abort();
    b.abort();
}

/// A peer that answers `status` with a body that must never be read or forwarded.
async fn status_mock(status: u16, seen: Arc<AtomicUsize>) -> (String, tokio::task::JoinHandle<()>) {
    peer_http_server(axum::Router::new().route(
        "/internal/v1/peer/query",
        axum::routing::post(move || {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, Ordering::Relaxed);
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
    for &status in PRE_DISPATCH_STATUSES {
        let first_seen = Arc::new(AtomicUsize::new(0));
        let (first, a) = status_mock(status, first_seen.clone()).await;
        let (second, b) = routing_mock(
            "second",
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        let front = peers(Config {
            local_priority: None,
            targets: vec![peer("first", first, 0), peer("second", second, 10)],
            failure_threshold: 1,
            cooldown_ms: 60000,
            ..Default::default()
        });
        let result = front
            .call(Operation::Profile { profile_id: 1 })
            .await
            .unwrap();
        assert_eq!(result["node"], "second", "{status}");
        assert_eq!(first_seen.load(Ordering::Relaxed), 1);
        let nodes = front.status();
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
    for status in [307, 403, 408, 409, 429, 500, 502, 503, 504] {
        let second_seen = Arc::new(AtomicUsize::new(0));
        let (first, a) = status_mock(status, Arc::new(AtomicUsize::new(0))).await;
        let (second, b) =
            routing_mock("second", Arc::new(AtomicUsize::new(0)), second_seen.clone()).await;
        let front = peers(Config {
            local_priority: None,
            targets: vec![peer("first", first, 0), peer("second", second, 10)],
            ..Default::default()
        });
        assert!(
            matches!(
                front.call(Operation::Profile { profile_id: 1 }).await,
                Err(AppError::Transport)
            ),
            "{status}"
        );
        assert_eq!(second_seen.load(Ordering::Relaxed), 0);
        // Anonymous reads already fail over on any target fault.
        assert_eq!(
            front.call(Operation::Version {}).await.unwrap()["node"],
            "second"
        );
        a.abort();
        b.abort();
    }
}

#[tokio::test]
async fn node_routing_total_deadline_stops_before_next_target_and_recovers_admission() {
    let mode = Arc::new(AtomicUsize::new(4));
    let seen = Arc::new(AtomicUsize::new(0));
    let (first, a) = routing_mock("first", mode.clone(), Arc::new(AtomicUsize::new(0))).await;
    let (second, b) = routing_mock("second", Arc::new(AtomicUsize::new(0)), seen.clone()).await;
    let front = peers(Config {
        local_priority: None,
        targets: vec![peer("first", first, 0), peer("second", second, 10)],
        timeout_ms: 100,
        max_inflight: 1,
        ..Default::default()
    });
    assert!(matches!(
        front.call(Operation::Version {}).await,
        Err(AppError::Timeout)
    ));
    assert_eq!(seen.load(Ordering::Relaxed), 0);
    mode.store(0, Ordering::Relaxed);
    assert_eq!(
        front.call(Operation::Version {}).await.unwrap()["node"],
        "first"
    );
    a.abort();
    b.abort();
}

#[tokio::test]
async fn node_routing_cancelled_request_releases_bounded_admission() {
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
        let front = peers(Config {
            local_priority: None,
            max_inflight: 1,
            targets: vec![peer("remote", url, 0)],
            ..Default::default()
        });
        let copy = front.clone();
        let first = tokio::spawn(async move { copy.call(Operation::Version {}).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while seen.load(Ordering::Relaxed) < 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let copy = front.clone();
        let second = tokio::spawn(async move { copy.call(second_operation()).await });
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
    for ranking in [false, true] {
        let seen = Arc::new(AtomicUsize::new(0));
        let (url, server) =
            routing_mock("remote", Arc::new(AtomicUsize::new(4)), seen.clone()).await;
        // One admission permit and a short deadline: joined callers must not queue for it.
        let local = FakeExecutor::new(Err(AppError::NodeUnavailable));
        let local = Arc::new(local.coalescing_rankings(ranking));
        let front = routed(
            &local,
            Config {
                local_priority: None,
                max_inflight: 1,
                timeout_ms: 1000,
                targets: vec![peer("remote", url, 0)],
                ..Default::default()
            },
        );
        let calls = (0..10)
            .map(|_| {
                let front = front.clone();
                tokio::spawn(async move {
                    front
                        .call(if ranking {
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
