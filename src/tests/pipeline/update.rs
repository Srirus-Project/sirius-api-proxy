//! The CDN updater: download, verification, installation and pruning.

use crate::tests::support::{
    api_region, cdn_fixture, cdn_reply, fixture, framed, global_master_config,
    global_version_reply, grpc_reply, master_fixture, master_snapshot_directories, master_updater,
    message, paths, regional_config, registry_scope, remote_master_config, remote_master_manifest,
    wait_for_requests, Reply,
};
use serde_json::{json, Value};
use sirius_core::rpc::{ANNOUNCEMENTS, VERSION};
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn remote_master_flow_downloads_verifies_publishes_and_skips_unchanged_version() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let game = fixture(vec![Reply::version(), Reply::version(), Reply::version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = api_region(&game, cfg.clone());
    let updater = master_updater(&cfg, &c).unwrap();
    let result = updater.update_once().await.unwrap();
    assert_eq!(result["action"], "updated");
    assert_eq!(result["receipt"]["source"], "remote");
    let table = crate::master::read_current(root.path(), Some("MasterFixture")).unwrap();
    assert_eq!(
        table.bytes,
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    assert_eq!(table.version, "master-fixture");
    let pointer = std::fs::read(root.path().join("CURRENT")).unwrap();
    assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(std::fs::read(root.path().join("CURRENT")).unwrap(), pointer);
    let status = c.hub().update_status();
    assert_eq!(status["status"], "ready");
    assert!(!status.to_string().contains("fixture-cdn-secret"));
    let seen = cdn.received.lock().unwrap();
    assert_eq!(
        seen.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        [
            "/master/master-fixture/MasterManifest.json",
            "/master/master-fixture/MasterFixture.bin"
        ]
    );
    for (_, headers, _) in seen.iter() {
        assert_eq!(
            headers["user-agent"],
            concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(
            headers["authorization"],
            "Basic Zml4dHVyZS11c2VyOmZpeHR1cmUtY2RuLXNlY3JldA=="
        );
        assert!(!headers.contains_key("x-player-credential"));
        assert!(!headers.contains_key("x-player-id"));
        // Server-side compression must not turn on reqwest decoding (CDN fingerprint).
        assert!(!headers.contains_key("accept-encoding"));
    }
    assert_eq!(game.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn remote_master_errors_preserve_installed_snapshot_and_clean_staging() {
    for mode in [
        "corrupt",
        "manifest-version",
        "version-changed",
        "credential-changed",
        "redirect",
        "oversized",
        "unknown-cdn",
        "maintenance",
    ] {
        let root = tempfile::tempdir().unwrap();
        let input = tempfile::tempdir().unwrap();
        let (manifest, decoder, bytes) = master_fixture();
        std::fs::write(
            input.path().join("MasterManifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
        let original =
            crate::master::import_directory(input.path(), root.path(), &decoder).unwrap();
        let mut first = Reply::version();
        if mode == "unknown-cdn" {
            first = first.header("x-sirius-env", "https://unconfigured.example");
        }
        if mode == "maintenance" {
            first.trailers.insert("grpc-status", "2".parse().unwrap());
            first = first.header("x-sirius-error-code", "UNDER_MAINTENANCE");
        }
        let mut second = Reply::version();
        if mode == "version-changed" {
            second.bytes = framed(message(
                "app.masterdata.VersionResponse",
                json!({"version":"new-version"}),
            ));
        }
        if mode == "credential-changed" {
            second = second.header("x-sirius-cred", "rotated-unconfigured-password");
        }
        let mut cdn_replies = Vec::new();
        if !matches!(mode, "unknown-cdn" | "maintenance") {
            let mut reply = cdn_reply(if mode == "manifest-version" {
                serde_json::to_vec(&manifest).unwrap()
            } else {
                remote_master_manifest()
            });
            if mode == "redirect" {
                reply.http_status = 302;
                reply = reply.header("location", "/must-not-follow");
            }
            if mode == "oversized" {
                reply.bytes = vec![b' '; 1024 * 1024 + 1];
            }
            cdn_replies.push(reply);
            if matches!(mode, "corrupt" | "version-changed" | "credential-changed") {
                let mut bytes = bytes.to_vec();
                if mode == "corrupt" {
                    bytes[33] ^= 1;
                }
                cdn_replies.push(cdn_reply(bytes));
            }
        }
        let cdn = cdn_fixture(cdn_replies).await;
        let game = fixture(vec![first, second]).await;
        let cfg = remote_master_config(&cdn, root.path());
        let c = api_region(&game, cfg.clone());
        assert!(
            master_updater(&cfg, &c)
                .unwrap()
                .update_once()
                .await
                .is_err(),
            "{mode}"
        );
        assert_eq!(c.hub().update_status()["status"], "failed");
        assert_eq!(
            std::fs::read_to_string(root.path().join("CURRENT")).unwrap(),
            original.snapshot,
            "{mode}"
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 3, "{mode}");
        if matches!(mode, "maintenance" | "unknown-cdn") {
            assert!(cdn.received.lock().unwrap().is_empty());
        }
    }
}

/// Announcements that the game refuses, and a password that nobody configured, arrive between the
/// VERSION answer and the updater that waits for it.
#[tokio::test]
async fn a_call_that_fails_beside_version_does_not_fail_the_update() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let version = || Reply::version().header("x-sirius-cred", "fixture-cdn-secret");
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let first = Reply {
        gate: Some(gate.clone()),
        ..version()
    };
    let refusal = grpc_reply("13").header("x-sirius-cred", "unconfigured-password");
    let game = fixture(vec![first, refusal, version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let region = api_region(&game, cfg.clone());
    let updater = master_updater(&cfg, &region).unwrap();
    let client = region.client();
    // The updater joins a VERSION call that runs already. So the answer is complete before the
    // updater goes on, and the refusal comes in between.
    let leader = tokio::spawn({
        let client = client.clone();
        async move { client.call(VERSION, json!({})).await }
    });
    wait_for_requests(&game, 1).await;
    let mut update = std::pin::pin!(updater.update_once());
    assert!(futures::poll!(update.as_mut()).is_pending());
    gate.add_permits(1);
    leader.await.unwrap().unwrap();
    assert!(client
        .call(ANNOUNCEMENTS, json!({"selectedTab": 0}))
        .await
        .is_err());
    assert_eq!(client.observation().await.grpc_status, Some(13));

    let updated = update.await.unwrap();
    assert_eq!(updated["action"], "updated");
    assert_eq!(updated["receipt"]["version"], "master-fixture");
    assert_eq!(region.hub().update_status()["status"], "ready");
    assert_eq!(paths(&game), [VERSION, ANNOUNCEMENTS, VERSION]);
}

#[tokio::test]
async fn remote_master_deadline_releases_writer_and_never_publishes() {
    use crate::master_update::{MasterUpdater, UpdateError};
    let root = tempfile::tempdir().unwrap();
    let mut delayed = cdn_reply(remote_master_manifest());
    delayed.delay = Duration::from_secs(1);
    let cdn = cdn_fixture(vec![delayed]).await;
    let game = fixture(vec![Reply::version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = api_region(&game, cfg.clone());
    let mut updater = master_updater(&cfg, &c).unwrap();
    MasterUpdater::test_timing(
        &mut updater,
        Duration::from_millis(100),
        Duration::from_secs(60),
    );
    assert!(matches!(
        updater.update_once().await,
        Err(UpdateError::Timeout)
    ));
    assert!(!root.path().join("CURRENT").exists());
    assert_eq!(c.hub().update_status()["status"], "failed");
    assert!(crate::master::WriterLock::acquire(root.path()).is_ok());
}

#[tokio::test]
async fn remote_master_repairs_missing_table_in_matching_version() {
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let (_, decoder, bytes) = master_fixture();
    std::fs::write(
        input.path().join("MasterManifest.json"),
        remote_master_manifest(),
    )
    .unwrap();
    std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
    let original = crate::master::import_directory(input.path(), root.path(), &decoder).unwrap();
    std::fs::remove_file(
        root.path()
            .join(&original.snapshot)
            .join("MasterFixture.json"),
    )
    .unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(bytes.to_vec()),
    ])
    .await;
    let game = fixture(vec![Reply::version(), Reply::version()]).await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = api_region(&game, cfg.clone());
    let result = master_updater(&cfg, &c)
        .unwrap()
        .update_once()
        .await
        .unwrap();
    assert_eq!(result["action"], "updated");
    assert_ne!(result["receipt"]["snapshot"], original.snapshot);
    let status = crate::master::read_current(root.path(), None).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&status.bytes).unwrap()["source"],
        "remote"
    );
    assert_eq!(
        crate::master::read_current(root.path(), Some("MasterFixture"))
            .unwrap()
            .bytes,
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
}

#[tokio::test]
async fn master_update_records_asset_version_from_the_same_version_observation() {
    use crate::master_registry as registry;
    let asset = |version: &str| {
        Reply::version().header(
            "x-asset-version",
            &format!(r#"{{"version":"{version}","iOS":"hash-{version}"}}"#),
        )
    };
    // Legacy installation of the same Master version without provenance.
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let (mut manifest, decoder, bytes) = master_fixture();
    manifest.version = "master-fixture".into();
    std::fs::write(
        input.path().join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
    let legacy = crate::master::import_directory(input.path(), root.path(), &decoder).unwrap();
    assert!(legacy.resource_version.is_none());
    let legacy_manifest = registry::manifest(root.path(), None, registry_scope()).unwrap();
    assert!(!String::from_utf8_lossy(&legacy_manifest.bytes).contains("resource_version"));
    let legacy_manifest: registry::PublishedManifest =
        serde_json::from_slice(&legacy_manifest.bytes).unwrap();
    // A game response without an asset version keeps the legacy snapshot unchanged.
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(bytes.to_vec()),
        cdn_reply(remote_master_manifest()),
        cdn_reply(bytes.to_vec()),
    ])
    .await;
    let game = fixture(vec![
        Reply::version(),
        asset("a1"),
        asset("a1"),
        asset("a2"),
        asset("a3"),
        asset("a4"),
    ])
    .await;
    let cfg = remote_master_config(&cdn, root.path());
    let c = api_region(&game, cfg.clone());
    let updater = master_updater(&cfg, &c).unwrap();
    assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(
        std::fs::read_to_string(root.path().join("CURRENT")).unwrap(),
        legacy.snapshot
    );
    // Once reported, the same Master version is reinstalled once with its provenance.
    let result = updater.update_once().await.unwrap();
    assert_eq!(result["action"], "updated");
    assert_eq!(result["receipt"]["resource_version"], "a1");
    let status: Value = serde_json::from_slice(
        &crate::master::read_current(root.path(), None)
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(status["resource_version"], "a1");
    let installed: registry::PublishedManifest = serde_json::from_slice(
        &registry::manifest(root.path(), None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(installed.resource_version.as_deref(), Some("a1"));
    installed.validate(&registry_scope()).unwrap();
    // Provenance does not change table content identity.
    assert_eq!(installed.content_sha256, legacy_manifest.content_sha256);
    // A later asset-only observation does not rewrite the recorded installation provenance.
    assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
    // The final check must observe the same pair; a changed asset version aborts publication.
    let current = std::fs::read(root.path().join("CURRENT")).unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let cfg = remote_master_config(&cdn, fresh.path());
    let changed = master_updater(&cfg, &api_region(&game, cfg.clone()))
        .unwrap()
        .update_once()
        .await;
    assert!(matches!(
        changed,
        Err(crate::master_update::UpdateError::Changed)
    ));
    assert!(!fresh.path().join("CURRENT").exists());
    assert_eq!(std::fs::read(root.path().join("CURRENT")).unwrap(), current);
    // A manifest carrying an unsafe asset version is rejected.
    let mut unsafe_manifest = installed.clone();
    unsafe_manifest.resource_version = Some("../x".into());
    assert!(unsafe_manifest.validate(&registry_scope()).is_err());
}

#[tokio::test]
async fn jp_master_download_still_requires_its_credential_and_global_ignores_announced_roots() {
    use crate::region::Region;
    let root = tempfile::tempdir().unwrap();
    // JP without the referenced CDN secret never contacts the CDN.
    let cdn = cdn_fixture(vec![]).await;
    let game = fixture(vec![Reply::version(), Reply::version()]).await;
    let mut cfg = remote_master_config(&cdn, &root.path().join("jp"));
    let reference = cfg.cdn_credential_env.values().next().unwrap().clone();
    std::env::remove_var(&reference);
    let c = api_region(&game, cfg.clone());
    let updater = master_updater(&cfg, &c).unwrap();
    assert!(matches!(
        updater.update_once().await,
        Err(crate::master_update::UpdateError::Target)
    ));
    assert!(cdn.received.lock().unwrap().is_empty());
    // An anonymous JP (or CN) updater cannot be constructed, even bypassing validation.
    let update = cfg.master_update.as_mut().unwrap();
    update.cdn_authorization = sirius_net::authorization::CdnAuthorization::None;
    update.username_env = None;
    for region in [Region::Jp, Region::Cn] {
        cfg.region = region;
        let c = api_region(&game, regional_config(Region::Jp));
        assert!(master_updater(&cfg, &c).is_err());
    }
    // Global anonymous access follows only the configured root, never a server-announced one.
    let cdn = cdn_fixture(vec![]).await;
    let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")
        .header("x-sirius-env", "https://elsewhere.example/prod/en_x")])
    .await;
    let cfg = global_master_config(Region::En, &cdn.url, &root.path().join("en"));
    let c = api_region(&game, cfg.clone());
    let updater = master_updater(&cfg, &c).unwrap();
    assert!(matches!(
        updater.update_once().await,
        Err(crate::master_update::UpdateError::Target)
    ));
    assert!(cdn.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_updater_prunes_after_settled_result_including_unchanged_cycles() {
    use crate::master_registry::Retention;
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let (mut manifest, decoder, bytes) = master_fixture();
    std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
    let mut install = |version: &str| {
        manifest.version = version.into();
        std::fs::write(
            input.path().join("MasterManifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        crate::master::import_directory(input.path(), root.path(), &decoder).unwrap();
    };
    install("fixture-v1");
    install("fixture-v2");
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let game = fixture(vec![
        Reply::version(),
        Reply::version(),
        Reply::version(),
        Reply::version(),
    ])
    .await;
    let mut cfg = remote_master_config(&cdn, root.path());
    cfg.master_retention = Some(Retention { keep_snapshots: 2 });
    let c = api_region(&game, cfg.clone());
    let updater = master_updater(&cfg, &c).unwrap();
    let result = updater.update_once().await.unwrap();
    assert_eq!(result["action"], "updated");
    assert_eq!(result["pruned_snapshots"], 1);
    let status = c.hub().update_status();
    assert_eq!(status["status"], "ready");
    assert_eq!(status["result"]["pruned_snapshots"], 1);
    assert_eq!(master_snapshot_directories(root.path()).len(), 2);
    // Identical content installed locally twice more: an unchanged cycle converges too.
    install("master-fixture");
    install("master-fixture");
    let result = updater.update_once().await.unwrap();
    assert_eq!(result["action"], "unchanged");
    assert_eq!(result["pruned_snapshots"], 2);
    assert_eq!(master_snapshot_directories(root.path()).len(), 2);
    // Without retention the result shape is that of 1.2.x.
    let mut plain = cfg.clone();
    plain.master_retention = None;
    let result = master_updater(&plain, &c)
        .unwrap()
        .update_once()
        .await
        .unwrap();
    assert_eq!(result["action"], "unchanged");
    assert!(result.get("pruned_snapshots").is_none());
    assert_eq!(c.hub().update_status()["status"], "ready");
}
