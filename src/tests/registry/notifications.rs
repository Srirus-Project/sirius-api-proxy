//! Update hints sent by the registry.

use super::registry_owner_wait;
use crate::tests::support::{
    master_database_config, master_fixture, notification_policy, peer_http_server,
    registry_fixture, registry_owner_config, served_hash, standalone_registry_config,
    POSTGRES_TEST_LOCK,
};
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// Records accepted update hints; `fail` rejects deliveries without recording them.
fn registry_hint_recorder(
    fail: Arc<std::sync::atomic::AtomicBool>,
) -> (axum::Router, Arc<Mutex<Vec<String>>>) {
    let hints = Arc::new(Mutex::new(Vec::new()));
    let seen = hints.clone();
    let app = axum::Router::new().fallback(move |body: axum::body::Bytes| {
        let seen = seen.clone();
        let fail = fail.clone();
        async move {
            if fail.load(std::sync::atomic::Ordering::SeqCst) {
                return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down");
            }
            let hint: crate::master_sync::UpdateHint = serde_json::from_slice(&body).unwrap();
            seen.lock().unwrap().push(hint.content_sha256);
            (
                axum::http::StatusCode::ACCEPTED,
                "{\"status\":\"accepted\"}",
            )
        }
    });
    (app, hints)
}

#[tokio::test]
async fn registry_notifications_retry_only_failed_targets_and_require_served_state() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_root, _input, source, _) = registry_fixture();
    let healthy = Arc::new(AtomicBool::new(false));
    let failing = Arc::new(AtomicBool::new(true));
    let (app, accepted) = registry_hint_recorder(healthy);
    let (healthy_origin, healthy_server) = peer_http_server(app).await;
    let (app, retried) = registry_hint_recorder(failing.clone());
    let (failing_origin, failing_server) = peer_http_server(app).await;
    let mut policy = notification_policy(healthy_origin);
    let mut second = notification_policy(failing_origin).targets.remove(0);
    second.name = "failing".into();
    policy.targets.push(second);
    // Without an owner the registry still announces externally written state.
    let mut cfg = standalone_registry_config(source.clone());
    cfg.notify = Some(policy);
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let mut notifier = cfg.prepare().unwrap().notifier.unwrap();
    assert_eq!(notifier.reconcile().await, Err("delivery_incomplete"));
    failing.store(false, Ordering::SeqCst);
    assert_eq!(notifier.reconcile().await, Ok(1));
    assert_eq!(notifier.reconcile().await, Ok(0));
    let hash = served_hash(&source);
    assert_eq!(*accepted.lock().unwrap(), vec![hash.clone()]);
    assert_eq!(*retried.lock().unwrap(), vec![hash]);
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    // Missing served state is reported and transmits nothing.
    let empty = tempfile::tempdir().unwrap();
    let mut cfg = standalone_registry_config(empty.path().join("master"));
    // Never contacted: the notifier must stop before any delivery.
    cfg.notify = Some(notification_policy("http://127.0.0.1:1".into()));
    let mut unavailable = cfg.prepare().unwrap().notifier.unwrap();
    assert_eq!(
        unavailable.reconcile().await,
        Err("served_state_unavailable")
    );
    assert_eq!(retried.lock().unwrap().len(), 1);
    healthy_server.abort();
    failing_server.abort();
}

#[tokio::test]
async fn registry_notification_shutdown_cancels_stalled_delivery() {
    let (_root, _input, source, _) = registry_fixture();
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let app = axum::Router::new().fallback(move || {
        let signal = signal.clone();
        async move {
            signal.notify_one();
            std::future::pending::<&'static str>().await
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let mut policy = notification_policy(origin);
    policy.request_timeout_ms = 30_000;
    let mut cfg = standalone_registry_config(source.clone());
    cfg.notify = Some(policy);
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let notifier = cfg.prepare().unwrap().notifier.unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(notifier.run(receiver));
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    server.abort();
}

#[test]
fn registry_notification_credentials_are_separate_and_policy_is_bounded() {
    let (_root, _input, source, _) = registry_fixture();
    let mut cfg = registry_owner_config("https://owner.example.invalid".into(), source);
    cfg.owner.as_mut().unwrap().source = None;
    cfg.notify = Some(notification_policy(
        "https://consumer.example.invalid".into(),
    ));
    assert!(cfg.prepare().unwrap().notifier.is_some());
    let target_env = cfg.notify.as_ref().unwrap().targets[0].token_env.clone();
    for reused in ["registry-read", "registry-admin"] {
        std::env::set_var(&target_env, reused);
        assert!(cfg.prepare().is_err(), "{reused} must be rejected");
    }
    let mut with_source = registry_owner_config(
        "https://owner.example.invalid".into(),
        std::path::PathBuf::from("unused"),
    );
    with_source.notify = cfg.notify.clone();
    std::env::set_var(&target_env, "owner-read");
    assert!(with_source.prepare().is_err());
    std::env::set_var(&target_env, "consumer-admin");
    for change in [
        |p: &mut crate::master_notify::Config| p.interval_seconds = 9,
        |p: &mut crate::master_notify::Config| p.request_timeout_ms = 30_001,
        |p: &mut crate::master_notify::Config| p.targets.clear(),
        |p: &mut crate::master_notify::Config| {
            p.targets[0].origin = "ftp://consumer.example.invalid".into()
        },
        |p: &mut crate::master_notify::Config| {
            let copy = p.targets[0].clone();
            p.targets.push(copy)
        },
    ] {
        let mut bad = cfg.clone();
        change(bad.notify.as_mut().unwrap());
        assert!(bad.prepare().is_err());
    }
    let parsed: Result<crate::registry_service::Config, _> = yaml_serde::from_str(
        "listen: 127.0.0.1:0\ntoken_env: X\nscope: {region: jp, environment: production, platform: android}\nbackend: {kind: files, directory: m}\nnotify: {targets: [], unknown: 1}\n",
    );
    assert!(parsed.is_err());
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn registry_notifications_never_announce_unpublished_database_content() {
    use std::sync::atomic::AtomicBool;
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use crate::registry_service as service;
    use sqlx::Connection;
    let (_root, input, source, _) = registry_fixture();
    let mut upstream = standalone_registry_config(source.clone());
    upstream.scope.environment = format!("notify-{}", uuid::Uuid::new_v4().simple());
    let (origin, server) = peer_http_server(upstream.prepare().unwrap().router).await;
    let (app, hints) = registry_hint_recorder(Arc::new(AtomicBool::new(false)));
    let (consumer, consumer_server) = peer_http_server(app).await;
    let local = tempfile::tempdir().unwrap();
    let output = local.path().join("master");
    let mut cfg = registry_owner_config(origin, output.clone());
    cfg.scope = upstream.scope.clone();
    let mut database = master_database_config();
    database.port = std::env::var("SIRIUS_TEST_POSTGRES_PORT")
        .unwrap()
        .parse()
        .unwrap();
    cfg.backend = service::Backend::Postgres {
        connection: database.clone(),
    };
    cfg.owner.as_mut().unwrap().staging_directory = Some(output.clone());
    cfg.notify = Some(notification_policy(consumer));
    let prepared = cfg.prepare().unwrap();
    let worker = prepared.owner.unwrap();
    let mut notifier = prepared.notifier.unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.clone().run(receiver));
    let first = registry_owner_wait(&worker, "ready").await;
    let old = first["last_success"]["receipt"]["database"]["content_sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(notifier.reconcile().await, Ok(1));
    let mut conn = sqlx::PgConnection::connect_with(&database.options().unwrap())
        .await
        .unwrap();
    sqlx::query("ALTER TABLE public.sirius_master_documents ADD CONSTRAINT sirius_notify_fixture_reject CHECK (name <> 'MasterFixture.json') NOT VALID").execute(&mut conn).await.unwrap();
    let (mut next, decoder, _) = master_fixture();
    next.version = format!("notify-next-{}", uuid::Uuid::new_v4().simple());
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &source, &decoder).unwrap();
    worker.refresh();
    let failed = registry_owner_wait(&worker, "failed").await;
    assert_eq!(failed["error_code"], "database_publish_failed");
    let staged: Value = serde_json::from_slice(
        &crate::master_registry::manifest(&output, None, cfg.scope.clone())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let staged = staged["content_sha256"].as_str().unwrap().to_owned();
    assert_ne!(staged, old);
    // The staged snapshot is verified locally but not served, so it is not announced.
    assert_eq!(notifier.reconcile().await, Ok(0));
    assert_eq!(*hints.lock().unwrap(), vec![old.clone()]);
    sqlx::query(
        "ALTER TABLE public.sirius_master_documents DROP CONSTRAINT sirius_notify_fixture_reject",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    worker.refresh();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = worker.status().await;
            if status["status"] == "ready"
                && status["last_success"]["receipt"]["database"]["content_sha256"]
                    == staged.as_str()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(notifier.reconcile().await, Ok(1));
    assert_eq!(*hints.lock().unwrap(), vec![old, staged]);
    shutdown.send(true).unwrap();
    task.await.unwrap();
    server.abort();
    consumer_server.abort();
}
