//! The publication of what is installed: without the source, and again after a failure.

use super::support::{
    notification_policy, prepare_registry, registry_owner_config, registry_owner_wait, served_hash,
    standalone_registry_config, test_database,
};
use crate::{Backend, Owner};
use serde_json::{json, Value};
use sirius_internal::hint::UpdateHint;
use sirius_master::{
    fixtures::{install_plain_master, master_fixture, registry_fixture},
    import::import_directory,
    published,
};
use sirius_testkit::{
    contracts::recorded_json, http::peer_http_server, locks::POSTGRES_TEST_LOCK, metrics::Metrics,
    recorder::Recorder,
};
use std::{path::Path, time::Duration};
use tokio::{
    sync::watch,
    time::{sleep, timeout, Instant},
};

/// Nobody listens there.
const DOWN: &str = "http://127.0.0.1:1";

/// The contents that a consumer has been told, oldest first.
fn told(consumer: &Recorder) -> Vec<String> {
    let received = consumer.received();
    let hints = received.as_array().unwrap().iter().map(|request| {
        let hint: UpdateHint = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
        hint.content_sha256
    });
    hints.collect()
}
async fn wait_until(what: &str, mut reached: impl FnMut() -> bool) {
    let reached = async {
        while !reached() {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(5), reached).await.expect(what);
}

/// Of the snapshots that are served from files, those of an external writer are published as well.
#[tokio::test]
async fn a_local_snapshot_goes_out_while_the_source_is_down() {
    let metrics = Metrics::collect();
    let counted = |name: &str, labels: &str| {
        metrics.value(&format!(r#"sirius_master_{name}{{region="jp",{labels}}}"#))
    };
    let shown = || {
        let mut versions = metrics.samples("sirius_master_snapshot_info");
        versions.retain(|line| line.ends_with(" 1"));
        versions
    };
    let (_root, _, directory, _) = registry_fixture();
    let first = served_hash(&directory);
    let consumer = Recorder::start(202, r#"{"status":"accepted"}"#).await;
    let mut cfg = registry_owner_config(DOWN.into(), directory.clone());
    cfg.notify = Some(notification_policy(consumer.origin.clone()));
    let prepared = prepare_registry(&cfg).unwrap();
    let owner = prepared.owner.unwrap();
    let (stop, stopping) = watch::channel(false);
    let workers = [
        tokio::spawn(owner.clone().run(stopping.clone())),
        tokio::spawn(prepared.notifier.unwrap().run(stopping)),
    ];
    let failed = registry_owner_wait(&owner, "failed").await;
    assert_eq!(failed["error_code"], "owner_sync_failed");
    assert_eq!(failed["last_error"]["step"], "manifest");
    assert_eq!(failed["last_error"]["code"], "request_failed");
    assert!(failed["last_success"].is_null());
    assert_eq!(failed["publication"]["content_sha256"], first);
    assert_eq!(failed["publication"]["consecutive_failures"], 0);
    wait_until("first notice", || told(&consumer) == [first.clone()]).await;

    install_plain_master(&directory, "of-a-writer", None, &[("MasterA", b"[]")]);
    let second = served_hash(&directory);
    assert_ne!(first, second);
    owner.refresh();
    let both = [first, second.clone()];
    wait_until("second notice", || told(&consumer) == both).await;
    // The consumer has the notice before the passes of the two workers are over, and a stop drops those.
    let notifier = r#"worker="registry_notify",result="changed""#;
    wait_until("the end of both passes", || {
        owner.status()["publication"]["content_sha256"] == *second
            && counted("runs_total", notifier) == 2.0
            && shown().iter().any(|line| line.contains("of-a-writer"))
    })
    .await;
    let status = owner.status();
    assert_eq!(status["error_code"], "owner_sync_failed");
    assert_eq!(status["publication"]["content_sha256"], second);

    stop.send(true).unwrap();
    for worker in workers {
        worker.await.unwrap();
    }
    let owner = r#"worker="registry_owner""#;
    assert_eq!(counted("consecutive_failures", owner), 2.0);
    let reason = r#"step="manifest",code="request_failed""#;
    assert_eq!(counted("failures_total", &format!("{owner},{reason}")), 2.0);
    assert_eq!(counted("runs_total", notifier), 2.0);
    // The synchronization is no worker of its own here.
    let workers = metrics.samples("sirius_master_runs_total");
    assert!(!workers.iter().any(|line| line.contains("master_sync")));
    let shown = shown();
    assert!(shown.len() == 1 && shown[0].contains(r#"version="of-a-writer""#));
}

/// Both halves of a pass can fail. The first one gives the status its code, as before.
#[tokio::test]
async fn an_empty_registry_without_its_source_tells_both_faults() {
    let metrics = Metrics::collect();
    let empty = tempfile::tempdir().unwrap();
    let cfg = registry_owner_config(DOWN.into(), empty.path().join("master"));
    let owner = prepare_registry(&cfg).unwrap().owner.unwrap();
    let (stop, stopping) = watch::channel(false);
    let worker = tokio::spawn(owner.clone().run(stopping));
    let failed = registry_owner_wait(&owner, "failed").await;
    stop.send(true).unwrap();
    worker.await.unwrap();
    assert_eq!(failed["error_code"], "owner_sync_failed");
    assert_eq!(failed["last_error"]["code"], "request_failed");
    assert_eq!(failed["consecutive_failures"], 1);
    let publication = &failed["publication"];
    assert_eq!(publication["last_error"]["step"], "publish");
    assert_eq!(publication["last_error"]["code"], "snapshot");
    assert!(publication["content_sha256"].is_null());
    let failures = |step: &str, code: &str| {
        let worker = r#"region="jp",worker="registry_owner""#;
        metrics.value(&format!(
            r#"sirius_master_failures_total{{{worker},step="{step}",code="{code}"}}"#
        ))
    };
    assert_eq!(failures("manifest", "request_failed"), 1.0);
    assert_eq!(failures("publish", "snapshot"), 1.0);
}

/// The second after `began` in which the owner has `failures` of its publication in a row.
async fn second_of(owner: &Owner, began: Instant, failures: u32) -> u64 {
    while owner.status()["publication"]["consecutive_failures"] != failures {
        sleep(Duration::from_secs(1)).await;
    }
    began.elapsed().as_secs()
}

#[tokio::test(start_paused = true)]
async fn a_failed_publication_is_repeated_after_a_minute_and_then_less_often() {
    let (_root, _, directory, _) = registry_fixture();
    let pointer = directory.join("CURRENT");
    let snapshot = std::fs::read(&pointer).unwrap();
    std::fs::remove_file(&pointer).unwrap();
    let mut cfg = registry_owner_config(DOWN.into(), directory);
    let policy = cfg.owner.as_mut().unwrap();
    policy.source = None;
    policy.local_interval_seconds = Some(300);
    let owner = prepare_registry(&cfg).unwrap().owner.unwrap();
    let (stop, stopping) = watch::channel(false);
    let began = Instant::now();
    let worker = tokio::spawn(owner.clone().run(stopping));
    // The worker acts at whole seconds and the test between them.
    sleep(Duration::from_millis(500)).await;
    // After 60, 120 and 240 seconds, and then the interval is shorter.
    for (failures, second) in [(1, 0), (2, 60), (3, 180), (4, 420), (5, 720), (6, 1020)] {
        assert_eq!(second_of(&owner, began, failures).await, second);
    }
    std::fs::write(&pointer, snapshot).unwrap();
    assert_eq!(second_of(&owner, began, 0).await, 1320);
    assert_eq!(owner.status()["status"], "ready");
    // A success ends the row, and nothing is repeated before the interval is over.
    std::fs::remove_file(&pointer).unwrap();
    assert_eq!(second_of(&owner, began, 1).await, 1620);
    assert_eq!(second_of(&owner, began, 2).await, 1680);
    // A request does not wait for the next attempt.
    sleep(Duration::from_secs(10)).await;
    owner.publish_local();
    assert_eq!(second_of(&owner, began, 3).await, 1691);
    stop.send(true).unwrap();
    worker.await.unwrap();
}

/// The keys that the documents of release 1.3.7 had. What they answer now is recorded in the same file.
#[test]
fn the_owner_and_the_notifier_keep_the_keys_of_1_3_7() {
    let owner = ["last_success", "status"];
    let ready = ["checked_at", "content_sha256", "status", "targets"];
    let before = json!({
        "local_owner": {"ready": owner},
        "notifications": {
            "pending": ["content_sha256", "status", "targets"],
            "ready": ready,
            "retrying": ready,
            "stopped": ready,
            "unavailable": ["content_sha256", "error_code", "status", "targets"],
        },
        "owner": {
            "failed": ["error_code", "last_success", "status"],
            "pending": owner,
            "ready": owner,
            "stopped": owner,
        },
    });
    let mut now = recorded_json("status-registry.json");
    now["local_owner"] = json!({"ready": now["local_owner"]});
    let documents = |value: &Value| value.as_object().unwrap().clone();
    for (worker, statuses) in documents(&before) {
        for (status, keys) in documents(&statuses) {
            let document = documents(&now[&worker][&status]);
            assert_eq!(document["status"], *status, "{worker}");
            for key in keys.as_array().unwrap() {
                let key = key.as_str().unwrap();
                assert!(document.contains_key(key), "{worker} {status}: {key}");
            }
        }
    }
}

fn staged_hash(directory: &Path, cfg: &crate::Config) -> String {
    let document = published::manifest(directory, None, cfg.scope.clone()).unwrap();
    let value: Value = serde_json::from_slice(&document.bytes).unwrap();
    value["content_sha256"].as_str().unwrap().to_owned()
}

/// Nobody has to repair more than the database, and nobody has to ask.
#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn a_refused_publication_goes_out_later_although_the_source_has_gone() {
    use sqlx::Connection;
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    let (_root, input, source, _) = registry_fixture();
    let mut upstream = standalone_registry_config(source.clone());
    upstream.scope.environment = format!("retry-{}", uuid::Uuid::new_v4().simple());
    let (origin, server) = peer_http_server(prepare_registry(&upstream).unwrap().router).await;
    let consumer = Recorder::start(202, r#"{"status":"accepted"}"#).await;
    let local = tempfile::tempdir().unwrap();
    let staging = local.path().join("master");
    let mut cfg = registry_owner_config(origin, staging.clone());
    cfg.scope = upstream.scope.clone();
    let database = test_database();
    cfg.backend = Backend::Postgres {
        connection: database.clone(),
    };
    let policy = cfg.owner.as_mut().unwrap();
    policy.staging_directory = Some(staging.clone());
    policy.source.as_mut().unwrap().interval_seconds = 3600;
    cfg.notify = Some(notification_policy(consumer.origin.clone()));
    let prepared = prepare_registry(&cfg).unwrap();
    let owner = prepared.owner.unwrap();
    let (stop, stopping) = watch::channel(false);
    let workers = [
        tokio::spawn(owner.clone().run(stopping.clone())),
        tokio::spawn(prepared.notifier.unwrap().run(stopping)),
    ];
    let first = registry_owner_wait(&owner, "ready").await;
    let old = staged_hash(&staging, &cfg);
    wait_until("first notice", || told(&consumer) == [old.clone()]).await;

    // The synchronization works and the database refuses.
    let mut conn = sqlx::PgConnection::connect_with(&database.options().unwrap())
        .await
        .unwrap();
    sqlx::query("ALTER TABLE public.sirius_master_documents ADD CONSTRAINT sirius_retry_fixture_reject CHECK (name <> 'MasterFixture.json') NOT VALID").execute(&mut conn).await.unwrap();
    let (mut next, decoder, _) = master_fixture();
    next.version = format!("retry-next-{}", uuid::Uuid::new_v4().simple());
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    import_directory(&input, &source, &decoder).unwrap();
    owner.refresh();
    let failed = registry_owner_wait(&owner, "failed").await;
    assert_eq!(failed["error_code"], "database_publish_failed");
    let staged = staged_hash(&staging, &cfg);
    assert_ne!(staged, old);
    assert_eq!(failed["publication"]["content_sha256"], old);

    server.abort();
    sqlx::query(
        "ALTER TABLE public.sirius_master_documents DROP CONSTRAINT sirius_retry_fixture_reject",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    // A minute passes, but not while a request is under way, which would run into its deadline.
    let mut skipped = 0;
    let retried = async {
        while owner.status()["error_code"] == "database_publish_failed" {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::time::resume();
            skipped += 1;
            sleep(Duration::from_millis(5)).await;
        }
    };
    retried.await;
    assert!((59..=62).contains(&skipped), "{skipped}");
    wait_until("second notice", || {
        told(&consumer) == [old.clone(), staged.clone()]
    })
    .await;
    let status = registry_owner_wait(&owner, "failed").await;
    // The source is still down, and the last pass in which everything worked was the first one.
    assert_eq!(status["error_code"], "owner_sync_failed");
    assert_eq!(status["last_success"], first["last_success"]);
    assert_eq!(status["publication"]["content_sha256"], staged);
    assert_eq!(status["publication"]["consecutive_failures"], 0);
    stop.send(true).unwrap();
    for worker in workers {
        worker.await.unwrap();
    }
}
