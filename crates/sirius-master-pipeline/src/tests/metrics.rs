//! What a scrape shows about the workers.

use super::support::{announced, cdn, hub, script, update_settings, updater, with_password};
use crate::{
    fixtures::{notification_policy, sync_policy},
    git_stage,
    hub::PublicationHub,
    metrics::{Installed, Meter, Sink},
    notify,
    reconciler::PublicationStage,
    status::{Cause, Outcome, Progress, Step},
    sync::{self, Syncer},
    target::TargetError,
    update::MasterUpdater,
};
use axum::{http::StatusCode, Router};
use chrono::{DateTime, TimeDelta, Utc};
use sirius_core::region::Region;
use sirius_master::{
    fixtures::{install_plain_master, registry_fixture, registry_scope},
    history::history,
};
use sirius_testkit::{env::TempEnv, http::peer_http_server, metrics::Metrics, recorder::Recorder};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::watch;

/// When the snapshot in `directory` was installed, as a gauge has it.
fn installed_at(directory: &Path) -> f64 {
    let newest = history(directory, registry_scope(), 1)
        .unwrap()
        .entries
        .remove(0);
    newest.published_at.unwrap().timestamp_millis() as f64 / 1000.0
}
/// The metrics of one worker of JP without their common labels.
fn of_worker(metrics: &Metrics, worker: &str) -> Vec<String> {
    let labels = format!(r#"region="jp",worker="{worker}""#);
    let samples = metrics.samples("sirius_master_");
    let samples = samples.iter().filter(|line| line.contains(&labels));
    let samples = samples.filter(|line| !line.contains("_seconds"));
    samples
        .map(|line| {
            line.replace(&labels, "")
                .replace("{,", "{")
                .replace("{}", "")
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn every_result_of_a_pass_moves_only_its_own_metrics() {
    let metrics = Metrics::collect();
    let mut progress = Progress::of(Meter::new(Region::Jp, "some_worker"));
    let series =
        |name: &str| format!(r#"sirius_master_{name}{{region="jp",worker="some_worker"}}"#);
    let of_worker = || of_worker(&metrics, "some_worker");
    // An alert needs to see the zero before the first failure.
    let mut expected = [
        "sirius_master_consecutive_failures 0",
        r#"sirius_master_runs_total{result="changed"} 0"#,
        r#"sirius_master_runs_total{result="failed"} 0"#,
        r#"sirius_master_runs_total{result="unchanged"} 0"#,
    ]
    .map(str::to_owned)
    .to_vec();
    assert_eq!(of_worker(), expected);
    let success = series("last_success_timestamp_seconds");
    assert!(metrics.samples(&success).is_empty());

    let at = |minutes| DateTime::<Utc>::UNIX_EPOCH + TimeDelta::minutes(minutes);
    let cause = Cause {
        step: Step::Download,
        code: "timeout",
    };
    let mut pass = async |minute, outcome| {
        progress.begin();
        tokio::time::sleep(Duration::from_secs(3)).await;
        progress.settle(at(minute), outcome);
    };
    pass(1, Outcome::Changed).await;
    expected[1] = r#"sirius_master_runs_total{result="changed"} 1"#.into();
    assert_eq!(of_worker(), expected);
    assert_eq!(metrics.value(&success), 60.0);

    pass(2, Outcome::Failure(cause)).await;
    pass(3, Outcome::Failure(cause)).await;
    expected[0] = "sirius_master_consecutive_failures 2".into();
    expected.insert(
        1,
        r#"sirius_master_failures_total{step="download",code="timeout"} 2"#.into(),
    );
    expected[3] = r#"sirius_master_runs_total{result="failed"} 2"#.into();
    assert_eq!(of_worker(), expected);

    // Neither a failure nor the end of one.
    pass(4, Outcome::Maintenance).await;
    pass(5, Outcome::Held).await;
    expected.insert(4, r#"sirius_master_runs_total{result="held"} 1"#.into());
    expected.insert(
        5,
        r#"sirius_master_runs_total{result="maintenance"} 1"#.into(),
    );
    assert_eq!(of_worker(), expected);
    assert_eq!(metrics.value(&success), 60.0);

    pass(6, Outcome::Unchanged).await;
    expected[0] = "sirius_master_consecutive_failures 0".into();
    expected[6] = r#"sirius_master_runs_total{result="unchanged"} 1"#.into();
    assert_eq!(of_worker(), expected);
    assert_eq!(metrics.value(&success), 360.0);

    assert_eq!(metrics.value(&series("run_duration_seconds_count")), 6.0);
    let took = metrics.value(&series("run_duration_seconds_sum"));
    assert!((18.0..18.1).contains(&took), "{took}");
}

/// The synchronization of a registry owner is a part of the passes of the owner.
#[test]
fn work_for_another_worker_has_no_metrics_of_its_own() {
    let metrics = Metrics::collect();
    let mut progress = Progress::default();
    progress.begin();
    progress.settle(Utc::now(), Outcome::Changed);
    assert_eq!(metrics.samples("sirius_"), [""; 0]);
}

/// A restart must not look like a region that was never updated.
#[tokio::test]
async fn an_updater_begins_with_the_snapshot_that_is_there() {
    let metrics = Metrics::collect();
    let root = tempfile::tempdir().unwrap();
    install_plain_master(root.path(), "3.0.0", Some("1.3.0"), &[("MasterA", b"[]")]);
    let before = installed_at(root.path());
    let hub = hub();
    let game = script(vec![Err(TargetError::Unavailable)]);
    let settings = update_settings("https://cdn.example", root.path());
    let updater = MasterUpdater::new(settings, game, hub.clone()).unwrap();
    let last_success =
        r#"sirius_master_last_success_timestamp_seconds{region="jp",worker="master_update"}"#;
    assert!(metrics.samples("sirius_master_snapshot_info").is_empty());
    run_until_status(&hub, "failed", |stop| updater.run(stop)).await;
    assert_eq!(metrics.value(last_success), before);
    assert_eq!(
        metrics.samples("sirius_master_snapshot_info"),
        [r#"sirius_master_snapshot_info{region="jp",version="3.0.0",resource_version="1.3.0"} 1"#]
    );
    // The documents know only this process.
    assert!(hub.update_status()["last_success_at"].is_null());
    assert_eq!(
        of_worker(&metrics, "master_update")[1],
        r#"sirius_master_failures_total{step="version",code="target_unavailable"} 1"#
    );
}
/// Runs a worker until the hub has this status of the updater or the synchronization.
async fn run_until_status<F: std::future::Future<Output = ()>>(
    hub: &PublicationHub,
    status: &str,
    run: impl FnOnce(watch::Receiver<bool>) -> F,
) {
    let (stop, stopping) = watch::channel(false);
    let reached = async {
        while hub.update_status()["status"] != status {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        stop.send_replace(true);
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(run(stopping), reached)
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_installation_replaces_the_shown_version_and_is_counted_once() {
    let metrics = Metrics::collect();
    let root = tempfile::tempdir().unwrap();
    install_plain_master(root.path(), "3.0.0", None, &[("MasterA", b"[]")]);
    let mut installed = Installed::new(root.path().into(), registry_scope());
    installed.refresh().await;
    let info = |version: &str, value| {
        format!(
            r#"sirius_master_snapshot_info{{region="jp",version="{version}",resource_version=""}} {value}"#
        )
    };
    assert_eq!(
        metrics.samples("sirius_master_snapshot_info"),
        [info("3.0.0", 1)]
    );

    let cdn = cdn().await;
    let target = with_password(&cdn.url);
    let announcements = vec![
        Err(TargetError::Maintenance),
        // Asked before and after the download.
        Ok(target.clone()),
        Ok(target.clone()),
        Ok(target),
        Ok(announced(&cdn.url, None)),
    ];
    let (updater, _) = updater(update_settings(&cdn.url, root.path()), announcements);
    let files = r#"sirius_master_publications_total{region="jp",sink="files"}"#;
    for (publications, succeeds) in [(0, false), (1, true), (1, true), (1, false)] {
        assert_eq!(updater.update_once().await.is_ok(), succeeds);
        assert_eq!(metrics.value(files), f64::from(publications));
    }
    // The exporter of the service leaves out the version with the value 0.
    installed.refresh().await;
    let shown = [info("3.0.0", 0), info("master-fixture", 1)];
    assert_eq!(metrics.samples("sirius_master_snapshot_info"), shown);
    // Nothing is installed that a reader would find.
    std::fs::remove_file(root.path().join("CURRENT")).unwrap();
    assert_eq!(installed.refresh().await, None);
    let shown = [info("3.0.0", 0), info("master-fixture", 0)];
    assert_eq!(metrics.samples("sirius_master_snapshot_info"), shown);
}

/// A push that fails leaves a commit behind, so the attempt that delivers it has nothing to commit.
#[test]
fn a_sink_counts_a_content_when_it_has_it_only_now() {
    let metrics = Metrics::collect();
    let mut sink = Sink::git(Region::En);
    let series = r#"sirius_master_publications_total{region="en",sink="git"}"#;
    assert_eq!(metrics.value(series), 0.0);
    // What was there before the start is not known to be new.
    assert!(!sink.published("a", false));
    assert!(sink.published("b", true));
    assert!(!sink.published("b", false));
    assert!(sink.published("c", false));
    // The game can go back to an old version.
    assert!(sink.published("a", true));
    assert_eq!(metrics.value(series), 3.0);
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn a_publication_to_git_is_counted_with_its_failures() {
    let metrics = Metrics::collect();
    let root = tempfile::tempdir().unwrap();
    let snapshots = root.path().join("master");
    let policy = format!("state_directory: {}", root.path().join("git").display());
    let settings = git_stage::Settings {
        policy: yaml_serde::from_str(&policy).unwrap(),
        scope: registry_scope(),
        directory: snapshots.clone(),
    };
    let mut worker = git_stage::Worker::new(settings, hub()).unwrap();
    assert!(worker.update_once().await.is_err());
    install_plain_master(&snapshots, "3.0.0", None, &[("MasterA", b"[]")]);
    for _ in 0..2 {
        worker.update_once().await.unwrap();
    }
    assert_eq!(
        of_worker(&metrics, "master_git"),
        [
            "sirius_master_consecutive_failures 0",
            r#"sirius_master_failures_total{step="publish",code="snapshot"} 1"#,
            r#"sirius_master_runs_total{result="changed"} 1"#,
            r#"sirius_master_runs_total{result="failed"} 1"#,
            r#"sirius_master_runs_total{result="unchanged"} 1"#,
        ]
    );
    let git = r#"sirius_master_publications_total{region="jp",sink="git"}"#;
    assert_eq!(metrics.value(git), 1.0);
}

#[tokio::test]
async fn every_target_has_its_own_count_of_notices() {
    let metrics = Metrics::collect();
    let accepting = Recorder::start(202, r#"{"status":"accepted"}"#).await;
    let refusing = Recorder::start(503, "busy").await;
    let (_root, _, snapshots, _) = registry_fixture();
    let policy = |origin: &str| {
        let token = TempEnv::new("SIRIUS_NOTIFY_TEST", "consumer-admin").keep();
        notification_policy(origin.into(), token)
    };
    let mut both = policy(&accepting.origin);
    let mut second = policy(&refusing.origin).targets.remove(0);
    second.name = "second".into();
    both.targets.push(second);
    let settings = notify::Settings {
        tokens: both.tokens().unwrap(),
        policy: both,
        scope: registry_scope(),
        directory: snapshots.clone(),
    };
    let mut worker = notify::Worker::new(settings, hub()).unwrap();
    let notices = |target: &str, result: &str| {
        let labels = format!(r#"region="jp",target="{target}",result="{result}""#);
        metrics.value(&format!("sirius_master_notices_total{{{labels}}}"))
    };
    assert_eq!(metrics.samples("sirius_master_notices_total").len(), 4);
    for _ in 0..2 {
        worker.pass().await;
    }
    // Who has accepted the content is not told again.
    assert_eq!(notices("consumer", "accepted"), 1.0);
    assert_eq!(notices("consumer", "failed"), 0.0);
    assert_eq!(notices("second", "accepted"), 0.0);
    assert_eq!(notices("second", "failed"), 2.0);
    std::fs::remove_file(snapshots.join("CURRENT")).unwrap();
    worker.pass().await;
    assert_eq!(
        of_worker(&metrics, "master_notify"),
        [
            "sirius_master_consecutive_failures 3",
            r#"sirius_master_failures_total{step="manifest",code="snapshot"} 1"#,
            r#"sirius_master_failures_total{step="publish",code="delivery_incomplete"} 2"#,
            r#"sirius_master_runs_total{result="changed"} 0"#,
            r#"sirius_master_runs_total{result="failed"} 3"#,
            r#"sirius_master_runs_total{result="unchanged"} 0"#,
        ]
    );
}

#[tokio::test]
async fn a_synchronization_begins_with_the_snapshot_that_is_there_as_well() {
    let metrics = Metrics::collect();
    let refusing = Router::new().fallback(|| async { StatusCode::SERVICE_UNAVAILABLE });
    let (origin, server) = peer_http_server(refusing).await;
    let (_root, _, snapshots, _) = registry_fixture();
    let policy = sync_policy(
        origin,
        TempEnv::new("SIRIUS_MASTER_SYNC_TEST", "owner-read").keep(),
    );
    let settings = || sync::Settings {
        token: policy.token().unwrap(),
        policy: policy.clone(),
        scope: registry_scope(),
        directory: snapshots.clone(),
        retention: None,
    };
    let hub = hub();
    let syncer: Arc<Syncer> = Syncer::new(settings(), Some(hub.clone())).unwrap();
    run_until_status(&hub, "failed", |stop| syncer.run(stop)).await;
    server.abort();
    let last_success =
        r#"sirius_master_last_success_timestamp_seconds{region="jp",worker="master_sync"}"#;
    assert_eq!(metrics.value(last_success), installed_at(&snapshots));
    assert_eq!(
        of_worker(&metrics, "master_sync")[1],
        r#"sirius_master_failures_total{step="manifest",code="request_failed"} 1"#
    );
    // Nobody but a region has the worker; an owner counts such a pass as its own.
    Syncer::new(settings(), None)
        .unwrap()
        .update_once()
        .await
        .unwrap_err();
    let failed = r#"sirius_master_runs_total{region="jp",worker="master_sync",result="failed"}"#;
    assert_eq!(metrics.value(failed), 1.0);
}
