//! The running worker, and what it refuses at the start.

use super::{settings, snapshot, with_failed_delivery, Script};
use crate::{
    config::Settings,
    control::{DispatchStatus, Progress},
    fixtures::NoSnapshots,
    outbox::Outbox,
    source::SnapshotSource,
    worker::Worker,
};
use sirius_core::{error::AppError, future::BoxFuture, region::Region};
use sirius_internal::snapshot::ResourceSnapshot;
use sirius_testkit::{http::peer_http_server, updater::Updater};
use std::time::Duration;
use tokio::sync::watch;

/// A game with this version.
struct Game(&'static str);
impl SnapshotSource for Game {
    fn refresh(&self) -> BoxFuture<'_, Result<ResourceSnapshot, AppError>> {
        Box::pin(async { Ok(snapshot(self.0)) })
    }
}
/// The status of the first cycle of a worker with this source, and the reason why it stopped.
async fn first_cycle(settings: Settings, game: impl SnapshotSource + 'static) -> DispatchStatus {
    let worker = Worker::new(settings, Box::new(game)).unwrap();
    let control = worker.control();
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(worker.run(stopped));
    let idle = tokio::time::timeout(Duration::from_secs(10), async {
        while control.status().status != "idle" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Operators are served while the worker waits for its next cycle.
        let status = control.status();
        let page = control.page(200, None).await.unwrap();
        assert_eq!(page.total, status.entries.total);
        status
    });
    let idle = idle.await.unwrap();
    stop.send(true).unwrap();
    task.await.unwrap();
    let last = control.status();
    assert_eq!(
        (last.status, last.stop_reason),
        ("stopped", Some("shutdown"))
    );
    idle
}

#[tokio::test]
async fn a_cycle_delivers_what_the_source_reports_to_every_target() {
    let (first, second) = (Updater::default(), Updater::default());
    let (first_origin, one) = peer_http_server(first.router()).await;
    let (second_origin, two) = peer_http_server(second.router()).await;
    let directory = tempfile::tempdir().unwrap();
    let origins = [first_origin.as_str(), &second_origin];
    let status = first_cycle(settings(directory.path(), &origins), Game("r1")).await;
    let observation = status.last_observation.unwrap();
    assert_eq!(observation.result, "recorded");
    assert_eq!(observation.resource_version.as_deref(), Some("r1"));
    assert_eq!((status.entries.total, status.entries.submitted), (2, 2));

    // After a restart without an answer of the game the known jobs are read, not submitted again.
    let status = first_cycle(settings(directory.path(), &origins), NoSnapshots).await;
    let observation = status.last_observation.unwrap();
    assert_eq!(observation.result, "unavailable");
    assert_eq!(observation.resource_version, None);
    assert_eq!(status.last_reconcile.unwrap().batch, 2);
    for updater in [first, second] {
        assert_eq!(updater.submissions().len(), 1);
        let received = updater.received();
        assert_eq!(received.len(), 2);
        for headers in received {
            assert_eq!(headers["authorization"], "Bearer updater-token");
        }
    }
    one.abort();
    two.abort();
}

#[tokio::test]
async fn an_observation_that_cannot_be_recorded_is_told_by_its_reason() {
    let directory = tempfile::tempdir().unwrap();
    let origins = ["https://updater.example"];
    let mut full = settings(&directory.path().join("full"), &origins);
    full.policy.history_capacity = 1;
    let mut store = Outbox::open(&full.policy.state_directory, 1).unwrap();
    let mut done = full.policy.targets[0].identity(&snapshot("r0")).unwrap();
    done.profile_revision = "0".into();
    let done = store.observe(done).unwrap();
    store
        .fail(&done, crate::failure::FailureCode::JobFailed)
        .unwrap();
    drop(store);
    let status = first_cycle(full, Game("r1")).await;
    assert_eq!(
        status.last_observation.unwrap().result,
        "capacity_exhausted"
    );

    let mut foreign = settings(&directory.path().join("foreign"), &origins);
    foreign.scope.region = Region::Hk;
    let status = first_cycle(foreign, Game("r1")).await;
    assert_eq!(status.last_observation.unwrap().result, "rejected");
    assert_eq!(status.entries.total, 0);
}

/// Jobs that the updater has accepted are read all the same.
#[tokio::test]
async fn a_maintenance_of_the_game_is_an_observation_of_its_own() {
    struct Closed;
    impl SnapshotSource for Closed {
        fn refresh(&self) -> BoxFuture<'_, Result<ResourceSnapshot, AppError>> {
            Box::pin(async { Err(AppError::Maintenance(14)) })
        }
    }
    let updater = Updater::default();
    let (origin, server) = peer_http_server(updater.router()).await;
    let directory = tempfile::tempdir().unwrap();
    let new = || settings(directory.path(), &[&origin]);
    first_cycle(new(), Game("r1")).await;
    let status = first_cycle(new(), Closed).await;
    server.abort();
    let observation = status.last_observation.unwrap();
    assert_eq!(observation.result, "maintenance");
    assert_eq!(observation.resource_version, None);
    let pass = status.last_reconcile.unwrap();
    assert_eq!((pass.batch, pass.transport_errors), (1, 0));
    assert_eq!(updater.received().len(), 2);
}

/// The program prints the `Debug` text of the error it ends with.
#[test]
fn a_worker_that_cannot_start_names_the_cause() {
    let directory = tempfile::tempdir().unwrap();
    let origins = ["https://updater.example"];
    let mut settings_of = settings(directory.path(), &origins);
    settings_of.policy.interval_seconds = 1;
    let refused = Worker::new(settings_of, Box::new(NoSnapshots)).err();
    assert_eq!(
        refused.unwrap().to_string(),
        "invalid configuration: interval_seconds: must be 10 to 86400"
    );
    let refusal = |settings: Settings| {
        let error = Worker::new(settings, Box::new(NoSnapshots)).err().unwrap();
        (format!("{error:?}"), error.to_string())
    };
    let new = || settings(directory.path(), &origins);
    let mut tokens = new();
    tokens.tokens.clear();
    let mut token = new();
    token.tokens = vec!["two words".into()];
    for (settings, debug, text) in [
        (
            tokens,
            r#"Config("asset dispatch needs one token for every target")"#,
            "invalid configuration: asset dispatch needs one token for every target",
        ),
        (
            token,
            "Config",
            "invalid asset updater destination or request",
        ),
    ] {
        assert_eq!(refusal(settings), (debug.into(), text.into()));
    }
    let worker = {
        let mut worker = Worker::new(new(), Box::new(NoSnapshots)).unwrap();
        worker.observe(&snapshot("r1")).unwrap();
        worker
    };
    let (debug, text) = refusal(new());
    assert_eq!(debug, "Locked");
    assert_eq!(text, "asset dispatch state is already owned");
    drop(worker);
    let mut foreign = new();
    foreign.scope.environment = "review".into();
    let (debug, _) = refusal(foreign);
    assert_eq!(
        debug,
        r#"Config("asset dispatch state belongs to another region or environment")"#
    );
}

/// What the health of the region is judged by.
#[tokio::test(start_paused = true)]
async fn failed_cycles_are_counted_until_one_is_completed() {
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(directory.path(), &["https://updater.example"]);
    with_failed_delivery(&settings, "r1");
    let (source, _) = Script::answering([
        Err(AppError::Timeout),
        Err(AppError::Maintenance(14)),
        Err(AppError::Timeout),
        Ok(snapshot("r1")),
        Err(AppError::Timeout),
        Ok(snapshot("r1")),
    ]);
    let worker = Worker::new(settings, Box::new(source)).unwrap();
    let control = worker.control();
    let begin = control.status();
    assert_eq!(begin.progress, Progress::default());
    let (stop, stopping) = watch::channel(false);
    let task = tokio::spawn(worker.run(stopping));
    let mut seen = Vec::new();
    // The cycles begin every ten seconds.
    tokio::time::sleep(Duration::from_secs(5)).await;
    for _ in 0..6 {
        let status = control.status();
        assert!(!status.broken());
        let Progress {
            consecutive_failures,
            last_success_at,
            given_up,
        } = status.progress;
        seen.push((consecutive_failures, last_success_at.is_some(), given_up));
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    // The delivery of the present resources has failed before. It counts as soon as the game says that
    // they are the present ones.
    let expected = [
        (1, false, 0),
        (1, false, 0),
        (2, false, 0),
        (0, true, 1),
        (1, true, 1),
        (0, true, 1),
    ];
    assert_eq!(seen, expected);
    stop.send(true).unwrap();
    task.await.unwrap();
    assert!(!control.status().broken());
}

#[tokio::test]
async fn a_failed_delivery_counts_as_long_as_the_game_has_its_resources() {
    let updater = Updater::default();
    let (origin, server) = peer_http_server(updater.router()).await;
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(directory.path(), &[&origin]);
    with_failed_delivery(&settings, "r1");
    let mut worker = Worker::new(settings, Box::new(NoSnapshots)).unwrap();
    let given_up = |worker: &Worker| worker.control().status().progress.given_up;
    assert_eq!(given_up(&worker), 0);
    worker.observe(&snapshot("r1")).unwrap();
    worker.reconcile().await.unwrap();
    assert_eq!(given_up(&worker), 1);
    worker.observe(&snapshot("r2")).unwrap();
    worker.reconcile().await.unwrap();
    assert_eq!(given_up(&worker), 0);
    server.abort();
}
