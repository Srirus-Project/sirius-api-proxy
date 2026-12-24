//! The control without the routes that use it.

use crate::{
    control::{channel, handle, Control, DispatchStatus, Error},
    failure::FailureCode,
    fixtures::identity,
    outbox::{Outbox, State},
};
use std::time::Duration;
use tokio::task::JoinHandle;

/// Serves a control like a pausing worker until its last clone is gone, then hands back the ledger.
fn serve(mut store: Outbox) -> (Control, JoinHandle<Outbox>) {
    let (control, mut commands, _) = channel(DispatchStatus::pending(&store, 10));
    let owner = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            handle(command, &mut store);
        }
        store
    });
    (control, owner)
}
fn job() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[tokio::test]
async fn control_answers_pages_and_entries_of_the_ledger_and_the_archive() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    // Each for another target, because one target waits for one version only.
    let mut keys: Vec<_> = ["a", "b", "c"]
        .map(|destination| {
            let mut identity = identity("v1");
            identity.destination_sha256 = destination.repeat(64);
            store.observe(identity).unwrap()
        })
        .into();
    keys.sort();
    let job = job();
    store.begin_send(&keys[0]).unwrap();
    store.acknowledge(&keys[0], &job).unwrap();
    store
        .complete(&keys[0], &job, &"b".repeat(64), None)
        .unwrap();
    let (control, owner) = serve(store);

    let page = control.page(2, None).await.unwrap();
    assert_eq!(page.total, 3);
    let listed: Vec<_> = page.entries.iter().map(|(key, _)| key).collect();
    assert_eq!(listed, [&keys[0], &keys[1]]);
    assert_eq!(page.next_after.as_ref(), Some(&keys[1]));
    let page = control.page(2, page.next_after).await.unwrap();
    assert_eq!((page.total, page.entries.len()), (3, 1));
    assert_eq!(page.entries[0].0, keys[2]);
    assert!(page.next_after.is_none());
    // The last key is on a full page: there is no next one.
    let page = control.page(3, None).await.unwrap();
    assert!(page.entries.len() == 3 && page.next_after.is_none());

    assert!(!control.entry(keys[0].clone()).await.unwrap().archived);
    for _ in 0..2 {
        let entry = control.archive(keys[0].clone(), job.clone()).await.unwrap();
        assert!(matches!(entry.state, State::Completed { .. }));
    }
    assert!(control.entry(keys[0].clone()).await.unwrap().archived);
    assert_eq!(control.page(200, None).await.unwrap().total, 2);
    drop(control);
    assert_eq!(owner.await.unwrap().entries().len(), 2);
}

#[tokio::test]
async fn control_tells_wrong_arguments_unknown_keys_and_conflicts_apart() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    let lost = store.observe(identity("v2")).unwrap();
    store.fail(&lost, FailureCode::SubmissionAmbiguous).unwrap();
    let pending = store.observe(identity("v1")).unwrap();
    let absent = identity("v3").key().unwrap();
    let (control, owner) = serve(store);

    let upper = format!("sirius-{}", "A".repeat(64));
    for key in ["", "../../escape", &pending[..70], &upper] {
        let key = key.to_owned();
        let page = control.page(1, Some(key.clone())).await;
        assert_eq!(page.err(), Some(Error::Invalid), "{key}");
        let entry = control.entry(key.clone()).await;
        assert_eq!(entry.err(), Some(Error::Invalid), "{key}");
        let adopted = control.adopt(key.clone(), job()).await;
        assert_eq!(adopted, Err(Error::Invalid), "{key}");
        assert_eq!(control.archive(key, job()).await, Err(Error::Invalid));
    }
    for limit in [0, 201] {
        assert!(matches!(
            control.page(limit, None).await,
            Err(Error::Invalid)
        ));
    }
    for id in ["", "job", &job().to_uppercase()] {
        let adopted = control.adopt(lost.clone(), id.into()).await;
        assert_eq!(adopted, Err(Error::Invalid), "{id}");
        let archived = control.archive(lost.clone(), id.into()).await;
        assert_eq!(archived, Err(Error::Invalid), "{id}");
    }

    let entry = control.entry(absent.clone()).await;
    assert_eq!(entry.err(), Some(Error::NotFound));
    let adopted = control.adopt(absent.clone(), job()).await;
    assert_eq!(adopted, Err(Error::NotFound));
    // An unknown entry is not told apart from one that is not completed.
    for key in [absent, pending.clone(), lost.clone()] {
        assert_eq!(control.archive(key, job()).await, Err(Error::Conflict));
    }
    let adopted = control.adopt(pending, job()).await;
    assert_eq!(adopted, Err(Error::Conflict));
    let id = job();
    for _ in 0..2 {
        let entry = control.adopt(lost.clone(), id.clone()).await.unwrap();
        assert_eq!(entry.state, State::Submitted { job_id: id.clone() });
    }
    assert_eq!(control.adopt(lost, job()).await, Err(Error::Conflict));
    drop(control);
    owner.await.unwrap();
}

#[tokio::test]
async fn control_is_unavailable_without_a_worker_a_free_place_or_a_writable_ledger() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    let lost = store.observe(identity("v1")).unwrap();
    store.fail(&lost, FailureCode::SubmissionAmbiguous).unwrap();
    let (control, mut commands, _publisher) = channel(DispatchStatus::pending(&store, 10));

    // A worker that is busy answers nobody, and nobody waits behind sixteen others.
    let waiting: Vec<_> = (0..16)
        .map(|_| {
            let control = control.clone();
            tokio::spawn(async move { control.page(50, None).await.map(|page| page.total) })
        })
        .collect();
    while commands.len() < 16 {
        tokio::task::yield_now().await;
    }
    let page = control.page(50, None).await;
    assert_eq!(page.err(), Some(Error::Unavailable));
    for _ in 0..16 {
        handle(commands.recv().await.unwrap(), &mut store);
    }
    for page in waiting {
        assert_eq!(page.await.unwrap(), Ok(1));
    }

    // Whoever has gone no longer changes anything.
    let adoption = control.adopt(lost.clone(), job());
    let given_up = tokio::time::timeout(Duration::from_millis(1), adoption).await;
    assert!(given_up.is_err());
    handle(commands.recv().await.unwrap(), &mut store);
    assert!(matches!(store.entries()[&lost].state, State::Failed { .. }));

    let path = directory.path().join("outbox.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let serving = async { handle(commands.recv().await.unwrap(), &mut store) };
    let (adopted, ()) = tokio::join!(control.adopt(lost.clone(), job()), serving);
    assert_eq!(adopted, Err(Error::Unavailable));
    assert!(matches!(store.entries()[&lost].state, State::Failed { .. }));

    drop(commands);
    let entry = control.entry(lost).await;
    assert_eq!(entry.err(), Some(Error::Unavailable));
}

/// Only a worker that ended without saying why is reported as `exited`.
#[tokio::test]
async fn control_reads_the_status_after_the_worker_has_gone() {
    let directory = tempfile::tempdir().unwrap();
    let store = Outbox::open(directory.path(), 10).unwrap();
    let state = |control: &Control| {
        let status = control.status();
        (status.status, status.stop_reason)
    };
    let (control, _commands, publisher) = channel(DispatchStatus::pending(&store, 10));
    publisher.send_modify(|s| s.next_cycle_at = Some(chrono::Utc::now()));
    assert_eq!(state(&control), ("pending", None));
    drop(publisher);
    assert_eq!(state(&control), ("stopped", Some("exited")));
    assert!(control.status().next_cycle_at.is_none());
    assert!(control.status().broken());

    let (control, _commands, publisher) = channel(DispatchStatus::pending(&store, 10));
    publisher.send_modify(|s| s.stop("shutdown"));
    drop(publisher);
    assert_eq!(state(&control), ("stopped", Some("shutdown")));
    assert!(!control.status().broken());
}
