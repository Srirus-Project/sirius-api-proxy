//! Master data on its way through several services.

#[cfg(unix)]
use crate::{
    assembly::fixtures::region_git_worker,
    config::fixtures::{config, publication_hub, regional_config},
};
use crate::{
    assembly::{
        fixtures::{
            api_region, idle_region, master_updater, region_syncer, served_hash, standalone_syncer,
            try_served_hash,
        },
        prepare_registry,
    },
    config::fixtures::{
        global_master_config, master_sync_config, notification_policy, registry_owner_config,
        standalone_registry_config,
    },
};
use http_body_util::BodyExt;
use hyper::Request;
use serde_json::{json, Value};
use sirius_api::router;
use sirius_core::region::Region;
use sirius_master::fixtures::{
    global_scope, master_fixture, registry_fixture, registry_scope, remote_master_manifest,
};
use sirius_master_pipeline::notify;
#[cfg(unix)]
use sirius_master_pipeline::{fixtures::wait_git_status, git_stage};
use sirius_testkit::{
    cdn::{cdn_fixture, cdn_reply},
    game_server::fixture,
    git::{git_output, master_git_message},
    http::{get_json, peer_http_server},
    replies::global_version_reply,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;

#[cfg(unix)]
#[tokio::test]
async fn master_git_worker_publishes_on_start_and_update_with_independent_notification() {
    let (root, input, source, _) = registry_fixture();
    let mut cfg = regional_config(Region::Jp);
    cfg.listen = Some("127.0.0.1:0".parse().unwrap());
    cfg.master_directory = Some(source.clone());
    cfg.master_git = Some(git_stage::Config {
        layout: Default::default(),
        branch: sirius_master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 86400,
        timeout_seconds: 120,
        remote: None,
    });
    let prepared = crate::config::DeploymentConfig::Single(Box::new(cfg.clone()))
        .prepare()
        .unwrap();
    assert_eq!(prepared.workers.git_publishers.len(), 1);
    let region = idle_region(&cfg);
    let hub = region.hub.clone();
    let worker = region_git_worker(&cfg, hub.clone());
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(receiver));
    let first = wait_git_status(&hub, "ready", None).await;
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "worker-update".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    sirius_master::import::import_directory(&input, &source, &decoder).unwrap();
    hub.record_update(json!({"status":"ready","result":{"action":"updated"}}));
    tokio::time::timeout(Duration::from_secs(2), hub.installed_for_notices())
        .await
        .unwrap();
    let updated = wait_git_status(&hub, "ready", first["last_success"]["commit"].as_str()).await;
    assert_ne!(
        first["last_success"]["content_sha256"],
        updated["last_success"]["content_sha256"]
    );
    let router = region.router("read", "admin");
    for (token, expected) in [(None, 401), (Some("read"), 401), (Some("admin"), 200)] {
        let mut req = Request::builder().uri("/internal/v1/master-data/git");
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let response = router
            .clone()
            .oneshot(req.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
        if expected == 200 {
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let body = std::str::from_utf8(&body).unwrap();
            assert!(!body.contains(root.path().to_str().unwrap()));
            assert!(!body.contains("authorization"));
        }
    }
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hub.git_status()["status"], "stopped");
    assert_eq!(
        publication_hub(&config()).git_status()["status"],
        "disabled"
    );
}

async fn wait_served_hash(directory: &std::path::Path, hash: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while try_served_hash(directory).as_deref() != Some(hash) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn registry_notifications_wake_real_consumer_after_local_publication() {
    use axum::body::Body;
    let (_root, input, source, _) = registry_fixture();
    // Bind first: the consumer pulls from the registry and the registry notifies it.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let registry_origin = format!("http://{}", listener.local_addr().unwrap());
    let consumer_root = tempfile::tempdir().unwrap();
    let mut consumer_cfg = master_sync_config(registry_origin, consumer_root.path().join("master"));
    consumer_cfg.master_sync.as_mut().unwrap().interval_seconds = 86400;
    let consumer = idle_region(&consumer_cfg);
    let (consumer_origin, consumer_server) =
        peer_http_server(consumer.router("consumer-read", "consumer-admin")).await;
    let mut cfg = registry_owner_config("http://127.0.0.1:1".into(), source.clone());
    std::env::set_var(&cfg.token_env, "owner-read");
    cfg.owner.as_mut().unwrap().source = None;
    cfg.notify = Some(notification_policy(consumer_origin.clone()));
    let prepared = prepare_registry(&cfg).unwrap();
    let app = prepared.router.clone();
    let registry_server =
        tokio::spawn(async move { axum::serve(listener, prepared.router).await.unwrap() });
    let owner = prepared.owner.unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let syncer = region_syncer(&consumer_cfg, consumer.hub.clone());
    let tasks = [
        tokio::spawn(owner.clone().run(receiver.clone())),
        tokio::spawn(prepared.notifier.unwrap().run(receiver.clone())),
        tokio::spawn(syncer.run(receiver)),
    ];
    let status = |token: &'static str| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    Request::get("/internal/v1/master-data/notifications")
                        .header("authorization", format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let code = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 16384)
                .await
                .unwrap();
            (code, bytes)
        }
    };
    let wait_for = move |hash: String| async move {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let (_, bytes) = status("registry-admin").await;
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                if value["status"] == "ready" && value["content_sha256"] == hash.as_str() {
                    break value;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    };
    let first = wait_for(served_hash(&source)).await;
    assert_eq!(first["targets"][0]["name"], "consumer");
    wait_served_hash(
        consumer_cfg.master_directory.as_ref().unwrap(),
        first["content_sha256"].as_str().unwrap(),
    )
    .await;
    for token in ["owner-read", "consumer-admin", "wrong"] {
        assert_eq!(status(token).await.0, 401);
    }
    let text = String::from_utf8(status("registry-admin").await.1.to_vec()).unwrap();
    assert!(
        !text.contains("consumer-admin")
            && !text.contains(&consumer_origin)
            && !text.contains(&source.to_string_lossy().to_string())
    );
    // Neither the consumer's poll nor the notifier's retry interval can explain delivery.
    let (mut next, decoder, _) = master_fixture();
    next.version = "registry-notified".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    sirius_master::import::import_directory(&input, &source, &decoder).unwrap();
    let published = app
        .clone()
        .oneshot(
            Request::post("/internal/v1/master-data/publish")
                .header("authorization", "Bearer registry-admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(published.status(), 202);
    let hash = served_hash(&source);
    wait_for(hash.clone()).await;
    wait_served_hash(consumer_cfg.master_directory.as_ref().unwrap(), &hash).await;
    stop.send(true).unwrap();
    for task in tasks {
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
    let (_, bytes) = status("registry-admin").await;
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["status"],
        "stopped"
    );
    registry_server.abort();
    consumer_server.abort();
}

#[tokio::test]
async fn global_master_pipeline_installs_serves_publishes_and_syncs_per_region() {
    use sirius_master::{
        published::{self, PublishedManifest},
        store::read_current_in,
    };
    use sirius_master_git as master_git;
    use sirius_master_pipeline::sync;
    for (index, region) in [Region::Hk, Region::En, Region::Kr].into_iter().enumerate() {
        let n = region.name();
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("master");
        // Mock game (Global VERSION with body resourceVersion) and mock CDN without auth.
        let cdn = cdn_fixture(vec![
            cdn_reply(remote_master_manifest()),
            cdn_reply(master_fixture().2.to_vec()),
        ])
        .await;
        let game = fixture(vec![
            global_version_reply("master-fixture", "1.0.0.104"),
            global_version_reply("master-fixture", "1.0.0.104"),
            global_version_reply("master-fixture", "1.0.0.104"),
        ])
        .await;
        let cfg = global_master_config(region, &cdn.url, &directory);
        let c = api_region(&game, cfg.clone());
        let updater = master_updater(&cfg, &c).unwrap();
        let result = updater.update_once().await.unwrap();
        assert_eq!(result["action"], "updated", "{n}");
        assert_eq!(result["receipt"]["region"], n);
        assert_eq!(result["receipt"]["resource_version"], "1.0.0.104");
        assert_eq!(result["receipt"]["source"], "remote");
        assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
        {
            let seen = cdn.received.lock().unwrap();
            assert_eq!(
                seen.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                [
                    "/master/master-fixture/MasterManifest.json",
                    "/master/master-fixture/MasterFixture.bin"
                ]
            );
            assert!(seen
                .iter()
                .all(|(_, headers, _)| !headers.contains_key("authorization")));
        }
        assert_eq!(game.received.lock().unwrap()[0].1["x-platform"], "android");
        // Receipt and status carry the region; another region's view of the directory fails.
        let snapshot = std::fs::read_to_string(directory.join("CURRENT")).unwrap();
        let receipt: Value = serde_json::from_slice(
            &std::fs::read(directory.join(&snapshot).join("receipt.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(receipt["region"], n);
        let status: Value =
            serde_json::from_slice(&read_current_in(&directory, None, region).unwrap().bytes)
                .unwrap();
        assert_eq!(status["region"], n);
        assert_eq!(status["resource_version"], "1.0.0.104");
        assert!(read_current_in(&directory, None, Region::Jp).is_err());
        assert!(read_current_in(&directory, Some("MasterFixture"), Region::Jp).is_err());
        let manifest: PublishedManifest = serde_json::from_slice(
            &published::manifest(&directory, None, global_scope(region))
                .unwrap()
                .bytes,
        )
        .unwrap();
        assert_eq!(manifest.scope.region, region);
        assert_eq!(manifest.resource_version.as_deref(), Some("1.0.0.104"));
        assert!(published::manifest(&directory, None, registry_scope()).is_err());
        assert!(published::table(
            &directory,
            Region::Jp,
            &manifest.snapshot,
            "MasterFixture",
            &manifest.files[0].sha256
        )
        .is_err());
        // Content identity is region scoped: the same tables differ from JP's identity.
        let (_jp_root, _, jp_output, _) = registry_fixture();
        let jp: PublishedManifest = serde_json::from_slice(
            &published::manifest(&jp_output, None, registry_scope())
                .unwrap()
                .bytes,
        )
        .unwrap();
        assert!(jp.files == manifest.files);
        assert_ne!(jp.content_sha256, manifest.content_sha256);

        // Proxy registry routes under /api/v1/{region}.
        let app = router::public(
            &c.state,
            &format!("/api/v1/{n}"),
            format!("public-{n}"),
            None,
        )
        .merge(router::internal(
            &c.state,
            &format!("/internal/v1/{n}"),
            &format!("internal-{n}").into(),
        ));
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/{n}/master-data/manifest"),
            &format!("public-{n}"),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["scope"]["region"], n);
        assert_eq!(body["content_sha256"], manifest.content_sha256);
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/{n}/master-data"),
            &format!("public-{n}"),
        )
        .await;
        assert_eq!((status, body["region"].as_str()), (200, Some(n)));
        let (status, _) = get_json(
            &app,
            &format!(
                "/api/v1/{n}/master-data/snapshots/{}/tables/MasterFixture/{}",
                manifest.snapshot, manifest.files[0].sha256
            ),
            &format!("public-{n}"),
        )
        .await;
        assert_eq!(status, 200);

        // Standalone registry with regional paths serves the same identity.
        let mut registry_cfg = standalone_registry_config(directory.clone());
        registry_cfg.scope = global_scope(region);
        registry_cfg.regional_paths = true;
        let owner_app = prepare_registry(&registry_cfg).unwrap().router;
        let (status, body) = get_json(
            &owner_app,
            &format!("/api/v1/{n}/master-data/manifest"),
            "owner-read",
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["content_sha256"], manifest.content_sha256);
        assert_eq!(
            get_json(&owner_app, "/api/v1/jp/master-data/manifest", "owner-read")
                .await
                .0,
            404
        );

        // indented_root Git publication with version.json and region-named commits.
        let state = root.path().join("git");
        let options = master_git::Options {
            layout: master_git::Layout::IndentedRoot,
            branch: "main".into(),
            ..Default::default()
        };
        let policy = master_git::CommitPolicy::default();
        let receipt = master_git::commit_with_options(
            &directory,
            &state,
            global_scope(region),
            &policy,
            &options,
        )
        .await
        .unwrap();
        assert!(receipt.changed);
        assert_eq!(receipt.content_sha256, manifest.content_sha256);
        let repository = state.join("repository.git");
        assert_eq!(
            git_output(&repository, &["show", "main:version.json"]).unwrap(),
            String::from_utf8(master_git::version_document("master-fixture", "1.0.0.104")).unwrap()
        );
        assert_eq!(
            git_output(&repository, &["log", "-1", "--format=%s", "main"]).unwrap(),
            format!("Sirius Master {n} master-fixture\n")
        );
        assert_eq!(
            master_git_message(&repository, &receipt.commit).0,
            format!(
                "Sirius Master {n} master-fixture\n\nSirius-Content-SHA256: {}\n",
                manifest.content_sha256
            )
        );
        // The Git state is owned by this region; another region's scope is refused.
        let other = [Region::Jp, Region::Hk, Region::En, Region::Kr][(index + 2) % 4];
        assert!(matches!(
            master_git::commit_with_options(
                &directory,
                &state,
                global_scope(other),
                &policy,
                &options
            )
            .await,
            Err(master_git::Error::Ownership)
        ));
        #[cfg(unix)]
        {
            let remote_path = root.path().join("remote.git");
            assert!(std::process::Command::new("git")
                .args(["init", "--bare", "--quiet"])
                .arg(&remote_path)
                .status()
                .unwrap()
                .success());
            let remote = master_git::Remote {
                proxy_url_env: None,
                url: url::Url::from_directory_path(&remote_path)
                    .unwrap()
                    .to_string(),
                authorization_env: None,
                allow_http: false,
                allow_file: true,
            };
            let pushed = master_git::publish_with_options(
                &directory,
                &root.path().join("git-remote"),
                global_scope(region),
                &remote,
                &policy,
                &options,
            )
            .await
            .unwrap();
            assert!(pushed.remote_verified);
            assert_eq!(
                git_output(&remote_path, &["show", "main:version.json"]).unwrap(),
                "{\n  \"dataVersion\": \"master-fixture\",\n  \"assetVersion\": \"1.0.0.104\"\n}\n"
            );
        }

        // Same-region owner/consumer synchronization carries region and asset version.
        let (origin, server) = peer_http_server(owner_app.clone()).await;
        let token_env = format!("SIRIUS_GLOBAL_SYNC_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&token_env, "owner-read");
        let policy_for = |regional_paths| sync::Config {
            origin: origin.clone(),
            token_env: token_env.clone(),
            regional_paths,
            allow_http: true,
            interval_seconds: 60,
            timeout_seconds: 5,
            request_timeout_ms: 2000,
        };
        let consumer = root.path().join("consumer");
        let syncer = standalone_syncer(
            policy_for(true),
            global_scope(region),
            consumer.clone(),
            None,
        )
        .unwrap();
        let synced = syncer.update_once().await.unwrap();
        assert_eq!(synced["action"], "updated");
        assert_eq!(synced["receipt"]["region"], n);
        assert_eq!(synced["receipt"]["source"], "registry");
        assert_eq!(synced["receipt"]["resource_version"], "1.0.0.104");
        assert_eq!(synced["content_sha256"], manifest.content_sha256);
        assert_eq!(syncer.update_once().await.unwrap()["action"], "unchanged");
        // Cross-region consumers are rejected: another region's regional path does not exist,
        // and a non-regional owner's manifest fails the consumer's scope check.
        let wrong = standalone_syncer(
            policy_for(true),
            global_scope(other),
            root.path().join("x"),
            None,
        )
        .unwrap();
        assert!(wrong.update_once().await.is_err());
        server.abort();
        let mut flat_cfg = standalone_registry_config(directory.clone());
        flat_cfg.scope = global_scope(region);
        let (flat_origin, flat_server) =
            peer_http_server(prepare_registry(&flat_cfg).unwrap().router).await;
        let mut flat = policy_for(false);
        flat.origin = flat_origin;
        let wrong_scope = standalone_syncer(
            flat.clone(),
            global_scope(other),
            root.path().join("y"),
            None,
        )
        .unwrap();
        assert!(matches!(
            wrong_scope.update_once().await,
            Err(sync::Error::Integrity)
        ));
        assert!(!root.path().join("y/CURRENT").exists());
        // A same-scope owner never installs on top of another region's directory history.
        let before = std::fs::read(jp_output.join("CURRENT")).unwrap();
        let onto_jp =
            standalone_syncer(flat, global_scope(region), jp_output.clone(), None).unwrap();
        assert!(matches!(
            onto_jp.update_once().await,
            Err(sync::Error::Storage)
        ));
        assert_eq!(std::fs::read(jp_output.join("CURRENT")).unwrap(), before);
        flat_server.abort();

        // Notifications use the region's internal path and scope.
        let hints = Arc::new(Mutex::new(Vec::new()));
        let seen = hints.clone();
        let notify_app = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let seen = seen.clone();
            async move {
                let path = request.uri().path().to_owned();
                let body = request.into_body().collect().await.unwrap().to_bytes();
                seen.lock()
                    .unwrap()
                    .push((path, serde_json::from_slice::<Value>(&body).unwrap()));
                (
                    axum::http::StatusCode::ACCEPTED,
                    axum::Json(json!({"status":"accepted"})),
                )
            }
        });
        let (notify_origin, notify_server) = peer_http_server(notify_app).await;
        let mut target = notify::Target::new(
            &notify_origin,
            "consumer-hint",
            global_scope(region),
            true,
            true,
            2000,
        )
        .unwrap();
        assert!(target.deliver(&manifest.content_sha256).await.unwrap());
        {
            let hints = hints.lock().unwrap();
            assert_eq!(hints[0].0, format!("/internal/v1/{n}/master-data/sync"));
            assert_eq!(hints[0].1["scope"]["region"], n);
        }
        notify_server.abort();
    }
}
