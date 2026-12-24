//! Reload of the protocol bundle under a running client.

use crate::{
    client::{GameClient, VERSION},
    error::AppError,
    tests::support::{
        client, config, copy_protocol_bundle, copy_tree, edit_version_proto, fixture, framed,
        message, Reply,
    },
};
use serde_json::json;
use sirius_core::family::Family;
use sirius_internal::{executor::LocalExecutor, peer::Operation};
use std::{collections::BTreeMap, time::Duration};

#[tokio::test]
async fn proto_reload_switches_whole_bundle_after_inflight_call_and_invalidates_snapshot() {
    for session_lock in [true, false] {
        check_reload_with_inflight_call(session_lock).await;
    }
}

async fn check_reload_with_inflight_call(session_lock: bool) {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.session_lock = session_lock;
    cfg.protocol_directory = directory.path().into();
    // Client starts with the original source schema.
    let mut first = Reply::version().header("x-asset-version", r#"{"version":"v1","iOS":"h1"}"#);
    first.delay = Duration::from_millis(500);
    // The server already emits an additive field, unknown to the initial client.
    let mut extended = message(
        "app.masterdata.VersionResponse",
        json!({"version":"master-fixture"}),
    );
    extended.extend_from_slice(&[0x12, 0x03, b'n', b'e', b'w']); // string field 2
    first.bytes = framed(extended.clone());
    let mut second = Reply::version().header("x-asset-version", r#"{"version":"v2","iOS":"h2"}"#);
    second.bytes = framed(extended);
    let f = fixture(vec![first, second]).await;
    let c = client(&f, cfg);
    let old_status = c.protocol_status().unwrap();
    assert_eq!(old_status.codec, "native");
    let inflight = c.clone();
    let request = tokio::spawn(async move { inflight.call(VERSION, json!({})).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.received.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    std::fs::write(
        directory.path().join("bundle.json"),
        r#"{"version":"1.0.4"}"#,
    )
    .unwrap();
    let reloaded = c.reload_protocol().await.unwrap();
    assert_eq!(reloaded.generation, 2);
    assert_eq!(reloaded.codec, "dynamic");
    assert_eq!(reloaded.version, "1.0.4");
    assert_ne!(old_status.sha256, reloaded.sha256);
    assert!(request.await.unwrap().get("extra").is_none());
    assert_eq!(c.snapshot().await.unwrap()["stale"], true);
    assert!(c.observation().await.master_version.is_none());
    assert_eq!(c.call(VERSION, json!({})).await.unwrap()["extra"], "new");
    assert_eq!(
        c.snapshot().await.unwrap()["snapshot"]["protocol_version"],
        "1.0.4"
    );
    assert_eq!(c.reload_protocol().await.unwrap().generation, 2); // unchanged is idempotent
}

#[cfg(unix)]
#[tokio::test]
async fn proto_bundle_symlink_deployment_reloads_but_nested_symlinks_are_rejected() {
    use std::os::unix::fs::symlink;
    let original = copy_protocol_bundle();
    let replacement = copy_protocol_bundle();
    let deployment = tempfile::tempdir().unwrap();
    let active = deployment.path().join("current");
    symlink(original.path(), &active).unwrap();
    let mut cfg = config();
    cfg.protocol_directory = active.clone();
    let f = fixture(vec![]).await;
    let c = client(&f, cfg);
    edit_version_proto(
        replacement.path(),
        "string version = 1;",
        "string version = 1;\n string extra = 2;",
    );
    let link = deployment.path().join("next");
    symlink(replacement.path(), &link).unwrap();
    std::fs::rename(link, &active).unwrap();
    assert_eq!(c.reload_protocol().await.unwrap().generation, 2);
    symlink(
        original.path().join("proto/entity/player.proto"),
        replacement.path().join("proto/escape.proto"),
    )
    .unwrap();
    assert!(c.reload_protocol().await.is_err());
    assert_eq!(c.protocol_status().unwrap().generation, 2);
    assert!(f.received.lock().unwrap().is_empty());
}

#[test]
fn a_global_region_refuses_a_jp_bundle() {
    let mut cfg = config();
    cfg.region = crate::region::Region::En;
    cfg.endpoint = "https://api.example".into();
    cfg.default_cdn_root = "https://cdn.example".into();
    cfg.cdn_credential_env =
        BTreeMap::from([(cfg.default_cdn_root.clone(), "UNSET_GLOBAL_CDN".into())]);
    cfg.protocol_directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("protocol/sirius/1.0.3");
    assert!(matches!(
        GameClient::new(cfg.game_settings()),
        Err(AppError::ProtocolDefinition)
    ));
}

#[tokio::test]
async fn global_hot_reload_preserves_family_and_returns_to_native_on_restore() {
    let temp = tempfile::tempdir().unwrap();
    let source = crate::config::default_global_protocol_directory();
    let source = source.as_path();
    copy_tree(source, temp.path());
    let mut cfg = config();
    cfg.region = crate::region::Region::En;
    cfg.protocol_directory = temp.path().into();
    let c = GameClient::for_test(cfg.game_settings());
    let original = c.protocol_status().unwrap();
    assert_eq!(original.codec, "native");
    edit_version_proto(
        temp.path(),
        "string resource_version = 2;",
        "string resource_version = 2; string fixture_field = 99;",
    );
    let changed = c.reload_protocol().await.unwrap();
    assert_eq!(changed.codec, "dynamic");
    assert_eq!(changed.family, Family::Global);
    std::fs::write(
        temp.path().join("bundle.json"),
        r#"{"version":"1.0.3","family":"jp"}"#,
    )
    .unwrap();
    assert!(c.reload_protocol().await.is_err());
    assert_eq!(c.protocol_status().unwrap().sha256, changed.sha256);
    std::fs::copy(source.join("bundle.json"), temp.path().join("bundle.json")).unwrap();
    std::fs::copy(
        source.join("proto/app/masterdata/masterdata_service.proto"),
        temp.path()
            .join("proto/app/masterdata/masterdata_service.proto"),
    )
    .unwrap();
    // Removing a field after activation is intentionally incompatible: restart restores native.
    assert!(c.reload_protocol().await.is_err());
    let restored = crate::protocol::ProtocolBundle::load(temp.path()).unwrap();
    assert_eq!(restored.status.codec, "native");
    assert_eq!(restored.status.sha256, original.sha256);
}

#[tokio::test]
async fn peer_rejects_stale_protocol_after_reload_before_dispatch() {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.protocol_directory = directory.path().into();
    let f = fixture(vec![]).await;
    let c = client(&f, cfg);
    let old = c.identity().unwrap();
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    c.reload_protocol().await.unwrap();
    // This calls the dispatch guard directly: a router's earlier identity check
    // alone is insufficient if a reload activates while admission is queued.
    assert!(matches!(
        c.clone()
            .run(&Operation::Version {}, Some(old.protocol_sha256))
            .await,
        Err(AppError::PeerIdentityMismatch)
    ));
    assert!(f.received.lock().unwrap().is_empty());
}
