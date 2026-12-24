//! The worker that announces the installed snapshot.

use super::support::hub;
use crate::{
    notify::{Config, Settings, Worker},
    reconciler::PublicationStage,
};
use sirius_master::fixtures::{registry_fixture, registry_scope};
use sirius_testkit::{capture::lines, env::TempEnv, http::peer_http_server};
use std::{path::Path, sync::Arc, time::Duration};

fn notification_policy(origin: String) -> Config {
    let token = TempEnv::new("SIRIUS_NOTIFY_TEST", "consumer-admin").keep();
    crate::fixtures::notification_policy(origin, token)
}
fn worker(policy: &Config, snapshots: &Path) -> Worker {
    let settings = Settings {
        tokens: policy.tokens().unwrap(),
        policy: policy.clone(),
        scope: registry_scope(),
        directory: snapshots.into(),
    };
    Worker::new(settings, hub()).unwrap()
}

#[tokio::test]
async fn master_notification_worker_retries_failed_targets_without_rolling_back_or_resending_success(
) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let (_root, _, output, _) = registry_fixture();
    let before = std::fs::read(output.join("CURRENT")).unwrap();
    let failures = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let failures = failures.clone();
        let calls = calls.clone();
        move || {
            let failures = failures.clone();
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if failures.load(Ordering::SeqCst) {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                } else {
                    (
                        axum::http::StatusCode::ACCEPTED,
                        "{\"status\":\"accepted\"}",
                    )
                }
            }
        }
    });
    let (origin, bad_server) = peer_http_server(app).await;
    let good_calls = Arc::new(AtomicUsize::new(0));
    let (good_origin, good_server) = peer_http_server(axum::Router::new().fallback({
        let count = good_calls.clone();
        move || {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                (
                    axum::http::StatusCode::ACCEPTED,
                    "{\"status\":\"accepted\"}",
                )
            }
        }
    }))
    .await;
    let mut policy = notification_policy(origin);
    let mut good = policy.targets[0].clone();
    good.name = "healthy".into();
    good.origin = good_origin;
    policy.targets.push(good);
    let mut notifier = worker(&policy, &output);
    assert!(notifier.reconcile().await.is_err());
    assert_eq!(good_calls.load(Ordering::SeqCst), 1);
    failures.store(false, Ordering::SeqCst);
    assert_eq!(notifier.reconcile().await.unwrap(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(good_calls.load(Ordering::SeqCst), 1);
    assert_eq!(notifier.reconcile().await.unwrap(), 0);
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), before);
    // Startup reconciliation and timed retry work without an in-memory signal.
    failures.store(true, Ordering::SeqCst);
    policy.interval_seconds = 10;
    let fresh = worker(&policy, &output);
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(fresh.run(rx));
    tokio::time::timeout(Duration::from_secs(3), async {
        while good_calls.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    failures.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(12), async {
        while calls.load(Ordering::SeqCst) < 4 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(good_calls.load(Ordering::SeqCst), 2);
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    bad_server.abort();
    good_server.abort();
}

#[tokio::test]
async fn an_incomplete_reconciliation_is_logged_with_its_code() {
    let (_root, _, output, _) = registry_fixture();
    let refusing = axum::Router::new();
    let (origin, server) = peer_http_server(refusing).await;
    let policy = notification_policy(origin);
    let line = |code: &str| {
        format!(
            r#"WARN sirius_master_pipeline::notify::worker: Master notification reconciliation incomplete; retrying on next interval error_code="{code}""#
        )
    };
    let mut notifier = worker(&policy, &output);
    let refused = lines(async { notifier.pass().await }).await;
    assert_eq!(refused.last(), Some(&line("delivery_incomplete")));
    std::fs::remove_file(output.join("CURRENT")).unwrap();
    let unreadable = lines(async { notifier.pass().await }).await;
    assert_eq!(unreadable, [line("snapshot")]);
    server.abort();
}

#[tokio::test]
async fn master_notification_shutdown_cancels_active_delivery_without_publication_changes() {
    let (_root, _, output, _) = registry_fixture();
    let before = std::fs::read(output.join("CURRENT")).unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let app = axum::Router::new().fallback({
        let entered = entered.clone();
        move || {
            let entered = entered.clone();
            async move {
                entered.notify_one();
                std::future::pending::<axum::http::StatusCode>().await
            }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let mut policy = notification_policy(origin);
    policy.request_timeout_ms = 30_000;
    let worker = worker(&policy, &output);
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(rx));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), before);
    server.abort();
}
