//! What becomes of a delivery when the game has other resources.

use super::{outcome, settings, snapshot};
use crate::{
    control::DispatchStatus,
    failure::FailureCode,
    fixtures::{identity, NoSnapshots},
    jobs::Operation,
    outbox::{Entry, Error, Identity, Outbox, State},
    worker::Worker,
};
use axum::{http::StatusCode, routing::get, Json, Router};
use serde_json::{json, Value};
use sirius_core::{digest::digest, region::Region};
use sirius_testkit::{http::peer_http_server, updater::Updater};
use std::path::Path;

const JOB: &str = "00000000-0000-4000-8000-000000000002";

fn file(directory: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(directory.join("outbox.json")).unwrap()).unwrap()
}
/// An identity that differs from the one of `v1` in this way.
fn other(change: impl FnOnce(&mut Identity)) -> Identity {
    let mut identity = identity("v1");
    change(&mut identity);
    identity
}
/// The code with which this delivery ended.
fn code(state: &State) -> &str {
    match state {
        State::Failed { code, .. } => code,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_new_identity_replaces_what_waits_for_the_same_delivery() {
    for newer in [
        identity("v2"),
        other(|i| i.platform_hash = "another".into()),
        other(|i| {
            i.resource_version = "v2".into();
            i.profile_revision = "2".into();
        }),
        // The updater reads its profile when a job runs, so the job of the old revision is a double.
        other(|i| i.profile_revision = "2".into()),
        other(|i| i.require_publication = true),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Outbox::open(directory.path(), 10).unwrap();
        let old = store.observe(identity("v1")).unwrap();
        assert_eq!(store.record(newer.clone()).unwrap(), [old]);
        let entry = Entry {
            identity: newer.clone(),
            state: State::Pending,
        };
        assert_eq!(store.entries().values().collect::<Vec<_>>(), [&entry]);
        // Seeing it again changes nothing.
        assert!(store.record(newer).unwrap().is_empty());
        assert_eq!(store.entries().len(), 1);
    }
}

#[test]
fn only_the_same_delivery_is_replaced_and_only_while_no_updater_has_it() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 20).unwrap();
    let sending = store.observe(identity("sending")).unwrap();
    store.begin_send(&sending).unwrap();
    let submitted = store.observe(identity("submitted")).unwrap();
    store.begin_send(&submitted).unwrap();
    store.acknowledge(&submitted, JOB).unwrap();
    let completed = store.observe(identity("completed")).unwrap();
    store.begin_send(&completed).unwrap();
    store.acknowledge(&completed, JOB).unwrap();
    store
        .complete(&completed, JOB, &"b".repeat(64), None)
        .unwrap();
    let failed = store.observe(identity("failed")).unwrap();
    store.fail(&failed, FailureCode::JobFailed).unwrap();
    for elsewhere in [
        other(|i| i.destination_sha256 = "c".repeat(64)),
        other(|i| i.request.region = Region::En),
        other(|i| i.request.profile = "subset".into()),
        other(|i| i.request.operation = Operation::Verify),
        other(|i| i.environment = "review".into()),
        other(|i| i.platform = "Android".into()),
    ] {
        store.observe(elsewhere).unwrap();
    }
    let before = store.entries().clone();
    assert_eq!(before.len(), 10);
    // The updater refused this one as busy, so it has not accepted it either.
    let busy = store.observe(identity("busy")).unwrap();
    store.begin_send(&busy).unwrap();
    store.refused(&busy).unwrap();

    assert_eq!(store.record(identity("v2")).unwrap(), [busy]);
    let mut after = store.entries().clone();
    assert!(after.remove(&identity("v2").key().unwrap()).is_some());
    assert_eq!(after, before);
}

/// The game goes back to a version that was delivered already. The later one still waits, and is
/// recorded again when the game has it again.
#[test]
fn a_return_to_a_delivered_version_replaces_the_later_one_that_waits() {
    for archived in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Outbox::open(directory.path(), 10).unwrap();
        let delivered = store.observe(identity("v1")).unwrap();
        store.begin_send(&delivered).unwrap();
        store.acknowledge(&delivered, JOB).unwrap();
        store
            .complete(&delivered, JOB, &"b".repeat(64), None)
            .unwrap();
        if archived {
            store.archive_completed(&delivered, JOB).unwrap();
        }
        let before = store.entries().clone();
        let later = store.observe(identity("v2")).unwrap();
        let replaced = store.record(identity("v1")).unwrap();
        assert_eq!(replaced.as_slice(), std::slice::from_ref(&later));
        assert_eq!(*store.entries(), before);
        assert!(store.record(identity("v2")).unwrap().is_empty());
        assert_eq!(store.entries()[&later].state, State::Pending);
    }
}

/// 1.3.7 let every version wait, so the current one can already be in its ledger beside others.
#[test]
fn what_waits_in_a_ledger_of_1_3_7_is_replaced_by_the_known_identity() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    let old = store.observe(identity("v1")).unwrap();
    let mut ledger = file(directory.path());
    let new = store.observe(identity("v2")).unwrap();
    ledger["entries"][&new] = file(directory.path())["entries"][&new].clone();
    drop(store);
    std::fs::write(directory.path().join("outbox.json"), ledger.to_string()).unwrap();
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    assert_eq!(store.entries().len(), 2);
    assert_eq!(store.record(identity("v2")).unwrap(), [old]);
    assert_eq!(store.entries().keys().collect::<Vec<_>>(), [&new]);
    assert_eq!(
        file(directory.path())["entries"].as_object().unwrap().len(),
        1
    );
}

/// The ledger refuses to open with a cursor that points nowhere.
#[test]
fn a_ledger_opens_after_the_entry_of_its_cursor_was_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    let old = store.observe(identity("v1")).unwrap();
    assert_eq!(store.next_batch(16).unwrap()[0].0, old);
    assert_eq!(file(directory.path())["reconciliation_cursor"], old);
    let new = store.observe(identity("v2")).unwrap();
    let ledger = file(directory.path());
    assert_eq!(ledger["reconciliation_cursor"], Value::Null);
    assert_eq!(ledger["entries"].as_object().unwrap().len(), 1);
    drop(store);
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    assert_eq!(store.next_batch(16).unwrap()[0].0, new);

    // A cursor at an entry that stays is kept.
    store.begin_send(&new).unwrap();
    let waiting = store.observe(identity("v3")).unwrap();
    assert_eq!(store.record(identity("v4")).unwrap(), [waiting]);
    assert_eq!(file(directory.path())["reconciliation_cursor"], new);
    drop(store);
    Outbox::open(directory.path(), 10).unwrap();
}

#[test]
fn capacity_is_checked_without_what_is_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 1).unwrap();
    store.observe(identity("v1")).unwrap();
    let key = store.observe(identity("v2")).unwrap();
    assert_eq!(store.entries().keys().collect::<Vec<_>>(), [&key]);
    // Nothing leaves the ledger for an identity that finds no place.
    let elsewhere = other(|i| i.destination_sha256 = "c".repeat(64));
    assert!(matches!(store.record(elsewhere), Err(Error::Full)));
    store.begin_send(&key).unwrap();
    let refused = store.record(identity("v3"));
    assert!(matches!(refused, Err(Error::Full)));
    assert_eq!(store.entries().keys().collect::<Vec<_>>(), [&key]);
}

/// One write, so no interruption can leave the target without a delivery.
#[test]
fn the_old_entry_stays_when_the_new_one_cannot_be_written() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    let old = store.observe(identity("v1")).unwrap();
    let path = directory.path().join("outbox.json");
    let before = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let failed = store.record(identity("v2"));
    assert!(matches!(failed, Err(Error::Storage)));
    assert_eq!(store.entries().keys().collect::<Vec<_>>(), [&old]);
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, before).unwrap();
    assert_eq!(store.record(identity("v2")).unwrap(), [old]);
}

/// Nine refusals count for the version that was dropped, not for its return. A replaced version
/// goes out again under the same key.
#[tokio::test]
async fn a_replaced_version_is_dispatched_again_when_the_game_returns_to_it() {
    let updater = Updater::answering([[429; 9].as_slice(), &[503, 202]].concat());
    let (origin, server) = peer_http_server(updater.router()).await;
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(directory.path(), &[&origin]);
    let old = settings.policy.targets[0].identity(&snapshot("r1"));
    let old = old.unwrap().key().unwrap();
    let mut worker = Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    let control = worker.control();
    let counts = || {
        let entries = control.status().entries;
        let retrying = (entries.pending, entries.busy_retrying);
        (entries.total, retrying, entries.submitted)
    };
    worker.observe(&snapshot("r1")).unwrap();
    for _ in 0..9 {
        worker.reconcile().await.unwrap();
    }
    assert_eq!(counts(), (1, (1, 1), 0));
    worker.observe(&snapshot("r2")).unwrap();
    worker.observe(&snapshot("r1")).unwrap();
    worker.reconcile().await.unwrap();
    assert_eq!(counts(), (1, (1, 1), 0));
    worker.reconcile().await.unwrap();
    assert_eq!(counts(), (1, (0, 0), 1));
    server.abort();
    let sent = updater.submissions();
    assert_eq!(sent.len(), 11);
    assert!(sent.iter().all(|key| *key == old));
}

/// The delivery of `r1` and the status after its job ended with `outcome`. The game had the versions
/// `earlier` before the last start of the service and the versions `now` after it. The updater is
/// busy for everything except this job.
async fn after_the_job(earlier: &[&str], now: &[&str], outcome: Value) -> (State, DispatchStatus) {
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let settings = settings(directory.path(), &[&origin]);
    let identity = |version| settings.policy.targets[0].identity(&snapshot(version));
    let key = identity("r1").unwrap().key().unwrap();
    let mut store = Outbox::open(directory.path(), 100).unwrap();
    for version in earlier {
        let observed = store.observe(identity(version).unwrap()).unwrap();
        if observed == key {
            store.begin_send(&key).unwrap();
            store.acknowledge(&key, JOB).unwrap();
        }
    }
    drop(store);
    let job = json!({
        "id": JOB,
        "request": {"region": "jp", "profile": "full", "operation": "update"},
        "status": "completed",
        "idempotency_sha256": digest(key.as_bytes()),
        "outcome": outcome,
    });
    let path = format!("/api/v1/jobs/{JOB}");
    let app = Router::new()
        .route(&path, get(move || async move { Json(job) }))
        .fallback(|| async { StatusCode::TOO_MANY_REQUESTS });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut worker = Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    for version in now {
        worker.observe(&snapshot(version)).unwrap();
    }
    worker.reconcile().await.unwrap();
    server.abort();
    let status = worker.control().status();
    drop(worker);
    let store = Outbox::open(directory.path(), 100).unwrap();
    (store.entries()[&key].state.clone(), status)
}

#[tokio::test]
async fn a_job_that_delivered_a_newer_version_is_superseded() {
    for (earlier, now) in [
        (["r1"].as_slice(), ["r1", "r2"].as_slice()),
        // What the service sees after a restart is newer than what it only finds in its ledger.
        (&["r1"], &["r2"]),
        (&["r1", "r2"], &["r2"]),
        // Neither the newest version nor one that is still in the ledger.
        (&["r1"], &["r1", "r2", "r3"]),
    ] {
        let (state, status) = after_the_job(earlier, now, outcome("r2")).await;
        let superseded = State::Failed {
            job_id: Some(JOB.into()),
            code: "superseded".into(),
        };
        assert_eq!(state, superseded, "{earlier:?} {now:?}");
        assert_eq!(status.entries.failed, 1);
        assert_eq!(status.failed_by_code["superseded"], 1);
    }
}

#[tokio::test]
async fn a_job_that_proves_no_newer_version_needs_an_operator() {
    let mut partial = outcome("r2");
    partial["export"]["full_export"] = false.into();
    for (earlier, now, outcome) in [
        // Nobody asked for this version, or the job did not do all of it.
        (["r1"].as_slice(), ["r1", "r2"].as_slice(), outcome("r3")),
        (&["r1"], &["r1", "r2"], partial),
        // The version is the older one, also because the game went back.
        (&["r0", "r1"], &["r0", "r1"], outcome("r0")),
        (&["r0", "r1"], &["r1"], outcome("r0")),
        (&["r1"], &["r1", "r2", "r1"], outcome("r2")),
        // After a restart without an answer of the game nobody knows which one is newer.
        (&["r1", "r2"], &[], outcome("r2")),
    ] {
        let (state, status) = after_the_job(earlier, now, outcome).await;
        assert_eq!(code(&state), "outcome_mismatch", "{earlier:?} {now:?}");
        assert!(!status.failed_by_code.contains_key("superseded"));
    }
    // An outdated job that did what it was submitted for is a completed one.
    let (state, _) = after_the_job(&["r1"], &["r1", "r2"], outcome("r1")).await;
    assert!(matches!(state, State::Completed { .. }), "{state:?}");
}
