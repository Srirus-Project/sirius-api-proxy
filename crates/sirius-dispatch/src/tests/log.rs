//! What the worker logs: fixed codes and the hash of an address, never the address, a credential or
//! an answer.

use super::{settings, snapshot};
use crate::{fixtures::NoSnapshots, worker::Worker};
use axum::{http::StatusCode, routing::get, Router};
use sirius_testkit::{capture::Capture, http::peer_http_server, updater::Updater};
use tracing::{instrument::WithSubscriber, Dispatch};

/// A subscriber that writes into `logs`.
fn subscriber(logs: &Capture) -> Dispatch {
    let subscriber = tracing_subscriber::fmt().with_ansi(false).without_time();
    subscriber.with_writer(logs.clone()).finish().into()
}

/// The log of a worker with these destinations.
fn log(origins: &[&str]) -> String {
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(&directory.path().join("outbox"), origins);
    let logs = Capture::default();
    let subscriber = subscriber(&logs);
    // Without a second dispatcher a parallel test without a subscriber could switch the callsite off.
    let _second = Dispatch::new(tracing_subscriber::registry());
    tracing::dispatcher::with_default(&subscriber, || {
        Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    });
    logs.text()
}

#[test]
fn a_repaired_updater_origin_is_accepted_with_one_warning() {
    use sha2::{Digest, Sha256};
    assert_eq!(
        log(&["https://updater.example", "https://other.example/"]),
        ""
    );
    let log = log(&["https://updater.example", " https://other.example\\"]);
    let warnings: Vec<_> = log.lines().collect();
    assert_eq!(warnings.len(), 1, "{log}");
    assert!(warnings[0].contains("asset_dispatch_origin_spelling"));
    // The target is named like everywhere: by the hash of the repaired address.
    let digest = format!("{:x}", Sha256::digest("https://other.example/"));
    assert!(warnings[0].contains(&digest[..12]), "{log}");
    assert!(!log.contains(".example") && !log.contains("updater-token"));
}

/// Alerts select these events by `error_code`, `stage` and `target`.
#[tokio::test]
async fn every_refused_or_failed_request_is_logged_with_its_stage_and_code() {
    use sha2::{Digest, Sha256};
    let logs = Capture::default();
    let _second = Dispatch::new(tracing_subscriber::registry());
    let updater = Updater::answering([429, 500, 401, 202]).router();
    let unavailable = get(|| async { StatusCode::SERVICE_UNAVAILABLE });
    let app = Router::new().route("/api/v1/jobs/{id}", unavailable);
    let (origin, server) = peer_http_server(app.fallback_service(updater)).await;
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(&directory.path().join("outbox"), &[&origin]);
    let mut worker = Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    async {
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
    }
    .with_subscriber(subscriber(&logs))
    .await;
    server.abort();
    let digest = format!("{:x}", Sha256::digest(format!("{origin}/")));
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
    let log = logs.text();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines.len(), expected.len(), "{log}");
    for (line, expected) in lines.iter().zip(expected) {
        assert!(line.starts_with(" WARN sirius_dispatch::worker"), "{line}");
        assert!(line.ends_with(&expected), "{line}\n{expected}");
    }
    assert!(!log.contains("must-not-leak") && !log.contains("updater-token"));
}
