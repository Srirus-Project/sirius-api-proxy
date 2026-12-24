//! A router whose only node is the local one, on a clock that the test moves.

use super::routed;
use crate::{fixtures::FakeExecutor, Config, QueryService};
use serde_json::{json, Value};
use sirius_core::error::AppError;
use sirius_internal::peer::Operation;
use std::{sync::Arc, time::Duration};
use tokio::time::{advance, Instant};

const COOLDOWN: Duration = Duration::from_secs(30);

fn node(answer: Result<Value, AppError>) -> Arc<FakeExecutor> {
    Arc::new(FakeExecutor::new(answer))
}
fn alone(
    node: &Arc<FakeExecutor>,
    failure_threshold: u32,
    max_inflight: usize,
) -> Arc<QueryService> {
    routed(
        node,
        Config {
            failure_threshold,
            max_inflight,
            timeout_ms: 5_000,
            cooldown_ms: COOLDOWN.as_millis() as u64,
            ..Default::default()
        },
    )
}
/// Announcements of different tabs are different queries, so none of them joins another one.
fn tab(tab: i32) -> Operation {
    Operation::Announcements { tab }
}
/// What `GET /nodes` says about the node.
fn health(queries: &QueryService) -> Value {
    let status = &queries.status()["targets"][0];
    json!([
        status["failures"],
        status["probing"],
        status["cooldown_remaining_ms"]
    ])
}

#[tokio::test(start_paused = true)]
async fn a_failing_node_is_not_asked_during_its_cooldown() {
    let node = node(Err(AppError::Transport));
    let queries = alone(&node, 2, 64);
    for failures in 1..=2 {
        assert!(matches!(
            queries.call(tab(0)).await,
            Err(AppError::Transport)
        ));
        assert_eq!(health(&queries)[0], failures);
    }
    assert_eq!(health(&queries), json!([2, false, 30_000]));
    advance(COOLDOWN - Duration::from_millis(1)).await;
    assert!(matches!(
        queries.call(tab(0)).await,
        Err(AppError::NodeUnavailable)
    ));
    assert_eq!(node.ran().len(), 2);

    // The next call is the probe. Its failure starts the whole cooldown again.
    advance(Duration::from_millis(1)).await;
    assert!(matches!(
        queries.call(tab(0)).await,
        Err(AppError::Transport)
    ));
    assert_eq!(health(&queries), json!([3, false, 30_000]));
    advance(COOLDOWN).await;
    // An answer of the game is a sign of a healthy node, even if it is an error.
    node.set_answer(Err(AppError::Grpc(14)));
    assert!(matches!(
        queries.call(tab(0)).await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(health(&queries), json!([0, false, 0]));
    assert_eq!(node.ran().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn one_probe_at_a_time_decides_about_a_node() {
    let node = node(Err(AppError::Transport));
    let queries = alone(&node, 1, 64);
    assert!(queries.call(tab(0)).await.is_err());
    advance(COOLDOWN).await;
    node.set_answer(Ok(json!({})));
    node.set_delay(Duration::from_secs(1));
    let start = || {
        let queries = queries.clone();
        tokio::spawn(async move { queries.call(tab(0)).await })
    };
    // A probe whose caller goes away decides nothing and leaves its place to the next call.
    for cancelled in [true, false] {
        let probe = start();
        while !health(&queries)[1].as_bool().unwrap() {
            tokio::task::yield_now().await;
        }
        let ran = node.ran().len();
        for other in 1..=2 {
            assert!(matches!(
                queries.call(tab(other)).await,
                Err(AppError::NodeUnavailable)
            ));
        }
        assert_eq!(node.ran().len(), ran);
        if cancelled {
            probe.abort();
            assert!(probe.await.unwrap_err().is_cancelled());
            assert_eq!(health(&queries), json!([1, false, 0]));
        } else {
            assert!(probe.await.unwrap().is_ok());
            assert_eq!(health(&queries), json!([0, false, 0]));
        }
    }
    assert!(queries.call(tab(1)).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn the_deadline_covers_the_wait_for_admission_and_the_execution() {
    let node = node(Ok(json!({})));
    let queries = alone(&node, 1, 1);
    node.set_delay(Duration::from_secs(4));
    let started = Instant::now();
    let (first, second) = tokio::join!(queries.call(tab(0)), queries.call(tab(1)));
    assert!(first.is_ok());
    // Admitted after 4 s, so one second was left for it.
    assert!(matches!(second, Err(AppError::Timeout)));
    assert_eq!(started.elapsed().as_secs(), 5);
    assert_eq!(node.ran().len(), 2);
    assert_eq!(health(&queries), json!([1, false, 30_000]));
}

#[tokio::test(start_paused = true)]
async fn a_query_that_is_never_admitted_blames_no_node() {
    let node = node(Ok(json!({})));
    let queries = alone(&node, 2, 1);
    node.set_delay(Duration::from_secs(60));
    let results = tokio::join!(queries.call(tab(0)), queries.call(tab(1)));
    assert!(matches!(
        results,
        (Err(AppError::Timeout), Err(AppError::Timeout))
    ));
    // Only the first one reached the node.
    assert_eq!(node.ran().len(), 1);
    assert_eq!(health(&queries), json!([1, false, 0]));
}
