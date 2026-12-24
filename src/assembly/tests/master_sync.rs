//! Snapshots that reach a region from its game or from an owner, and what follows from them.

use crate::{
    assembly::fixtures::{api_region, master_updater, region_syncer},
    config::fixtures::{config, master_sync_config, publication_hub, remote_master_config},
};
use hyper::Request;
use sirius_master::{
    fixtures::{master_fixture, registry_fixture, registry_scope, remote_master_manifest},
    published::{self, PublishedManifest},
};
use sirius_testkit::{
    cdn::{cdn_fixture, cdn_reply},
    game_server::{fixture, Reply},
    git::git_output,
    http::peer_http_server,
};
use std::time::Duration;
use tower::ServiceExt;

#[tokio::test]
async fn master_scheduler_runs_checks_then_stops_without_overlapping_writers() {
    use sirius_master_pipeline::update::MasterUpdater;
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let game = fixture(vec![Reply::version(), Reply::version(), Reply::version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = api_region(&game, cfg.clone());
    let mut updater = master_updater(&cfg, &c).unwrap();
    MasterUpdater::test_timing(
        &mut updater,
        Duration::from_secs(5),
        Duration::from_millis(100),
    );
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(updater.run(receiver));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if c.hub.update_status()["result"]["action"] == "unchanged" {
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
    assert!(sirius_master::store::WriterLock::acquire(root.path()).is_ok());
    let app = c.router("api", "internal");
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
async fn master_sync_propagates_owner_asset_version_without_redownloading_tables() {
    let (_owner_root, _, output, _) = registry_fixture();
    let owner_game = fixture(vec![]).await;
    let mut owner_cfg = config();
    owner_cfg.master_directory = Some(output.clone());
    let app = api_region(&owner_game, owner_cfg).router("owner-read", "owner-admin");
    let (origin, server) = peer_http_server(app).await;
    let consumer = tempfile::tempdir().unwrap();
    let cfg = master_sync_config(origin, consumer.path().join("master"));
    let consumer_root = cfg.master_directory.clone().unwrap();
    let sync = region_syncer(&cfg, publication_hub(&cfg));
    let installed = |root: &std::path::Path| -> PublishedManifest {
        serde_json::from_slice(
            &published::manifest(root, None, registry_scope())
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
    sirius_master::import::import_directory_with_resource_version(
        input.path(),
        &output,
        &decoder,
        Some("owner-asset-7"),
    )
    .unwrap();
    assert!(
        sirius_master::import::import_directory_with_resource_version(
            input.path(),
            &output,
            &decoder,
            Some("../bad")
        )
        .is_err()
    );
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
    sirius_master_git::commit_with_options(
        &consumer_root,
        &state,
        registry_scope(),
        &Default::default(),
        &sirius_master_git::Options {
            layout: sirius_master_git::Layout::IndentedRoot,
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
