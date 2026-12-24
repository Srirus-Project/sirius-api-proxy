//! The text of whole deployments: the regions of a file, their old names and what the root holds.

use crate::config::DeploymentConfig;
use serde_json::json;
use sirius_core::{
    region::{deprecated_alias_used, Platform, Region},
    scope::Scope,
};
use sirius_telemetry::{sink, Level};
use sirius_testkit::files::lf;

#[test]
fn hk_is_canonical_and_the_deprecated_alias_is_configuration_input_only() {
    assert_eq!(Region::Hk.name(), "hk");
    assert_eq!(Region::Hk.area_id(), Some("2"));
    assert_eq!(serde_json::to_value(Region::Hk).unwrap(), json!("hk"));
    assert_eq!(Region::from_name("hk"), Some(Region::Hk));
    assert_eq!(Region::from_name("tw"), None);
    // Wire formats (peer identities, hints, manifests, jobs) never accept the alias.
    assert!(serde_json::from_value::<Region>(json!("tw")).is_err());
    assert!(serde_json::from_value::<Scope>(
        json!({"region":"tw","environment":"release","platform":"Android"})
    )
    .is_err());
    // Configuration and CLI input accept it as hk.
    assert_eq!(Region::from_config_name("tw"), Some(Region::Hk));
    assert!(deprecated_alias_used());
    let example = include_str!("../../../docs/examples/hk.yaml");
    let legacy = example.replacen("\"region\": \"hk\"", "\"region\": \"tw\"", 1);
    assert_ne!(legacy, example);
    let parsed = DeploymentConfig::parse(&legacy).unwrap();
    assert_eq!(parsed.single().unwrap().config.region, Region::Hk);
    let standalone: sirius_registry::Config = yaml_serde::from_str(
        "listen: 127.0.0.1:0\ntoken_env: SIRIUS_UNUSED\nscope: {region: tw, environment: release, platform: Android}\nbackend: {kind: files, directory: data/hk/master}\n",
    )
    .unwrap();
    assert!(
        standalone.scope
            == Scope {
                region: Region::Hk,
                environment: "release".into(),
                platform: Platform::Android,
            }
    );
    assert!(yaml_serde::from_str::<sirius_registry::Config>(
        "listen: 127.0.0.1:0\ntoken_env: SIRIUS_UNUSED\nscope: {region: global, environment: release, platform: Android}\nbackend: {kind: files, directory: data/hk/master}\n",
    )
    .is_err());
    // One warning per process, after logging starts, that never spells the alias.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("application.log");
    let config = sirius_telemetry::Config {
        level: Level::Info,
        format: sink::Format::Json,
        output: sink::Output::File {
            path: path.clone(),
            rotation: sink::Rotation::Never,
            max_files: 1,
        },
        queue_capacity: 16,
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    let logged = tracing::subscriber::with_default(subscriber, || {
        [
            crate::config::warn_deprecated_alias(),
            crate::config::warn_deprecated_alias(),
        ]
    });
    drop(guard);
    assert_eq!(logged, [true, false]);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("deprecated_region_alias") && text.contains("WARN"));
    assert!(!text.contains("tw"));
}

#[test]
fn multi_region_alias_key_maps_to_hk_and_both_keys_are_rejected() {
    let source = include_str!("../../../sirius-multi-region-config.example.yaml");
    let example: yaml_serde::Value = yaml_serde::from_str(source).unwrap();
    // Rename the hk entry's key (and optionally its region) to the deprecated alias.
    let with_alias = |region: &str| {
        let mut value = example.clone();
        let regions = value["regions"].as_mapping_mut().unwrap();
        let mut hk = regions.remove("hk").unwrap();
        hk["region"] = region.into();
        regions.insert("tw".into(), hk);
        yaml_serde::to_string(&value).unwrap()
    };
    for text in [with_alias("tw"), with_alias("hk")] {
        match DeploymentConfig::parse(&text).unwrap() {
            DeploymentConfig::Multi(m) => {
                assert!(m.regions.keys().eq(["en", "hk", "jp", "kr"]));
                assert_eq!(m.regions["hk"].region, Region::Hk);
            }
            DeploymentConfig::Single(_) => panic!("multi-region example"),
        }
    }
    assert!(deprecated_alias_used());
    // Both spellings in one map are rejected, never merged.
    let mut value = example.clone();
    let hk = value["regions"]["hk"].clone();
    value["regions"]
        .as_mapping_mut()
        .unwrap()
        .insert("tw".into(), hk);
    let both = yaml_serde::to_string(&value).unwrap();
    let error = DeploymentConfig::parse(&both).err().unwrap().to_string();
    assert!(error.contains("hk"), "{error}");
    assert!(!error.contains("tw"), "{error}");
}

#[test]
fn http_compression_config_is_strict() {
    let single = lf(include_str!("../../../sirius-api-config.example.yaml"));
    let multi = lf(include_str!(
        "../../../sirius-multi-region-config.example.yaml"
    ));
    let registry = lf(include_str!("../../../docs/examples/master-registry.yaml"));
    let with = |base: &str, block: &str| format!("{base}\n{block}");
    for enabled in [true, false] {
        let block = format!("http_compression:\n  enabled: {enabled}\n");
        let DeploymentConfig::Single(c) = DeploymentConfig::parse(&with(&single, &block)).unwrap()
        else {
            panic!("single-region example");
        };
        assert_eq!(c.http_compression.unwrap().enabled, enabled);
        let DeploymentConfig::Multi(m) = DeploymentConfig::parse(&with(&multi, &block)).unwrap()
        else {
            panic!("multi-region example");
        };
        assert_eq!(m.http_compression.unwrap().enabled, enabled);
        let r: sirius_registry::Config = yaml_serde::from_str(&with(&registry, &block)).unwrap();
        assert_eq!(r.http_compression.unwrap().enabled, enabled);
    }
    for block in [
        "http_compression:\n  enabled: true\n  level: 9\n",
        "http_compression: {}\n",
        "http_compression:\n  enabled: \"true\"\n",
        "http_compression: true\n",
    ] {
        assert!(
            DeploymentConfig::parse(&with(&single, block)).is_err(),
            "{block}"
        );
        assert!(
            DeploymentConfig::parse(&with(&multi, block)).is_err(),
            "{block}"
        );
        assert!(
            yaml_serde::from_str::<sirius_registry::Config>(&with(&registry, block)).is_err(),
            "{block}"
        );
    }
}
