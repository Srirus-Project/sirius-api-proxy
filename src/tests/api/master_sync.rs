//! Synchronization and hints between two API services.

use crate::{
    api,
    client::GameClient,
    tests::support::{
        cdn_fixture, cdn_reply, client, config, fixture, git_output, master_fixture,
        master_snapshot_directories, master_sync_config, notification_policy, peer_http_server,
        registry_fixture, registry_scope, remote_master_config, remote_master_manifest,
        retention_imports, retention_prune, Reply,
    },
};
use hyper::Request;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;

#[tokio::test]
async fn master_scheduler_runs_checks_then_stops_without_overlapping_writers() {
    use crate::master_update::MasterUpdater;
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let game = fixture(vec![Reply::version(), Reply::version(), Reply::version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = client(&game, cfg.clone());
    let mut updater = MasterUpdater::new(&cfg, c.clone()).unwrap();
    MasterUpdater::test_timing(
        &mut updater,
        Duration::from_secs(5),
        Duration::from_millis(100),
    );
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(updater.run(receiver));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if c.master_update_status().await["result"]["action"] == "unchanged" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(game.received.lock().unwrap().len(), 3);
    assert_eq!(cdn.received.lock().unwrap().len(), 2);
    assert!(crate::master::WriterLock::acquire(root.path()).is_ok());
    let app = api::router(c, "api".into(), "internal".into());
    for (token, status) in [("api", 401), ("internal", 200)] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/internal/v1/master-data/updater")
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
    }
}

#[tokio::test]
async fn master_sync_installs_reuses_verifies_and_repairs_without_game_credentials() {
    let (_owner_root, input, output, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = calls.clone();
    let app = api::router(
        client(&game, cfg),
        "owner-read".into(),
        "owner-admin".into(),
    )
    .layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let seen = seen.clone();
            async move {
                assert_eq!(request.headers()["authorization"], "Bearer owner-read");
                seen.lock().unwrap().push(request.uri().path().to_owned());
                next.run(request).await
            }
        },
    ));
    let (origin, server) = peer_http_server(app).await;
    let consumer = tempfile::tempdir().unwrap();
    let cfg = master_sync_config(origin, consumer.path().join("master"));
    let front = GameClient::new(cfg.clone()).unwrap();
    let sync = crate::master_sync::Syncer::new(&cfg, front.clone()).unwrap();
    let first = sync.update_once().await.unwrap();
    assert_eq!(first["action"], "updated");
    assert_eq!(first["downloaded_files"], 1);
    let installed = crate::master::read_current(
        cfg.master_directory.as_ref().unwrap(),
        Some("MasterFixture"),
    )
    .unwrap();
    assert_eq!(
        installed.bytes,
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    calls.lock().unwrap().clear();
    assert_eq!(sync.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(calls.lock().unwrap().len(), 1);
    let root = cfg.master_directory.as_ref().unwrap();
    let current = crate::master_registry::current_snapshot(root).unwrap();
    std::fs::write(root.join(&current).join("MasterFixture.json"), b"[]").unwrap();
    let repair = sync.update_once().await.unwrap();
    assert_eq!(repair["downloaded_files"], 1);
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "fixture-v2".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &output, &decoder).unwrap();
    calls.lock().unwrap().clear();
    let update = sync.update_once().await.unwrap();
    assert_eq!(update["receipt"]["version"], "fixture-v2");
    assert_eq!(update["downloaded_files"], 0);
    assert_eq!(update["reused_files"], 1);
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert!(root.join(current).exists());
    assert_eq!(front.master_update_status().await["mode"], "sync");
    assert!(game.received.lock().unwrap().is_empty());
    // A consumer can itself publish the same canonical content under its own snapshot UUID.
    let local: crate::master_registry::PublishedManifest = serde_json::from_slice(
        &crate::master_registry::manifest(root, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(local.content_sha256, update["content_sha256"]);
    server.abort();
}

#[tokio::test]
async fn master_sync_rejects_wrong_scope_and_late_owner_change_preserving_installed_snapshot() {
    for wrong_scope in [true, false] {
        let (_owner_root, input, output, _) = registry_fixture();
        let (_consumer_root, _consumer_input, consumer, _) = registry_fixture();
        let pointer = std::fs::read(consumer.join("CURRENT")).unwrap();
        let (mut initial, decoder, _) = master_fixture();
        initial.version = "fixture-owner-v2".into();
        std::fs::write(
            input.join("MasterManifest.json"),
            serde_json::to_vec(&initial).unwrap(),
        )
        .unwrap();
        crate::master::import_directory(&input, &output, &decoder).unwrap();
        let game = fixture(vec![]).await;
        let mut owner = config();
        owner.master_directory = Some(output.clone());
        if wrong_scope {
            owner.environment = "review".into();
        }
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = seen.clone();
        let app = api::router(client(&game, owner), "owner-read".into(), "admin".into()).layer(
            axum::middleware::from_fn(
                move |request: axum::extract::Request, next: axum::middleware::Next| {
                    let count = count.clone();
                    let input = input.clone();
                    let output = output.clone();
                    async move {
                        if request.uri().path().ends_with("/manifest")
                            && count.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1
                            && !wrong_scope
                        {
                            let (mut manifest, decoder, _) = master_fixture();
                            manifest.version = "fixture-owner-v3".into();
                            std::fs::write(
                                input.join("MasterManifest.json"),
                                serde_json::to_vec(&manifest).unwrap(),
                            )
                            .unwrap();
                            crate::master::import_directory(&input, &output, &decoder).unwrap();
                        }
                        next.run(request).await
                    }
                },
            ),
        );
        let (origin, server) = peer_http_server(app).await;
        let cfg = master_sync_config(origin, consumer.clone());
        let sync =
            crate::master_sync::Syncer::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
        let error = sync.update_once().await.unwrap_err();
        if wrong_scope {
            assert!(matches!(error, crate::master_sync::Error::Integrity));
            assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 1);
        } else {
            assert!(matches!(error, crate::master_sync::Error::Changed));
        }
        assert_eq!(std::fs::read(consumer.join("CURRENT")).unwrap(), pointer);
        assert!(!std::fs::read_dir(&consumer).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".master-sync-")));
        server.abort();
    }
}

#[tokio::test]
async fn master_sync_shutdown_and_corrupted_download_never_publish_and_writer_recovers() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_owner_root, _input, output, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut owner = config();
    owner.master_directory = Some(output);
    let mode = Arc::new(AtomicUsize::new(1));
    let seen = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (flag, count, blocked) = (mode.clone(), seen.clone(), gate.clone());
    let app = api::router(client(&game, owner), "owner-read".into(), "admin".into()).layer(
        axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let flag = flag.clone();
                let count = count.clone();
                let blocked = blocked.clone();
                async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    if flag.load(Ordering::Relaxed) == 1 {
                        let _permit = blocked.acquire().await.unwrap();
                    }
                    if flag.load(Ordering::Relaxed) == 2
                        && request.uri().path().contains("/tables/")
                    {
                        return axum::response::Response::builder()
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from("[]"))
                            .unwrap();
                    }
                    next.run(request).await
                }
            },
        ),
    );
    let (origin, server) = peer_http_server(app).await;
    let root = tempfile::tempdir().unwrap();
    let output = root.path().join("consumer");
    let cfg = master_sync_config(origin, output.clone());
    let sync =
        crate::master_sync::Syncer::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(sync.clone().run(receiver));
    tokio::time::timeout(Duration::from_secs(2), async {
        while seen.load(Ordering::Relaxed) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(!output.join("CURRENT").exists());
    mode.store(2, Ordering::Relaxed);
    gate.add_permits(1);
    assert!(matches!(
        sync.update_once().await,
        Err(crate::master_sync::Error::Integrity)
    ));
    assert!(!output.join("CURRENT").exists());
    mode.store(0, Ordering::Relaxed);
    assert_eq!(sync.update_once().await.unwrap()["action"], "updated");
    server.abort();
}

#[tokio::test]
async fn master_sync_notifications_are_scoped_coalesced_and_fetch_verified_owner_state() {
    let (_owner_root, input, output, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut owner_config = config();
    owner_config.master_directory = Some(output.clone());
    let (origin, server) = peer_http_server(api::router(
        client(&game, owner_config),
        "owner-read".into(),
        "owner-admin".into(),
    ))
    .await;
    let consumer = tempfile::tempdir().unwrap();
    let mut cfg = master_sync_config(origin, consumer.path().join("master"));
    cfg.master_sync.as_mut().unwrap().interval_seconds = 86400;
    let front = GameClient::new(cfg.clone()).unwrap();
    let app = api::router(front.clone(), "api".into(), "internal".into());
    let hint = json!({"scope":registry_scope(),"content_sha256":"0".repeat(64)});
    let request = |token: &str, value: &Value| {
        Request::post("/internal/v1/master-data/sync")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(serde_json::to_vec(value).unwrap()))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(request("api", &hint))
            .await
            .unwrap()
            .status(),
        401
    );
    for field in ["region", "environment", "platform"] {
        let mut wrong = hint.clone();
        wrong["scope"][field] = json!(match field {
            "region" => "hk",
            "environment" => "review",
            _ => "Android",
        });
        assert_eq!(
            app.clone()
                .oneshot(request("internal", &wrong))
                .await
                .unwrap()
                .status(),
            400
        );
    }
    let mut wrong = hint.clone();
    wrong["content_sha256"] = json!("bad");
    assert_eq!(
        app.clone()
            .oneshot(request("internal", &wrong))
            .await
            .unwrap()
            .status(),
        400
    );
    let mut wrong = hint.clone();
    wrong["origin"] = json!("https://untrusted.invalid");
    assert_eq!(
        app.clone()
            .oneshot(request("internal", &wrong))
            .await
            .unwrap()
            .status(),
        422
    );
    let mut huge = hint.clone();
    huge["content_sha256"] = json!("a".repeat(5000));
    assert_eq!(
        app.clone()
            .oneshot(request("internal", &huge))
            .await
            .unwrap()
            .status(),
        413
    );
    let disabled = api::router(
        GameClient::new(config()).unwrap(),
        "api".into(),
        "internal".into(),
    );
    assert_eq!(
        disabled
            .oneshot(request("internal", &hint))
            .await
            .unwrap()
            .status(),
        503
    );
    for _ in 0..32 {
        assert_eq!(
            app.clone()
                .oneshot(request("internal", &hint))
                .await
                .unwrap()
                .status(),
            202
        );
    }
    tokio::time::timeout(Duration::from_secs(1), front.master_sync_notified())
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), front.master_sync_notified())
            .await
            .is_err()
    );
    let sync = crate::master_sync::Syncer::new(&cfg, front.clone()).unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(sync.run(receiver));
    tokio::time::timeout(Duration::from_secs(5), async {
        while front.master_update_status().await["status"] != "ready" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "notified-version".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &output, &decoder).unwrap();
    // The intentionally stale digest is only a hint, never an instruction to install content.
    assert_eq!(
        app.oneshot(request("internal", &hint))
            .await
            .unwrap()
            .status(),
        202
    );
    let local = cfg.master_directory.as_ref().unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = crate::master_registry::manifest(local, None, registry_scope()).unwrap();
            let value: Value = serde_json::from_slice(&current.bytes).unwrap();
            if value["version"] == "notified-version" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(game.received.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn master_notification_worker_wakes_verified_consumer_after_publication() {
    let (_root, input, output, _) = registry_fixture();
    let mut owner_cfg = config();
    owner_cfg.master_directory = Some(output.clone());
    let owner = GameClient::new(owner_cfg.clone()).unwrap();
    let (origin, owner_server) = peer_http_server(api::router(
        owner.clone(),
        "owner-read".into(),
        "owner-admin".into(),
    ))
    .await;
    let consumer_root = tempfile::tempdir().unwrap();
    let mut cfg = master_sync_config(origin, consumer_root.path().join("master"));
    cfg.master_sync.as_mut().unwrap().interval_seconds = 86400;
    let consumer = GameClient::new(cfg.clone()).unwrap();
    let (origin, consumer_server) = peer_http_server(api::router(
        consumer.clone(),
        "consumer-read".into(),
        "consumer-admin".into(),
    ))
    .await;
    owner_cfg.master_notify = Some(notification_policy(origin));
    let syncer = crate::master_sync::Syncer::new(&cfg, consumer.clone()).unwrap();
    let mut notifier = crate::master_notify::Worker::new(&owner_cfg, owner.clone()).unwrap();
    // Exercise actual receiver acceptance and sender deduplication before worker start.
    assert_eq!(notifier.reconcile().await.unwrap(), 1);
    assert_eq!(notifier.reconcile().await.unwrap(), 0);
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let sync_task = tokio::spawn(syncer.run(receiver.clone()));
    tokio::time::timeout(Duration::from_secs(5), async {
        while consumer.master_update_status().await["status"] != "ready" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let notify_task = tokio::spawn(notifier.run(receiver));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "automatic-notification".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    crate::master::import_directory(&input, &output, &decoder).unwrap();
    owner
        .record_master_update(json!({"status":"ready","result":{"action":"updated"}}))
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = crate::master_registry::manifest(
                cfg.master_directory.as_ref().unwrap(),
                None,
                registry_scope(),
            )
            .unwrap();
            let value: Value = serde_json::from_slice(&current.bytes).unwrap();
            if value["version"] == "automatic-notification" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    for task in [notify_task, sync_task] {
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
    owner_server.abort();
    consumer_server.abort();
}

#[tokio::test]
async fn master_sync_propagates_owner_asset_version_without_redownloading_tables() {
    let (_owner_root, _, output, _) = registry_fixture();
    let owner_game = fixture(vec![]).await;
    let mut owner_cfg = config();
    owner_cfg.master_directory = Some(output.clone());
    let app = api::router(
        client(&owner_game, owner_cfg),
        "owner-read".into(),
        "owner-admin".into(),
    );
    let (origin, server) = peer_http_server(app).await;
    let consumer = tempfile::tempdir().unwrap();
    let cfg = master_sync_config(origin, consumer.path().join("master"));
    let consumer_root = cfg.master_directory.clone().unwrap();
    let sync =
        crate::master_sync::Syncer::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
    let installed = |root: &std::path::Path| -> crate::master_registry::PublishedManifest {
        serde_json::from_slice(
            &crate::master_registry::manifest(root, None, registry_scope())
                .unwrap()
                .bytes,
        )
        .unwrap()
    };
    let first = sync.update_once().await.unwrap();
    assert_eq!(first["action"], "updated");
    assert!(installed(&consumer_root).resource_version.is_none());
    // The owner records provenance for identical tables: consumers adopt it by local reuse.
    let (mut manifest, decoder, data) = master_fixture();
    let input = tempfile::tempdir().unwrap();
    manifest.version = "fixture-v1".into();
    std::fs::write(
        input.path().join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(input.path().join("MasterFixture.bin"), data).unwrap();
    crate::master::import_directory_with_resource_version(
        input.path(),
        &output,
        &decoder,
        Some("owner-asset-7"),
    )
    .unwrap();
    assert!(crate::master::import_directory_with_resource_version(
        input.path(),
        &output,
        &decoder,
        Some("../bad")
    )
    .is_err());
    let owner = installed(&output);
    assert_eq!(owner.resource_version.as_deref(), Some("owner-asset-7"));
    assert_eq!(owner.content_sha256, first["content_sha256"]);
    let adopted = sync.update_once().await.unwrap();
    assert_eq!(adopted["action"], "updated");
    assert_eq!(adopted["downloaded_files"], 0);
    assert_eq!(adopted["receipt"]["resource_version"], "owner-asset-7");
    assert_eq!(adopted["receipt"]["source"], "registry");
    let local = installed(&consumer_root);
    assert_eq!(local.resource_version.as_deref(), Some("owner-asset-7"));
    assert_eq!(local.content_sha256, owner.content_sha256);
    assert_eq!(sync.update_once().await.unwrap()["action"], "unchanged");
    // A consumer can publish the indented layout from the propagated provenance.
    let state = consumer.path().join("git");
    crate::master_git::commit_with_options(
        &consumer_root,
        &state,
        registry_scope(),
        &Default::default(),
        &crate::master_git::Options {
            layout: crate::master_git::Layout::IndentedRoot,
            branch: "main".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        git_output(
            &state.join("repository.git"),
            &["show", "main:version.json"]
        )
        .unwrap(),
        "{\n  \"dataVersion\": \"fixture-v1\",\n  \"assetVersion\": \"owner-asset-7\"\n}\n"
    );
    server.abort();
}

#[tokio::test]
async fn master_sync_prunes_owner_and_consumer_independently() {
    use crate::{master_registry as registry, master_sync::Syncer};
    let (_owner_root, input, owner, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(owner.clone());
    let app = api::router(
        client(&game, cfg),
        "owner-read".into(),
        "owner-admin".into(),
    );
    let (origin, server) = peer_http_server(app).await;
    let consumers = tempfile::tempdir().unwrap();
    let policy = master_sync_config(origin, consumers.path().join("unused"))
        .master_sync
        .unwrap();
    let pruning_dir = consumers.path().join("pruning");
    let keeping_dir = consumers.path().join("keeping");
    let pruning = Syncer::standalone(
        policy.clone(),
        registry_scope(),
        pruning_dir.clone(),
        Some(registry::Retention { keep_snapshots: 2 }),
    )
    .unwrap();
    let keeping = Syncer::standalone(policy, registry_scope(), keeping_dir.clone(), None).unwrap();
    let first = pruning.update_once().await.unwrap();
    assert_eq!(first["action"], "updated");
    assert_eq!(first["pruned_snapshots"], 0);
    assert!(keeping
        .update_once()
        .await
        .unwrap()
        .get("pruned_snapshots")
        .is_none());
    let mut last = Value::Null;
    for _ in 0..3 {
        retention_imports(&input, &owner, 1);
        last = pruning.update_once().await.unwrap();
        assert_eq!(last["action"], "updated");
        let kept = keeping.update_once().await.unwrap();
        assert_eq!(kept["action"], "updated");
        assert!(kept.get("pruned_snapshots").is_none());
    }
    assert_eq!(last["pruned_snapshots"], 1);
    assert_eq!(master_snapshot_directories(&pruning_dir).len(), 2);
    assert_eq!(master_snapshot_directories(&keeping_dir).len(), 4);
    assert_eq!(master_snapshot_directories(&owner).len(), 4);
    // The owner's own retention never reaches a consumer that keeps everything.
    assert_eq!(retention_prune(&owner, 2), 2);
    assert_eq!(keeping.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(master_snapshot_directories(&keeping_dir).len(), 4);
    // The snapshot a new owner publication replaced stays readable for pinned consumers.
    let replaced = registry::current_snapshot(&owner).unwrap();
    retention_imports(&input, &owner, 1);
    assert_eq!(retention_prune(&owner, 2), 1);
    let table_sha = registry::digest(include_bytes!(
        "../../../tests/fixtures/master-synthetic.json"
    ));
    assert!(registry::table(
        &owner,
        crate::region::Region::Jp,
        &replaced,
        "MasterFixture",
        &table_sha
    )
    .is_ok());
    let synced = pruning.update_once().await.unwrap();
    assert_eq!(synced["action"], "updated");
    assert_eq!(synced["pruned_snapshots"], 1);
    assert_eq!(master_snapshot_directories(&pruning_dir).len(), 2);
    server.abort();
}
