//! The CDN updater with the game client of a region: which answers of the game it follows, and what
//! each of the two servers sees. The updater alone is tested in its crate.

use crate::{
    assembly::fixtures::{api_region, master_updater},
    config::fixtures::{global_master_config, regional_config, remote_master_config},
};
use serde_json::{json, Value};
use sirius_core::rpc::{ANNOUNCEMENTS, VERSION};
use sirius_master::fixtures::{master_fixture, registry_scope, remote_master_manifest};
use sirius_master_pipeline::update::UpdateError;
use sirius_testkit::{
    cdn::{cdn_fixture, cdn_reply},
    game_server::{fixture, framed, paths, wait_for_requests, Reply},
    protocol::message,
    replies::{global_version_reply, grpc_reply, maintenance_reply},
};
use std::sync::Arc;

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
    let table = sirius_master::store::read_current(root.path(), Some("MasterFixture")).unwrap();
    assert_eq!(
        table.bytes,
        include_bytes!("../../../tests/fixtures/master-synthetic.json")
    );
    assert_eq!(table.version, "master-fixture");
    let pointer = std::fs::read(root.path().join("CURRENT")).unwrap();
    assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
    assert_eq!(std::fs::read(root.path().join("CURRENT")).unwrap(), pointer);
    let status = c.hub.update_status();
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
            sirius_master::import::import_directory(input.path(), root.path(), &decoder).unwrap();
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
        let status = if mode == "maintenance" {
            "maintenance"
        } else {
            "failed"
        };
        assert_eq!(c.hub.update_status()["status"], status, "{mode}");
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

/// The game refuses the call, or says it beside an answer that is complete.
#[tokio::test]
async fn both_signs_of_maintenance_hold_the_update_without_a_failure() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![]).await;
    let game = fixture(vec![
        maintenance_reply("14"),
        Reply::version().header("x-sirius-error-code", "UNDER_MAINTENANCE"),
        grpc_reply("14"),
    ])
    .await;
    let cfg = remote_master_config(&cdn, root.path());
    let region = api_region(&game, cfg.clone());
    let updater = master_updater(&cfg, &region).unwrap();
    for (status, failures) in [("maintenance", 0), ("maintenance", 0), ("failed", 1)] {
        assert!(updater.update_once().await.is_err());
        let document = region.hub.update_status();
        assert_eq!(document["status"], status);
        assert_eq!(document["consecutive_failures"], failures);
    }
    assert!(cdn.received.lock().unwrap().is_empty());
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
    let client = &region.client;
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
    assert_eq!(region.hub.update_status()["status"], "ready");
    assert_eq!(paths(&game), [VERSION, ANNOUNCEMENTS, VERSION]);
}

#[tokio::test]
async fn master_update_records_asset_version_from_the_same_version_observation() {
    use sirius_master::published::{self, PublishedManifest};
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
    let legacy =
        sirius_master::import::import_directory(input.path(), root.path(), &decoder).unwrap();
    assert!(legacy.resource_version.is_none());
    let legacy_manifest = published::manifest(root.path(), None, registry_scope()).unwrap();
    assert!(!String::from_utf8_lossy(&legacy_manifest.bytes).contains("resource_version"));
    let legacy_manifest: PublishedManifest =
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
        &sirius_master::store::read_current(root.path(), None)
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(status["resource_version"], "a1");
    let installed: PublishedManifest = serde_json::from_slice(
        &published::manifest(root.path(), None, registry_scope())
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
    assert!(matches!(changed, Err(UpdateError::Changed)));
    assert!(!fresh.path().join("CURRENT").exists());
    assert_eq!(std::fs::read(root.path().join("CURRENT")).unwrap(), current);
    // A manifest carrying an unsafe asset version is rejected.
    let mut unsafe_manifest = installed.clone();
    unsafe_manifest.resource_version = Some("../x".into());
    assert!(unsafe_manifest.validate(&registry_scope()).is_err());
}

#[tokio::test]
async fn jp_master_download_still_requires_its_credential_and_global_ignores_announced_roots() {
    use sirius_core::region::Region;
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
        Err(UpdateError::Target)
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
        Err(UpdateError::Target)
    ));
    assert!(cdn.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn master_proxy_is_independent_of_game_transport_and_never_falls_back() {
    for reject in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let direct = cdn_fixture(vec![]).await;
        let replies = if reject {
            let mut reply = cdn_reply(vec![]);
            reply.http_status = 407;
            vec![reply]
        } else {
            vec![
                cdn_reply(remote_master_manifest()),
                cdn_reply(master_fixture().2.to_vec()),
            ]
        };
        // An HTTP forward-proxy fixture answers absolute-form requests itself.
        let proxy = cdn_fixture(replies).await;
        let game = fixture(vec![Reply::version(), Reply::version()]).await;
        let mut cfg = remote_master_config(&direct, root.path());
        let url_env = format!("MASTER_PROXY_URL_{}", uuid::Uuid::new_v4().simple());
        let auth_env = format!("MASTER_PROXY_AUTH_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&url_env, &proxy.url);
        std::env::set_var(&auth_env, "Bearer proxy-only");
        let network = &mut cfg.master_update.as_mut().unwrap().network;
        network.proxy_url_env = Some(url_env.clone());
        network.proxy_authorization_env = Some(auth_env.clone());
        network.attempts = 3;
        let result = master_updater(&cfg, &api_region(&game, cfg.clone()))
            .unwrap()
            .update_once()
            .await;
        assert_eq!(result.is_ok(), !reject);
        assert!(direct.received.lock().unwrap().is_empty());
        for (_, headers, _) in proxy.received.lock().unwrap().iter() {
            assert_eq!(headers["proxy-authorization"], "Bearer proxy-only");
            assert_eq!(
                headers["authorization"],
                "Basic Zml4dHVyZS11c2VyOmZpeHR1cmUtY2RuLXNlY3JldA=="
            );
            assert!(
                !headers.contains_key("x-player-id")
                    && !headers.contains_key("x-player-credential")
            );
        }
        for (_, headers, _) in game.received.lock().unwrap().iter() {
            assert!(!headers.contains_key("proxy-authorization"));
        }
        assert_eq!(
            proxy.received.lock().unwrap().len(),
            if reject { 1 } else { 2 }
        );
        std::env::remove_var(url_env);
        std::env::remove_var(auth_env);
    }
}
