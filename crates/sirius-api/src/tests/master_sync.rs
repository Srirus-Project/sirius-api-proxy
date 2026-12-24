//! Synchronization and hints between two API services.

use super::support::{
    api_region, config, fixture, idle_region, master_fixture, master_snapshot_directories,
    master_sync_config, peer_http_server, publication_hub, region_notifier, region_syncer,
    registry_fixture, registry_scope, retention_imports, retention_prune, syncer,
};
use axum::http::Request;
use serde_json::{json, Value};
use sirius_core::{digest::digest, region::Region};
use sirius_master::{import, published, retention::Retention, store};
use sirius_master_pipeline::sync;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;

#[tokio::test]
async fn master_sync_installs_reuses_verifies_and_repairs_without_game_credentials() {
    let (_owner_root, input, output, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(output.clone());
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = calls.clone();
    let app = api_region(&game, cfg)
        .router("owner-read", "owner-admin")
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
    let hub = publication_hub(&cfg);
    let sync = region_syncer(&cfg, hub.clone());
    let first = sync.update_once().await.unwrap();
    assert_eq!(first["action"], "updated");
    assert_eq!(first["downloaded_files"], 1);
    let installed = store::read_current(
        cfg.master_directory.as_ref().unwrap(),
        Some("MasterFixture"),
    )
    .unwrap();
    assert_eq!(
        installed.bytes,
        include_bytes!("../../../../tests/fixtures/master-synthetic.json")
    );
    calls.lock().unwrap().clear();
    assert_eq!(sync.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(calls.lock().unwrap().len(), 1);
    let root = cfg.master_directory.as_ref().unwrap();
    let current = store::current_snapshot(root).unwrap();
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
    import::import_directory(&input, &output, &decoder).unwrap();
    calls.lock().unwrap().clear();
    let update = sync.update_once().await.unwrap();
    assert_eq!(update["receipt"]["version"], "fixture-v2");
    assert_eq!(update["downloaded_files"], 0);
    assert_eq!(update["reused_files"], 1);
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert!(root.join(current).exists());
    assert_eq!(hub.update_status()["mode"], "sync");
    assert!(game.received.lock().unwrap().is_empty());
    // A consumer can itself publish the same canonical content under its own snapshot UUID.
    let local: published::PublishedManifest = serde_json::from_slice(
        &published::manifest(root, None, registry_scope())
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
        import::import_directory(&input, &output, &decoder).unwrap();
        let game = fixture(vec![]).await;
        let mut owner = config();
        owner.master_directory = Some(output.clone());
        if wrong_scope {
            owner.game.environment = "review".into();
        }
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = seen.clone();
        let app = api_region(&game, owner)
            .router("owner-read", "admin")
            .layer(axum::middleware::from_fn(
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
                            import::import_directory(&input, &output, &decoder).unwrap();
                        }
                        next.run(request).await
                    }
                },
            ));
        let (origin, server) = peer_http_server(app).await;
        let cfg = master_sync_config(origin, consumer.clone());
        let sync = region_syncer(&cfg, publication_hub(&cfg));
        let error = sync.update_once().await.unwrap_err();
        if wrong_scope {
            assert!(matches!(error, sync::Error::Integrity));
            assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 1);
        } else {
            assert!(matches!(error, sync::Error::Changed));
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
    let app = api_region(&game, owner)
        .router("owner-read", "admin")
        .layer(axum::middleware::from_fn(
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
        ));
    let (origin, server) = peer_http_server(app).await;
    let root = tempfile::tempdir().unwrap();
    let output = root.path().join("consumer");
    let cfg = master_sync_config(origin, output.clone());
    let sync = region_syncer(&cfg, publication_hub(&cfg));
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
        Err(sync::Error::Integrity)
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
    let (origin, server) =
        peer_http_server(api_region(&game, owner_config).router("owner-read", "owner-admin")).await;
    let consumer = tempfile::tempdir().unwrap();
    let mut cfg = master_sync_config(origin, consumer.path().join("master"));
    cfg.master_sync.as_mut().unwrap().interval_seconds = 86400;
    let front = idle_region(&cfg);
    let hub = front.hub.clone();
    let app = front.router("api", "internal");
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
    let disabled = idle_region(&config()).router("api", "internal");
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
    tokio::time::timeout(Duration::from_secs(1), hub.sync_requested())
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), hub.sync_requested())
            .await
            .is_err()
    );
    let sync = region_syncer(&cfg, hub.clone());
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(sync.run(receiver));
    tokio::time::timeout(Duration::from_secs(5), async {
        while hub.update_status()["status"] != "ready" {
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
    import::import_directory(&input, &output, &decoder).unwrap();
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
            let current = published::manifest(local, None, registry_scope()).unwrap();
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
    let owner = idle_region(&owner_cfg);
    let (origin, owner_server) = peer_http_server(owner.router("owner-read", "owner-admin")).await;
    let consumer_root = tempfile::tempdir().unwrap();
    let mut cfg = master_sync_config(origin, consumer_root.path().join("master"));
    cfg.master_sync.as_mut().unwrap().interval_seconds = 86400;
    let consumer = idle_region(&cfg);
    let (origin, consumer_server) =
        peer_http_server(consumer.router("consumer-read", "consumer-admin")).await;
    let syncer = region_syncer(&cfg, consumer.hub.clone());
    let mut notifier = region_notifier(&owner_cfg, origin, owner.hub.clone());
    // Exercise actual receiver acceptance and sender deduplication before worker start.
    assert_eq!(notifier.reconcile().await.unwrap(), 1);
    assert_eq!(notifier.reconcile().await.unwrap(), 0);
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let sync_task = tokio::spawn(syncer.run(receiver.clone()));
    tokio::time::timeout(Duration::from_secs(5), async {
        while consumer.hub.update_status()["status"] != "ready" {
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
    import::import_directory(&input, &output, &decoder).unwrap();
    owner
        .hub
        .record_update(json!({"status":"ready","result":{"action":"updated"}}));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = published::manifest(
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
async fn master_sync_prunes_owner_and_consumer_independently() {
    let (_owner_root, input, owner, _) = registry_fixture();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    cfg.master_directory = Some(owner.clone());
    let app = api_region(&game, cfg).router("owner-read", "owner-admin");
    let (origin, server) = peer_http_server(app).await;
    let consumers = tempfile::tempdir().unwrap();
    let policy = master_sync_config(origin, consumers.path().join("unused"))
        .master_sync
        .unwrap();
    let pruning_dir = consumers.path().join("pruning");
    let keeping_dir = consumers.path().join("keeping");
    let pruning = syncer(
        policy.clone(),
        pruning_dir.clone(),
        Some(Retention { keep_snapshots: 2 }),
        None,
    );
    let keeping = syncer(policy, keeping_dir.clone(), None, None);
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
    let replaced = store::current_snapshot(&owner).unwrap();
    retention_imports(&input, &owner, 1);
    assert_eq!(retention_prune(&owner, 2), 1);
    let table_sha = digest(include_bytes!(
        "../../../../tests/fixtures/master-synthetic.json"
    ));
    assert!(published::table(&owner, Region::Jp, &replaced, "MasterFixture", &table_sha).is_ok());
    let synced = pruning.update_once().await.unwrap();
    assert_eq!(synced["action"], "updated");
    assert_eq!(synced["pruned_snapshots"], 1);
    assert_eq!(master_snapshot_directories(&pruning_dir).len(), 2);
    server.abort();
}
