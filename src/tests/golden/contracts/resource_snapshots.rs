//! The resource snapshot that the asset updater reads. It rejects unknown fields.

use super::samples;
use crate::region::Region;
use sirius_internal::snapshot::ResourceSnapshot;

/// The updater compares `client_version` and `protocol_version` with its own configuration, so
/// their names and places are pinned like every other field.
#[test]
fn resource_snapshot_samples_keep_their_bytes() {
    let jp = ResourceSnapshot {
        schema_version: 2,
        region: Region::Jp,
        environment: "release".into(),
        platform: "iOS",
        client_version: "1.0.3".into(),
        protocol_version: "1.0.4".into(),
        master_version: Some("1.3.0/0123456789abcdef0123456789abcdef".into()),
        resource_version: "1.3.1".into(),
        platform_hash: "0123456789abcdef0123456789abcdef".into(),
        effective_cdn_root: "https://cdn.example".into(),
        credential_ref: "CDN_PASSWORD".into(),
        observed_at: "2026-01-02T03:04:05.123456Z".parse().unwrap(),
        source: "remote",
        catalog_layout: None,
        catalog_url: None,
        bundle_base_url: None,
        cdn_authorization: None,
    };
    let jp_without_master = ResourceSnapshot {
        platform: "Android",
        master_version: None,
        observed_at: "2026-01-02T03:04:05Z".parse().unwrap(),
        ..jp.clone()
    };
    let root = "https://cdn.example/prod/en_a";
    let global = |region, platform, credential: &str, authorization| ResourceSnapshot {
        schema_version: 3,
        region,
        environment: "production".into(),
        platform,
        client_version: "1.0.1".into(),
        protocol_version: "1.0.3".into(),
        master_version: Some("1.0.0.100".into()),
        resource_version: "1.0.0.104".into(),
        effective_cdn_root: root.into(),
        credential_ref: credential.into(),
        catalog_layout: Some("global"),
        catalog_url: Some(format!("{root}/asset/{platform}/catalog_1.0.0.104.bin")),
        bundle_base_url: Some(format!("{root}/asset/{platform}")),
        cdn_authorization: Some(authorization),
        ..jp.clone()
    };
    let snapshots = [
        jp.clone(),
        jp_without_master,
        global(Region::En, "Android", "", "none"),
        global(Region::Hk, "iOS", "CDN_PASSWORD", "basic"),
    ];
    let samples = samples("resource-snapshots.jsonl");
    assert_eq!(samples.len(), snapshots.len());
    for (sample, snapshot) in samples.iter().zip(snapshots) {
        assert_eq!(&serde_json::to_string(&snapshot).unwrap(), sample);
    }
}
