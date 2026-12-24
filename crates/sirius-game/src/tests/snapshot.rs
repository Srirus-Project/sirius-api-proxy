//! Resource snapshots of a client.

use crate::tests::support::{
    cdn_fixture, cdn_reply, client, config, fixture, global_snapshot_config, global_version_reply,
    maintenance_reply, Reply,
};
use serde_json::json;
use sirius_core::{error::AppError, region::Region, rpc::VERSION};
use std::collections::BTreeMap;

#[tokio::test]
async fn snapshot_is_version_pinned_and_invalid_rotation_marks_previous_stale() {
    let first = Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"hash1"}"#)
        .header("x-sirius-cred", "fixture-cdn-secret");
    let second = Reply::version()
        .header("x-asset-version", r#"{"version":"r2","iOS":"hash2"}"#)
        .header("x-sirius-cred", "rotated-secret");
    let f = fixture(vec![first, second]).await;
    let c = client(&f, config());
    c.call(VERSION, json!({})).await.unwrap();
    let v = c.snapshot().await.unwrap();
    assert_eq!(v["stale"], false);
    assert_eq!(v["snapshot"]["resource_version"], "r1");
    assert_eq!(v["snapshot"]["master_version"], "master-fixture");
    assert!(!v.to_string().contains("fixture-cdn-secret"));
    c.call(VERSION, json!({})).await.unwrap();
    let v = c.snapshot().await.unwrap();
    assert_eq!(v["stale"], true);
    assert_eq!(v["snapshot"]["resource_version"], "r1");
}

#[tokio::test]
async fn unknown_cdn_never_produces_a_ready_snapshot() {
    let f = fixture(vec![Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"h1"}"#)
        .header("x-sirius-env", "https://unconfigured.example")])
    .await;
    let c = client(&f, config());
    c.call(VERSION, json!({})).await.unwrap();
    assert!(c.snapshot().await.is_err());
}

/// Whoever asks for a snapshot can wait for the end of a maintenance, but has to report a failure.
#[tokio::test]
async fn snapshot_refresh_tells_maintenance_from_a_missing_snapshot() {
    let cdn = cdn_fixture(vec![]).await;
    let jp = Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"hash1"}"#)
        .header("x-sirius-cred", "fixture-cdn-secret");
    let global = global_version_reply("master-fixture", "1.0.0.104");
    for (settings, answer) in [
        (config(), jp),
        (global_snapshot_config(Region::Hk, &cdn.url), global),
    ] {
        // The game refuses the call, or says it beside an answer that is complete.
        for reply in [
            maintenance_reply("2"),
            answer.header("x-sirius-error-code", "UNDER_MAINTENANCE"),
        ] {
            let game = fixture(vec![reply]).await;
            let c = client(&game, settings.clone());
            assert!(matches!(
                c.refresh_resource_snapshot().await,
                Err(AppError::Maintenance(_))
            ));
        }
    }
    assert!(cdn.received.lock().unwrap().is_empty());
    let game = fixture(vec![Reply::version()]).await;
    assert!(matches!(
        client(&game, config()).refresh_resource_snapshot().await,
        Err(AppError::SnapshotUnavailable)
    ));
}

const SYNTHETIC_CATALOG_HASH: &str = "0123456789abcdef0123456789abcdef";

#[tokio::test]
async fn global_resource_snapshot_uses_version_body_and_anonymous_catalog_hash() {
    for region in [Region::Hk, Region::En, Region::Kr] {
        let n = region.name();
        // The client trims the body; case is normalized.
        let cdn = cdn_fixture(vec![
            cdn_reply(format!(" {}\r\n", SYNTHETIC_CATALOG_HASH.to_uppercase()).into_bytes()),
            cdn_reply(b"fedcba9876543210fedcba9876543210".to_vec()),
        ])
        .await;
        let reply = |rv: &str| {
            global_version_reply("master-fixture", rv).header("x-asset-version", "unknown")
        };
        let game = fixture(vec![
            reply("1.0.0.104"),
            reply("1.0.0.104"),
            reply("1.0.0.105"),
        ])
        .await;
        let c = client(&game, global_snapshot_config(region, &cdn.url));
        let snapshot = c.refresh_resource_snapshot().await.unwrap();
        let value = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(value["schema_version"], 3, "{n}");
        assert_eq!(value["region"], n);
        assert_eq!(value["platform"], "Android");
        assert_eq!(value["protocol_version"], "1.0.3");
        assert_eq!(value["master_version"], "master-fixture");
        assert_eq!(value["resource_version"], "1.0.0.104");
        assert_eq!(value["platform_hash"], SYNTHETIC_CATALOG_HASH);
        assert_eq!(value["effective_cdn_root"], cdn.url);
        assert_eq!(value["credential_ref"], "");
        assert_eq!(value["cdn_authorization"], "none");
        assert_eq!(value["catalog_layout"], "global");
        assert_eq!(
            value["catalog_url"],
            format!("{}/asset/Android/catalog_1.0.0.104.bin", cdn.url)
        );
        assert_eq!(
            value["bundle_base_url"],
            format!("{}/asset/Android", cdn.url)
        );
        // The internal snapshot route reuses the build; the hash is memoized per version.
        let served = c.snapshot().await.unwrap();
        assert_eq!(served["stale"], false);
        assert_eq!(served["snapshot"], value);
        let again = c.refresh_resource_snapshot().await.unwrap();
        assert_eq!(again.platform_hash, SYNTHETIC_CATALOG_HASH);
        assert!(again.observed_at >= snapshot.observed_at);
        assert_eq!(cdn.received.lock().unwrap().len(), 1);
        // A new resource version fetches its own catalog hash.
        let newer = c.refresh_resource_snapshot().await.unwrap();
        assert_eq!(newer.resource_version, "1.0.0.105");
        assert_eq!(newer.platform_hash, "fedcba9876543210fedcba9876543210");
        let seen = cdn.received.lock().unwrap();
        assert_eq!(
            seen.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            [
                "/asset/Android/catalog_1.0.0.104.hash",
                "/asset/Android/catalog_1.0.0.105.hash"
            ]
        );
        assert!(seen
            .iter()
            .all(|(_, headers, _)| !headers.contains_key("authorization")));
    }
}

#[tokio::test]
async fn global_resource_snapshot_rejects_unknown_versions_bad_hashes_and_other_roots() {
    // `unknown`, a missing body field and unsafe values never reach the CDN.
    for resource in ["unknown", "", "../1"] {
        let cdn = cdn_fixture(vec![]).await;
        let game = fixture(vec![global_version_reply("master-fixture", resource)]).await;
        let c = client(&game, global_snapshot_config(Region::En, &cdn.url));
        assert!(matches!(
            c.refresh_resource_snapshot().await,
            Err(AppError::SnapshotUnavailable)
        ));
        assert!(c.snapshot().await.is_err());
        assert!(cdn.received.lock().unwrap().is_empty(), "{resource}");
    }
    // Invalid, oversized or missing `.hash` bodies produce no snapshot.
    let mut not_found = cdn_reply(Vec::new());
    not_found.http_status = 404;
    let mut redirect = cdn_reply(Vec::new());
    redirect.http_status = 302;
    redirect = redirect.header("location", "https://elsewhere.example/catalog.hash");
    for reply in [
        cdn_reply(b"not-a-hash".to_vec()),
        cdn_reply(format!("{SYNTHETIC_CATALOG_HASH}0").into_bytes()),
        cdn_reply(vec![b'a'; 300]),
        not_found,
        redirect,
    ] {
        let cdn = cdn_fixture(vec![reply]).await;
        let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")]).await;
        let c = client(&game, global_snapshot_config(Region::Kr, &cdn.url));
        assert!(matches!(
            c.refresh_resource_snapshot().await,
            Err(AppError::SnapshotUnavailable)
        ));
        assert!(c.snapshot().await.is_err());
        assert_eq!(cdn.received.lock().unwrap().len(), 1);
    }
    // A server-announced root is never followed.
    let cdn = cdn_fixture(vec![]).await;
    let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")
        .header("x-sirius-env", "https://other.example/prod/hk_other")])
    .await;
    let c = client(&game, global_snapshot_config(Region::Hk, &cdn.url));
    assert!(c.refresh_resource_snapshot().await.is_err());
    assert!(cdn.received.lock().unwrap().is_empty());
    // Without `resource_snapshot`, Global keeps reporting no snapshot and never calls the CDN.
    let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")]).await;
    let mut cfg = global_snapshot_config(Region::Hk, "https://cdn.example");
    cfg.resource_snapshot = None;
    let c = client(&game, cfg);
    assert!(c.refresh_resource_snapshot().await.is_err());
    assert!(c.snapshot().await.is_err());
}

#[tokio::test]
async fn global_basic_resource_snapshot_uses_only_the_configured_credential() {
    let cdn = cdn_fixture(vec![cdn_reply(SYNTHETIC_CATALOG_HASH.as_bytes().to_vec())]).await;
    let game = fixture(vec![global_version_reply("master-fixture", "1.0.0.104")]).await;
    let mut cfg = global_snapshot_config(Region::Hk, &cdn.url);
    let id = uuid::Uuid::new_v4().simple().to_string();
    let (user, pass) = (
        format!("SIRIUS_RS_USER_{id}"),
        format!("SIRIUS_RS_PASS_{id}"),
    );
    std::env::set_var(&user, "fixture-user");
    std::env::set_var(&pass, "fixture-global-secret");
    cfg.cdn_credential_env = BTreeMap::from([(cdn.url.clone(), pass.clone())]);
    let snapshot_config = cfg.resource_snapshot.as_mut().unwrap();
    snapshot_config.cdn_authorization = sirius_net::authorization::CdnAuthorization::Basic;
    snapshot_config.username_env = Some(user);
    let c = client(&game, cfg);
    let snapshot = c.refresh_resource_snapshot().await.unwrap();
    assert_eq!(snapshot.cdn_authorization, Some("basic"));
    assert_eq!(snapshot.credential_ref, pass);
    let text = serde_json::to_string(&snapshot).unwrap();
    assert!(!text.contains("fixture-global-secret") && !text.contains("fixture-user"));
    let seen = cdn.received.lock().unwrap();
    assert_eq!(
        seen[0].1["authorization"],
        format!(
            "Basic {}",
            base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                "fixture-user:fixture-global-secret"
            )
        )
    );
}

#[tokio::test]
async fn jp_snapshot_stays_schema_2_without_layout_fields() {
    let f = fixture(vec![Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"hash1"}"#)
        .header("x-sirius-cred", "fixture-cdn-secret")])
    .await;
    let c = client(&f, config());
    c.call(VERSION, json!({})).await.unwrap();
    let v = c.snapshot().await.unwrap();
    let snapshot = v["snapshot"].as_object().unwrap();
    assert_eq!(snapshot["schema_version"], 2);
    for field in [
        "catalog_layout",
        "catalog_url",
        "bundle_base_url",
        "cdn_authorization",
    ] {
        assert!(!snapshot.contains_key(field), "{field}");
    }
}
