//! What a scrape shows about the worker and its ledger.

use super::{outcome, settings, snapshot, with_failed_delivery, Script};
use crate::{failure::FailureCode, fixtures::NoSnapshots, worker::Worker};
use axum::{http::StatusCode, routing::get, Router};
use sirius_core::error::AppError;
use sirius_testkit::{http::peer_http_server, metrics::Metrics, updater::Updater};
use std::time::Duration;
use tokio::{sync::watch, time::sleep};

/// The counters that are not zero, without their common prefix and the region.
fn counted(metrics: &Metrics) -> Vec<String> {
    let samples = metrics.samples("sirius_asset_dispatch_");
    let counters = samples.iter().filter(|line| line.contains("_total{"));
    let counters = counters.filter(|line| !line.ends_with(" 0"));
    counters
        .map(|line| {
            let short = line.replace("sirius_asset_dispatch_", "");
            short.replace(r#"region="jp","#, "")
        })
        .collect()
}
/// The ledger by state: pending, sending, submitted, completed and failed.
fn ledger(metrics: &Metrics) -> [f64; 5] {
    ["pending", "sending", "submitted", "completed", "failed"].map(|state| {
        metrics.value(&format!(
            r#"sirius_asset_dispatch_entries{{region="jp",state="{state}"}}"#
        ))
    })
}
fn failed_with(metrics: &Metrics, code: &str) -> f64 {
    metrics.value(&format!(
        r#"sirius_asset_dispatch_failed_entries{{region="jp",code="{code}"}}"#
    ))
}

#[tokio::test(start_paused = true)]
async fn every_result_of_a_cycle_moves_only_its_own_metrics() {
    let metrics = Metrics::collect();
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(directory.path(), &["https://updater.example"]);
    with_failed_delivery(&settings, "r1");
    let (source, _) = Script::answering([
        Ok(snapshot("r1")),
        Err(AppError::Maintenance(14)),
        Err(AppError::Timeout),
        Ok(snapshot("r1")),
    ]);
    let worker = Worker::new(settings, Box::new(source)).unwrap();
    let last_success = r#"sirius_asset_dispatch_last_success_timestamp_seconds{region="jp"}"#;
    // Before the first cycle the ledger is there, and no counter is missing.
    assert_eq!(ledger(&metrics), [0.0, 0.0, 0.0, 0.0, 1.0]);
    assert_eq!(failed_with(&metrics, "job_failed"), 1.0);
    let codes = metrics.samples("sirius_asset_dispatch_failed_entries{");
    assert_eq!(codes.len(), FailureCode::ALL.len() + 1);
    assert_eq!(
        metrics.samples("sirius_asset_dispatch_runs_total{").len(),
        3
    );
    assert_eq!(counted(&metrics), [""; 0]);
    assert!(metrics.samples(last_success).is_empty());

    let (stop, stopping) = watch::channel(false);
    let task = tokio::spawn(worker.run(stopping));
    // The cycles begin every ten seconds.
    sleep(Duration::from_secs(5)).await;
    assert_eq!(counted(&metrics), [r#"runs_total{result="completed"} 1"#]);
    let succeeded = metrics.value(last_success);
    let now = chrono::Utc::now().timestamp() as f64;
    assert!((now - 60.0..now + 1.0).contains(&succeeded));

    sleep(Duration::from_secs(10)).await;
    let mut expected = vec![
        r#"runs_total{result="completed"} 1"#,
        r#"runs_total{result="maintenance"} 1"#,
    ];
    assert_eq!(counted(&metrics), expected);

    sleep(Duration::from_secs(10)).await;
    expected.insert(0, r#"failures_total{step="observe",code="unavailable"} 1"#);
    expected.insert(2, r#"runs_total{result="failed"} 1"#);
    assert_eq!(counted(&metrics), expected);
    assert_eq!(metrics.value(last_success), succeeded);

    sleep(Duration::from_secs(10)).await;
    expected[1] = r#"runs_total{result="completed"} 2"#;
    assert_eq!(counted(&metrics), expected);
    let cycles = r#"sirius_asset_dispatch_run_duration_seconds_count{region="jp"}"#;
    assert_eq!(metrics.value(cycles), 4.0);
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn the_ledger_is_shown_by_state_and_reason() {
    let metrics = Metrics::collect();
    let updater = Updater::answering([429, 500, 202]);
    let (origin, server) = peer_http_server(updater.router()).await;
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(&directory.path().join("outbox"), &[&origin]);
    let mut worker = Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    worker.observe(&snapshot("r1")).unwrap();
    // A busy updater is asked again. That is no failure.
    worker.reconcile().await.unwrap();
    assert_eq!(ledger(&metrics), [1.0, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(counted(&metrics), [""; 0]);
    worker.reconcile().await.unwrap();
    assert_eq!(ledger(&metrics), [0.0, 1.0, 0.0, 0.0, 0.0]);
    let submit = r#"failures_total{step="submit",code="asset_dispatch_transport"} 1"#;
    assert_eq!(counted(&metrics), [submit]);
    worker.reconcile().await.unwrap();
    assert_eq!(failed_with(&metrics, "submission_ambiguous"), 1.0);
    worker.observe(&snapshot("r2")).unwrap();
    worker.reconcile().await.unwrap();
    assert_eq!(ledger(&metrics), [0.0, 0.0, 1.0, 0.0, 1.0]);
    updater.complete(outcome("r2"));
    worker.reconcile().await.unwrap();
    server.abort();
    assert_eq!(ledger(&metrics), [0.0, 0.0, 0.0, 1.0, 1.0]);
    assert_eq!(counted(&metrics), [submit]);
    let written = metrics.samples("").join("\n");
    assert!(!written.contains(&origin) && !written.contains("updater-token"));
}

/// The game was asked, but the state of the job is not known.
#[tokio::test]
async fn a_job_that_cannot_be_read_makes_a_failed_cycle() {
    let metrics = Metrics::collect();
    let unavailable = get(|| async { StatusCode::SERVICE_UNAVAILABLE });
    let app = Router::new().route("/api/v1/jobs/{id}", unavailable);
    let app = app.fallback_service(Updater::default().router());
    let (origin, server) = peer_http_server(app).await;
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(&directory.path().join("outbox"), &[&origin]);
    let (source, _) = Script::answering([Ok(snapshot("r1"))]);
    let mut worker = Worker::new(settings, Box::new(source)).unwrap();
    worker.observe(&snapshot("r1")).unwrap();
    worker.reconcile().await.unwrap();
    assert_eq!(ledger(&metrics), [0.0, 0.0, 1.0, 0.0, 0.0]);
    let control = worker.control();
    let (stop, stopping) = watch::channel(false);
    let task = tokio::spawn(worker.run(stopping));
    while control.status().status != "idle" {
        sleep(Duration::from_millis(5)).await;
    }
    stop.send(true).unwrap();
    task.await.unwrap();
    server.abort();
    let expected = [
        r#"failures_total{step="poll",code="asset_dispatch_transport"} 1"#,
        r#"runs_total{result="failed"} 1"#,
    ];
    assert_eq!(counted(&metrics), expected);
    assert!(metrics
        .samples("sirius_asset_dispatch_last_success")
        .is_empty());
}
