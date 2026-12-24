//! What the worker makes of a job that the updater has accepted.

use super::{settings, snapshot};
use crate::{
    control::DispatchStatus,
    fixtures::{identity, NoSnapshots},
    outbox::{Outbox, State},
    worker::Worker,
};
use axum::{http::StatusCode, response::IntoResponse, Json, Router};
use serde_json::{json, Value};
use sirius_core::digest::digest;
use sirius_testkit::{http::peer_http_server, updater::Updater};

const JOB: &str = "00000000-0000-4000-8000-000000000002";

/// One pass over a submitted delivery whose job reads like this, with `{key}` for the digest of the
/// key. Answers the state afterwards.
async fn poll(status: u16, body: impl FnOnce(&str) -> Value) -> (State, DispatchStatus) {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let settings = settings(directory.path(), &[&origin]);
    let identity = settings.policy.targets[0].identity(&snapshot("r1"));
    let mut store = Outbox::open(directory.path(), 100).unwrap();
    let key = store.observe(identity.unwrap()).unwrap();
    store.begin_send(&key).unwrap();
    store.acknowledge(&key, JOB).unwrap();
    drop(store);
    let answer = (
        StatusCode::from_u16(status).unwrap(),
        Json(body(&digest(key.as_bytes()))),
    );
    let app = Router::new().fallback(move || async move { answer.into_response() });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut worker = Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    worker.reconcile().await.unwrap();
    server.abort();
    let status = worker.control().status();
    drop(worker);
    let store = Outbox::open(directory.path(), 100).unwrap();
    (store.entries()[&key].state.clone(), status)
}
fn job(status: &str, key: &str) -> Value {
    json!({
        "id": JOB,
        "request": {"region": "jp", "profile": "full", "operation": "update"},
        "status": status,
        "idempotency_sha256": key,
    })
}
/// The outcome that completes the delivery.
fn outcome() -> Value {
    json!({
        "verification": {
            "region": "jp", "environment": "release", "platform": "iOS", "resource_version": "r1",
            "platform_hash": "hash1", "catalog_sha256": "b".repeat(64), "catalog_verified": true,
            "full_catalog": true,
        },
        "export": {"full_export": true, "retained": true, "files": 1, "bytes": 10},
        "publication_id": null,
    })
}
fn completed(key: &str, outcome: Value) -> Value {
    let mut job = job("completed", key);
    job["outcome"] = outcome;
    job
}

#[tokio::test]
async fn an_accepted_job_ends_with_the_code_of_its_answer() {
    let code = |state: State| match state {
        State::Failed { job_id, code } => {
            assert_eq!(job_id.as_deref(), Some(JOB));
            code
        }
        other => panic!("{other:?}"),
    };
    for (status, answer, expected) in [
        (200, job("failed", "{key}"), "job_failed"),
        (200, job("cancelled", "{key}"), "job_cancelled"),
        (200, job("completed", "{key}"), "outcome_mismatch"),
        (200, job("queued", &"0".repeat(64)), "job_identity_mismatch"),
        (200, json!({"id": JOB}), "invalid_job_response"),
        (404, json!({}), "job_pruned"),
    ] {
        let text = answer.to_string();
        let answer = |key: &str| serde_json::from_str(&text.replace("{key}", key)).unwrap();
        let (state, _) = poll(status, answer).await;
        assert_eq!(code(state), expected);
    }
    // The outcome must confirm the identity and everything that the target requires.
    for (field, value) in [
        ("/verification/resource_version", json!("r2")),
        ("/verification/platform_hash", json!("hash2")),
        ("/verification/platform", json!("Android")),
        ("/verification/environment", json!("review")),
        ("/verification/full_catalog", json!(false)),
        ("/export/full_export", json!(false)),
        ("/export/retained", json!(false)),
        ("/export", json!(null)),
    ] {
        let mut outcome = outcome();
        *outcome.pointer_mut(field).unwrap() = value;
        let (state, _) = poll(200, |key| completed(key, outcome)).await;
        assert_eq!(code(state), "outcome_mismatch", "{field}");
    }
}

#[tokio::test]
async fn an_accepted_job_completes_or_waits_for_the_next_pass() {
    let (state, status) = poll(200, |key| completed(key, outcome())).await;
    let done = State::Completed {
        job_id: JOB.into(),
        catalog_sha256: "b".repeat(64),
        publication_id: None,
    };
    assert_eq!(state, done);
    assert_eq!(status.last_reconcile.unwrap().transport_errors, 0);
    let waiting = State::Submitted { job_id: JOB.into() };
    for (code, job_status, errors) in [
        (200, "queued", 0),
        (200, "running", 0),
        (200, "cancelling", 0),
        (401, "running", 1),
        (409, "running", 1),
        (429, "running", 1),
        (503, "running", 1),
    ] {
        let (state, status) = poll(code, |key| job(job_status, key)).await;
        assert_eq!(state, waiting, "{code} {job_status}");
        let pass = status.last_reconcile.unwrap();
        assert_eq!((pass.batch, pass.transport_errors), (1, errors), "{code}");
    }
}

/// The ledger holds IDs in one form only. Another form ends the delivery, not the worker.
#[tokio::test]
async fn an_id_in_another_form_makes_the_answer_invalid() {
    let publication = "00000000-0000-4000-8000-0000000000aa";
    for (id, expected) in [
        (publication.to_owned(), None),
        (publication.to_uppercase(), Some("invalid_job_response")),
        (publication.replace('-', ""), Some("invalid_job_response")),
    ] {
        let mut outcome = outcome();
        outcome["publication_id"] = id.as_str().into();
        let (state, _) = poll(200, |key| completed(key, outcome)).await;
        let code = match &state {
            State::Failed { code, .. } => Some(code.as_str()),
            _ => None,
        };
        assert_eq!(code, expected, "{id}");
    }
}

/// Nothing is sent for a target that the configuration no longer has, whatever the state is.
#[tokio::test]
async fn a_delivery_without_its_target_is_given_up() {
    let directory = tempfile::tempdir().unwrap();
    let updater = Updater::default();
    let (origin, server) = peer_http_server(updater.router()).await;
    let settings = settings(directory.path(), &[&origin]);
    let mut store = Outbox::open(directory.path(), 100).unwrap();
    // One entry is for another origin, the other for another profile of this one.
    store.observe(identity("r1")).unwrap();
    let mut other = settings.policy.targets[0]
        .identity(&snapshot("r1"))
        .unwrap();
    other.request.profile = "subset".into();
    let other = store.observe(other).unwrap();
    store.begin_send(&other).unwrap();
    drop(store);
    let mut worker = Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    worker.reconcile().await.unwrap();
    server.abort();
    assert!(updater.received().is_empty());
    let status = worker.control().status();
    assert_eq!(status.entries.failed, 2);
    let codes: Vec<_> = status.failed_by_code.into_iter().collect();
    assert_eq!(codes, [("target_removed", 2)]);
}
