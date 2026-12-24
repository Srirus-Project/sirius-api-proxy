//! Which errors let a query go on to the next node.

use super::{peer, routed};
use crate::{fixtures::FakeExecutor, Config};
use serde_json::json;
use sirius_core::error::AppError;
use sirius_internal::peer::Operation;
use sirius_testkit::peer::routing_mock;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

/// Every error that a node can answer with. The second column says whether it counts against the
/// node, the third whether it proves that the game got no query.
fn errors() -> [(AppError, bool, bool); 21] {
    [
        (AppError::PeerAccountUnavailable, true, true),
        (AppError::PeerIdentityMismatch, true, true),
        (AppError::UnsupportedRegionOperation, true, true),
        (AppError::AccountUnavailable, true, false),
        (AppError::Timeout, true, false),
        (AppError::Transport, true, false),
        (AppError::Proxy, true, false),
        (AppError::Protocol, true, false),
        (AppError::NodeUnavailable, false, false),
        (AppError::ProtocolDefinition, false, false),
        (AppError::Config("synthetic"), false, false),
        (AppError::InvalidRequest, false, false),
        (AppError::Unauthorized, false, false),
        (AppError::Forbidden, false, false),
        (AppError::AuthUnavailable, false, false),
        (AppError::NotFound, false, false),
        (AppError::UpstreamUnavailable, false, false),
        (AppError::Grpc(14), false, false),
        (AppError::Maintenance(2), false, false),
        (AppError::SnapshotUnavailable, false, false),
        (AppError::MasterUnavailable, false, false),
    ]
}

#[tokio::test]
async fn an_account_read_only_goes_on_when_the_node_did_not_execute_it() {
    let seen = Arc::new(AtomicUsize::new(0));
    let (url, server) = routing_mock("remote", Arc::new(AtomicUsize::new(0)), seen.clone()).await;
    for (error, fault, not_executed) in errors() {
        let local = Arc::new(FakeExecutor::new(Err(error.clone())));
        for (operation, goes_on) in [
            (Operation::Version {}, fault),
            (Operation::Profile { profile_id: 1 }, fault && not_executed),
        ] {
            let queries = routed(
                &local,
                Config {
                    targets: vec![peer("remote", url.clone(), 10)],
                    ..Default::default()
                },
            );
            seen.store(0, Ordering::Relaxed);
            match queries.call(operation).await {
                Ok(answer) => assert!(goes_on && answer["node"] == "remote", "{error}"),
                Err(answer) => assert!(!goes_on && answer.code() == error.code(), "{error}"),
            }
            assert_eq!(
                seen.load(Ordering::Relaxed),
                usize::from(goes_on),
                "{error}"
            );
            let nodes = queries.status();
            assert_eq!(nodes["targets"][0]["name"], "local");
            assert_eq!(nodes["targets"][0]["failures"], u32::from(fault), "{error}");
        }
        assert_eq!(local.ran().len(), 2);
    }
    server.abort();
}

#[tokio::test]
async fn an_unreachable_peer_passes_every_read_on() {
    let local = Arc::new(FakeExecutor::new(Ok(json!({"node": "local"}))));
    let queries = routed(
        &local,
        Config {
            local_priority: Some(10),
            targets: vec![peer("remote", "http://127.0.0.1:1".into(), 0)],
            ..Default::default()
        },
    );
    for (n, operation) in [
        Operation::Version {},
        Operation::Profile { profile_id: 1 },
        Operation::MusicRanking { music_id: 1 },
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(queries.call(operation).await.unwrap()["node"], "local");
        let nodes = queries.status();
        assert_eq!(nodes["targets"][0]["name"], "remote");
        assert_eq!(nodes["targets"][0]["failures"], n + 1);
    }
}

/// The caller learns why the last node failed, and nothing about the ones before.
#[tokio::test]
async fn the_last_failure_is_the_answer_when_no_node_completes_the_query() {
    let mode = Arc::new(AtomicUsize::new(1));
    let (url, server) = routing_mock("remote", mode, Arc::new(AtomicUsize::new(0))).await;
    let local = Arc::new(FakeExecutor::new(Err(AppError::Protocol)));
    for (local_priority, code) in [(0, "upstream_transport"), (20, "upstream_protocol")] {
        let queries = routed(
            &local,
            Config {
                local_priority: Some(local_priority),
                targets: vec![peer("remote", url.clone(), 10)],
                failure_threshold: 1,
                ..Default::default()
            },
        );
        let answer = queries.query(Operation::Version {}).await;
        assert_eq!(answer.result.unwrap_err().code(), code);
        // The fake local node reports maintenance, the peer does not.
        assert_eq!(answer.observation.maintenance, local_priority == 20);
        // Both cool down now, so nobody is asked.
        let answer = queries.query(Operation::Version {}).await;
        assert!(matches!(answer.result, Err(AppError::NodeUnavailable)));
        assert!(!answer.observation.maintenance);
    }
    assert_eq!(local.ran().len(), 2);
    server.abort();
}

/// The peer needs longer than the whole query may take.
#[tokio::test]
async fn a_node_that_uses_up_the_time_leaves_the_next_one_alone() {
    let late = Arc::new(AtomicUsize::new(4));
    let (url, server) = routing_mock("remote", late, Arc::new(AtomicUsize::new(0))).await;
    let local = Arc::new(FakeExecutor::new(Ok(json!({}))));
    let queries = routed(
        &local,
        Config {
            local_priority: Some(10),
            targets: vec![peer("remote", url, 0)],
            timeout_ms: 100,
            ..Default::default()
        },
    );
    assert!(matches!(
        queries.call(Operation::Version {}).await,
        Err(AppError::Timeout)
    ));
    assert!(local.ran().is_empty());
    let nodes = queries.status();
    assert_eq!(nodes["targets"][0]["failures"], 1);
    assert_eq!(nodes["targets"][1]["failures"], 0);
    server.abort();
}
