//! What the metrics tell about the nodes.

use super::{peer, routed};
use crate::{fixtures::FakeExecutor, metrics::REQUEST_DURATION, Config};
use serde_json::json;
use sirius_core::error::AppError;
use sirius_internal::peer::Operation;
use sirius_testkit::{metrics::Metrics, peer::routing_mock};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

/// The remote node fails twice, cools down and works again. This node answers in the meantime.
#[tokio::test]
async fn the_metrics_tell_who_answered_who_failed_and_who_cools_down() {
    let metrics = Metrics::collect();
    let mode = Arc::new(AtomicUsize::new(1));
    let (url, server) = routing_mock("remote", mode.clone(), Arc::default()).await;
    let local = Arc::new(FakeExecutor::new(Ok(json!({}))));
    let queries = routed(
        &local,
        Config {
            local_priority: Some(10),
            targets: vec![peer("remote", url.clone(), 0)],
            failure_threshold: 2,
            cooldown_ms: 500,
            ..Default::default()
        },
    );
    let state = || {
        queries.record_metrics();
        metrics.samples("sirius_node_state")
    };
    // What has not happened yet is there with 0, and nobody was asked.
    assert_eq!(
        metrics.samples("sirius_"),
        [
            r#"sirius_node_failovers_total{region="jp",node="local"} 0"#,
            r#"sirius_node_failovers_total{region="jp",node="remote"} 0"#,
            r#"sirius_node_transitions_total{region="jp",node="local",transition="cooldown_started"} 0"#,
            r#"sirius_node_transitions_total{region="jp",node="local",transition="probe_failed"} 0"#,
            r#"sirius_node_transitions_total{region="jp",node="local",transition="recovered"} 0"#,
            r#"sirius_node_transitions_total{region="jp",node="remote",transition="cooldown_started"} 0"#,
            r#"sirius_node_transitions_total{region="jp",node="remote",transition="probe_failed"} 0"#,
            r#"sirius_node_transitions_total{region="jp",node="remote",transition="recovered"} 0"#,
        ]
    );
    let in_state = |remote: u8| {
        [
            r#"sirius_node_state{region="jp",node="local"} 0"#.to_owned(),
            format!(r#"sirius_node_state{{region="jp",node="remote"}} {remote}"#),
        ]
    };
    assert_eq!(state(), in_state(0));
    for _ in 0..3 {
        queries.call(Operation::Version {}).await.unwrap();
    }
    assert_eq!(state(), in_state(1));
    tokio::time::sleep(Duration::from_millis(550)).await;
    // Nothing has happened since, and still this scrape shows that the cooldown is over.
    assert_eq!(state(), in_state(2));
    mode.store(0, Ordering::Relaxed);
    queries.call(Operation::Version {}).await.unwrap();
    assert_eq!(state(), in_state(0));
    assert_eq!(
        metrics.samples("sirius_node_requests_total"),
        [
            r#"sirius_node_requests_total{region="jp",node="local",result="ok"} 3"#,
            r#"sirius_node_requests_total{region="jp",node="remote",result="ok"} 1"#,
            r#"sirius_node_requests_total{region="jp",node="remote",result="upstream_transport"} 2"#,
        ]
    );
    assert_eq!(
        metrics.samples("sirius_node_request_duration_seconds"),
        [
            r#"sirius_node_request_duration_seconds_count{region="jp",node="local"} 3"#,
            r#"sirius_node_request_duration_seconds_count{region="jp",node="remote"} 3"#,
        ]
    );
    let happened = metrics.samples("sirius_node_");
    let happened = happened.iter().filter(|line| {
        (line.contains("failovers") || line.contains("transitions")) && !line.ends_with(" 0")
    });
    assert_eq!(
        happened.collect::<Vec<_>>(),
        [
            r#"sirius_node_failovers_total{region="jp",node="remote"} 2"#,
            r#"sirius_node_transitions_total{region="jp",node="remote",transition="cooldown_started"} 1"#,
            r#"sirius_node_transitions_total{region="jp",node="remote",transition="recovered"} 1"#,
        ]
    );
    assert_eq!(metrics.histograms(), [REQUEST_DURATION.0]);
    let text = metrics.samples("").concat();
    assert!(!text.contains(&url) && !text.contains("node-secret"));
    server.abort();
}

#[tokio::test]
async fn a_query_that_no_other_node_takes_is_no_failover() {
    let metrics = Metrics::collect();
    let local = Arc::new(FakeExecutor::new(Err(AppError::Transport)));
    let queries = routed(
        &local,
        Config {
            local_priority: Some(10),
            targets: vec![peer("remote", "http://127.0.0.1:1".into(), 20)],
            failure_threshold: 1,
            ..Default::default()
        },
    );
    // An account read may have reached the game, so it stays here. This node cools down then, and the
    // next query begins and ends at the other one.
    let profile = Operation::Profile { profile_id: 1 };
    assert!(queries.call(profile).await.is_err());
    for _ in 0..2 {
        assert!(queries.call(Operation::Version {}).await.is_err());
    }
    assert_eq!(
        metrics.samples("sirius_node_requests_total"),
        [
            r#"sirius_node_requests_total{region="jp",node="local",result="upstream_transport"} 1"#,
            r#"sirius_node_requests_total{region="jp",node="remote",result="upstream_transport"} 1"#,
        ]
    );
    assert_eq!(
        metrics.samples("sirius_node_failovers_total"),
        [
            r#"sirius_node_failovers_total{region="jp",node="local"} 0"#,
            r#"sirius_node_failovers_total{region="jp",node="remote"} 0"#,
        ]
    );
}
