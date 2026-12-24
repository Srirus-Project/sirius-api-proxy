//! What the worker logs: fixed codes and the hash of an address, never the address, a credential or
//! an answer.

use super::{outcome, settings, snapshot};
use crate::{
    failure::FailureCode, fixtures::NoSnapshots, outbox::Outbox, source::SnapshotSource,
    worker::Worker,
};
use axum::{http::StatusCode, routing::get, Router};
use sirius_core::{digest::digest, error::AppError, future::BoxFuture};
use sirius_internal::snapshot::ResourceSnapshot;
use sirius_testkit::{capture::lines, http::peer_http_server, updater::Updater};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::{watch, Notify};

/// The log of a worker with these destinations.
async fn log(origins: &[&str]) -> Vec<String> {
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(&directory.path().join("outbox"), origins);
    lines(async {
        Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    })
    .await
}

#[tokio::test]
async fn a_repaired_updater_origin_is_accepted_with_one_warning() {
    let plain = log(&["https://updater.example", "https://other.example/"]).await;
    assert_eq!(plain, [""; 0]);
    let warnings = log(&["https://updater.example", " https://other.example\\"]).await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = &warnings[0];
    assert!(warning.contains("asset_dispatch_origin_spelling"));
    // The target is named like everywhere: by the hash of the repaired address.
    let digest = digest(b"https://other.example/");
    assert!(warning.contains(&digest[..12]), "{warning}");
    assert!(!warning.contains(".example") && !warning.contains("updater-token"));
}

/// Alerts select these events by `error_code`, `stage` and `target`.
#[tokio::test]
async fn every_refused_or_failed_request_is_logged_with_its_stage_and_code() {
    let updater = Updater::answering([429, 500, 401, 202]).router();
    let unavailable = get(|| async { StatusCode::SERVICE_UNAVAILABLE });
    let app = Router::new().route("/api/v1/jobs/{id}", unavailable);
    let (origin, server) = peer_http_server(app.fallback_service(updater)).await;
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(&directory.path().join("outbox"), &[&origin]);
    let mut worker = Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    let lines = lines(async {
        worker.observe(&snapshot("r1")).unwrap();
        // Busy, then an answer that decides nothing, then given up.
        for _ in 0..3 {
            worker.reconcile().await.unwrap();
        }
        worker.observe(&snapshot("r2")).unwrap();
        worker.reconcile().await.unwrap();
        // Accepted, then not readable.
        worker.observe(&snapshot("r3")).unwrap();
        for _ in 0..2 {
            worker.reconcile().await.unwrap();
        }
    })
    .await;
    server.abort();
    let digest = digest(format!("{origin}/").as_bytes());
    let common = format!(r#"region="jp" profile="full" target="{}""#, &digest[..12]);
    let (busy, failed, given_up) = (
        "submit: Asset updater is busy; the job will be submitted again",
        "Asset job request failed; persisted state retained",
        "Asset dispatch requires operator reconciliation",
    );
    let expected = [
        format!(r#"::{busy} {common} stage="submit" status=429 error_code="asset_dispatch_busy""#),
        format!(
            r#": {failed} {common} stage="submit" status=500 error_code="asset_dispatch_transport""#
        ),
        format!(r#": {given_up} {common} error_code="submission_ambiguous""#),
        format!(r#": {given_up} {common} status=401 error_code="submission_unauthorized""#),
        format!(
            r#": {failed} {common} stage="poll" status=503 error_code="asset_dispatch_transport""#
        ),
    ];
    assert_eq!(lines.len(), expected.len(), "{lines:?}");
    for (line, expected) in lines.iter().zip(expected) {
        assert!(line.starts_with("WARN sirius_dispatch::worker"), "{line}");
        assert!(line.ends_with(&expected), "{line}\n{expected}");
        assert!(!line.contains("must-not-leak") && !line.contains("updater-token"));
    }
}

/// Only a return to resources that no job has delivered calls an operator.
#[tokio::test]
async fn outdated_deliveries_are_logged_apart_from_failures() {
    let updater = Updater::answering([202, 429]);
    let (origin, server) = peer_http_server(updater.router()).await;
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(&directory.path().join("outbox"), &[&origin]);
    let mut worker = Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    let mut lines = lines(async {
        worker.observe(&snapshot("r1")).unwrap();
        worker.reconcile().await.unwrap();
        // The job of r1 was still in the queue when the game got r2.
        updater.complete(outcome("r2"));
        worker.observe(&snapshot("r2")).unwrap();
        worker.reconcile().await.unwrap();
        worker.observe(&snapshot("r3")).unwrap();
        for _ in 0..2 {
            worker.observe(&snapshot("r1")).unwrap();
        }
    })
    .await;
    server.abort();
    let digest = digest(format!("{origin}/").as_bytes());
    let common = format!(r#"region="jp" profile="full" target="{}""#, &digest[..12]);
    let superseded = "Asset job delivered newer resources than the ones it was submitted for";
    let replaced = format!(
        r#": Outdated asset job dropped before an updater accepted it {common} event="asset_dispatch_replaced""#
    );
    let expected = [
        ("WARN", r#"error_code="asset_dispatch_busy""#.to_owned()),
        (
            "INFO",
            format!(r#": {superseded} {common} error_code="superseded""#),
        ),
        // The game gets r3, and then it returns to r1.
        ("INFO", replaced.clone()),
        ("INFO", replaced),
        (
            "WARN",
            format!(
                r#": Asset dispatch requires operator reconciliation {common} error_code="superseded""#
            ),
        ),
    ];
    assert_eq!(lines.len(), expected.len(), "{lines:?}");
    // Which of the two entries comes first in a pass depends on their keys.
    if lines[0].starts_with("INFO") {
        lines.swap(0, 1);
    }
    for (line, (level, end)) in lines.iter().zip(expected) {
        assert!(line.starts_with(level), "{line}");
        assert!(line.contains(" sirius_dispatch::worker::"), "{line}");
        assert!(line.ends_with(&end), "{line}\n{end}");
    }
}

/// Answers in this order. Then the game says nothing any more.
struct Script(
    Mutex<VecDeque<Result<ResourceSnapshot, AppError>>>,
    Arc<Notify>,
);
impl SnapshotSource for Script {
    fn refresh(&self) -> BoxFuture<'_, Result<ResourceSnapshot, AppError>> {
        let answer = self.0.lock().unwrap().pop_front();
        Box::pin(async {
            match answer {
                Some(answer) => answer,
                None => {
                    self.1.notify_one();
                    std::future::pending().await
                }
            }
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_maintenance_is_logged_once_at_its_begin_and_once_at_its_end() {
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(directory.path(), &["https://updater.example"]);
    // Known already, so that no cycle has anything to send.
    let known = settings.policy.targets[0].identity(&snapshot("r1"));
    let mut store = Outbox::open(directory.path(), 100).unwrap();
    let known = store.observe(known.unwrap()).unwrap();
    store.fail(&known, FailureCode::JobFailed).unwrap();
    drop(store);
    let end = Arc::new(Notify::new());
    let answers = [
        Ok(snapshot("r1")),
        Err(AppError::Maintenance(2)),
        Err(AppError::Maintenance(0)),
        // This does not tell whether the maintenance is over.
        Err(AppError::Timeout),
        Err(AppError::Maintenance(14)),
        Ok(snapshot("r1")),
        Ok(snapshot("r1")),
    ];
    let source = Script(Mutex::new(answers.into()), end.clone());
    let worker = Worker::new(settings, Box::new(source)).unwrap();
    let (stop, stopped) = watch::channel(false);
    let stopping = async {
        end.notified().await;
        stop.send(true).unwrap();
    };
    let (lines, ()) = tokio::join!(lines(worker.run(stopped)), stopping);
    let expected = [
        ("INFO", r#"region="jp" event="asset_observation_paused""#),
        ("WARN", r#"error_code="asset_observation_failed""#),
        ("INFO", r#"region="jp" event="asset_observation_resumed""#),
    ];
    assert_eq!(lines.len(), expected.len(), "{lines:?}");
    for (line, (level, end)) in lines.iter().zip(expected) {
        assert!(line.starts_with(level) && line.ends_with(end), "{line}");
    }
}
