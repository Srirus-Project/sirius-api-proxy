//! Validation of one region.

use crate::{
    config::Config,
    error::AppError,
    tests::support::{
        client_auth_config, config, global_master_config, global_snapshot_config,
        master_sync_config, registry_owner_config, registry_scope, remote_master_config_at,
        CLIENT_KEY,
    },
};
use std::collections::BTreeMap;

#[test]
fn config_rejects_insecure_urls_credentials_paths_and_partial_accounts() {
    let c = config();
    assert!(c.validate().is_ok());
    for endpoint in [
        "http://example.com",
        "https://user:pass@example.com",
        "https://example.com/path",
        "https://example.com?x=1",
    ] {
        let mut c = c.clone();
        c.endpoint = endpoint.into();
        assert!(c.validate().is_err());
    }
    let mut c = c;
    c.player_id_env = Some("id".into());
    assert!(c.validate().is_err());
}

#[test]
fn updater_configuration_requires_output_and_bounded_interval() {
    let mut cfg = config();
    cfg.master_update = Some(crate::master_update::MasterUpdateConfig {
        network: Default::default(),
        cdn_authorization: Default::default(),
        username_env: Some("U".into()),
        key_hex_env: "K".into(),
        iv_hex_env: "I".into(),
        interval_seconds: 300,
    });
    assert!(cfg.validate().is_err());
    cfg.master_directory = Some("master-data".into());
    assert!(cfg.validate().is_ok());
    for seconds in [0, 59, 86401, u64::MAX] {
        cfg.master_update.as_mut().unwrap().interval_seconds = seconds;
        assert!(cfg.validate().is_err());
    }
}

#[test]
fn session_lock_defaults_on_and_accepts_explicit_opt_out() {
    let source = include_str!("../../../sirius-api-config.example.yaml");
    let omitted = source.replace("session_lock: true", "");
    assert!(
        yaml_serde::from_str::<Config>(&omitted)
            .unwrap()
            .session_lock
    );
    let opted_out = source.replace("session_lock: true", "session_lock: false");
    assert!(
        !yaml_serde::from_str::<Config>(&opted_out)
            .unwrap()
            .session_lock
    );
}

#[test]
fn region_config_defaults_and_reserved_cn_fail_closed() {
    use crate::region::{Platform, Region};
    let mut cfg = config();
    assert_eq!(cfg.region, Region::Jp);
    assert_eq!(cfg.platform(), Platform::Ios);
    cfg.region = Region::En;
    cfg.endpoint = "https://l14-prod-va-all-gs-sirius.bilibiligame.net".into();
    cfg.default_cdn_root = "https://cdn.example/prod/en_fixture".into();
    cfg.cdn_credential_env =
        BTreeMap::from([(cfg.default_cdn_root.clone(), "UNSET_EN_CDN".into())]);
    assert_eq!(cfg.platform(), Platform::Android);
    assert!(cfg.validate().is_ok());
    assert_eq!(
        cfg.protocol_path(),
        crate::config::default_global_protocol_directory()
    );
    cfg.region = Region::Cn;
    assert!(matches!(cfg.validate(), Err(AppError::Config(_))));
    assert!(yaml_serde::from_str::<crate::region::Region>("global").is_err());
    for bad in [
        "https://cdn.example/prod/../en",
        "https://cdn.example/prod/%2e%2e/en",
        "https://cdn.example/prod/en?token=x",
        "https://cdn.example/prod/en/",
        "https://cdn.example/a\\b",
    ] {
        assert!(!sirius_core::names::cdn_root(bad), "{bad}");
    }
}

#[test]
fn known_region_endpoints_cannot_be_relabelled() {
    use crate::region::Region;
    for (host, path, region) in [
        ("api.bang-dream-on.jp", "/", Region::Jp),
        (
            "l14-prod-hk-all-gs-sirius.gamerfusiontech.com",
            "/",
            Region::Hk,
        ),
        (
            "l14-prod-va-all-gs-sirius.bilibiligame.net",
            "/",
            Region::En,
        ),
        (
            "l14-prod-kr-all-gs-sirius.bilibiligame.net",
            "/",
            Region::Kr,
        ),
        (
            "l14-prod-sg-patch-sirius.bilibiligame.net",
            "/prod/en_fixture",
            Region::En,
        ),
        (
            "l14-prod-sg-patch-sirius.bilibiligame.net",
            "/prod/kr_fixture",
            Region::Kr,
        ),
    ] {
        for candidate in Region::ALL {
            assert_eq!(
                candidate.matches_known_service(host, path),
                candidate == region
            );
        }
    }
    let mut cfg = config();
    cfg.region = Region::Hk;
    assert!(matches!(cfg.validate(), Err(AppError::Config(_))));
}

#[test]
fn client_auth_secrets_are_bounded_and_independent() {
    let mut cfg = config();
    let auth = client_auth_config(5432);
    cfg.client_auth = Some(auth.clone());
    cfg.validate().unwrap();
    let mut shared = cfg.clone();
    shared.client_auth.as_mut().unwrap().signing_key_env = shared.api_token_env.clone();
    assert!(shared.validate().is_err());
    for change in [
        |a: &mut crate::client_auth::Config| a.cache_seconds = 3601,
        |a: &mut crate::client_auth::Config| a.cache_entries = 0,
        |a: &mut crate::client_auth::Config| a.database.timeout_seconds = 0,
        |a: &mut crate::client_auth::Config| a.database.max_connections = 65,
        |a: &mut crate::client_auth::Config| a.database.host = "db.example/x".into(),
        |a: &mut crate::client_auth::Config| a.signing_key_env = "BAD-NAME".into(),
    ] {
        let mut bad = auth.clone();
        change(&mut bad);
        assert!(bad.validate().is_err());
    }
    let region = crate::region::Region::Jp;
    crate::client_auth::Authenticator::new(&auth, region, &[]).unwrap();
    std::env::set_var(&auth.signing_key_env, "too-short");
    assert!(crate::client_auth::Authenticator::new(&auth, region, &[]).is_err());
    std::env::set_var(&auth.signing_key_env, CLIENT_KEY);
    assert!(crate::client_auth::Authenticator::new(&auth, region, &[CLIENT_KEY.into()]).is_err());
    let yaml = "signing_key_env: K\ndatabase: {host: 127.0.0.1, database: d, username: u, password_env: P}\nunknown: 1\n";
    assert!(yaml_serde::from_str::<crate::client_auth::Config>(yaml).is_err());
}

/// Verified public server-list CDN roots (first line) and API origins per Global region.
const GLOBAL_SERVICES: [(crate::region::Region, &str, &str); 3] = [
    (
        crate::region::Region::Hk,
        "https://l12-prod-hk-all-gs-sirius.gamerfusiontech.com",
        "https://l14-prod-hk-patch-sirius.gamerfusiontech.com/prod/hk_27f3c91e8b62d6056c7a19f2e83b6d10",
    ),
    (
        crate::region::Region::En,
        "https://l14-prod-va-all-gs-sirius.bilibiligame.net",
        "https://l14-prod-sg-patch-sirius.bilibiligame.net/prod/en_3e8a72c5f1d9066b9a37c2e85f619db0",
    ),
    (
        crate::region::Region::Kr,
        "https://l14-prod-kr-all-gs-sirius.bilibiligame.net",
        "https://l14-prod-sg-patch-sirius.bilibiligame.net/prod/kr_461b4e9a7c2385f0e2d966a1b73c8f52",
    ),
];

#[test]
fn global_master_cdn_authorization_is_explicit_and_jp_keeps_its_credential() {
    use crate::region::Region;
    use sirius_net::authorization::CdnAuthorization;
    let root = tempfile::tempdir().unwrap();
    for (region, endpoint, cdn) in GLOBAL_SERVICES {
        let mut cfg = global_master_config(region, cdn, &root.path().join(region.name()));
        cfg.endpoint = endpoint.into();
        cfg.validate().unwrap();
        // A credential for the anonymous root is ambiguous; a username is meaningless.
        let mut bad = cfg.clone();
        bad.cdn_credential_env = BTreeMap::from([(cdn.into(), "SIRIUS_UNUSED_CDN".into())]);
        assert!(bad.validate().is_err());
        let mut bad = cfg.clone();
        bad.master_update.as_mut().unwrap().username_env = Some("SIRIUS_UNUSED_USER".into());
        assert!(bad.validate().is_err());
        // Basic remains available for Global, but requires the credential reference.
        let mut basic = cfg.clone();
        let update = basic.master_update.as_mut().unwrap();
        update.cdn_authorization = CdnAuthorization::Basic;
        update.username_env = Some("SIRIUS_UNUSED_USER".into());
        assert!(basic.validate().is_err());
        basic.cdn_credential_env = BTreeMap::from([(cdn.into(), "SIRIUS_UNUSED_CDN".into())]);
        basic.validate().unwrap();
        // Discovery-only Global profiles no longer need a CDN credential reference.
        let mut discovery = cfg.clone();
        discovery.master_update = None;
        discovery.master_directory = None;
        discovery.validate().unwrap();
        // Region-mismatched CDN roots stay rejected.
        for (other, _, other_cdn) in GLOBAL_SERVICES {
            if other != region {
                let mut wrong = cfg.clone();
                wrong.default_cdn_root = other_cdn.into();
                assert!(wrong.validate().is_err());
            }
        }
        // CN stays reserved.
        let mut cn = cfg.clone();
        cn.region = Region::Cn;
        assert!(cn.validate().is_err());
    }
    // JP Master always requires Basic with its credential reference.
    let jp = remote_master_config_at("https://static.bang-dream-on.jp", root.path());
    jp.validate().unwrap();
    let parsed: crate::master_update::MasterUpdateConfig = yaml_serde::from_str(
        "username_env: U\nkey_hex_env: K\niv_hex_env: I\ninterval_seconds: 60\n",
    )
    .unwrap();
    assert_eq!(parsed.cdn_authorization, CdnAuthorization::Basic);
    let mut anonymous = jp.clone();
    let update = anonymous.master_update.as_mut().unwrap();
    update.cdn_authorization = CdnAuthorization::None;
    update.username_env = None;
    assert!(anonymous.validate().is_err());
    anonymous.cdn_credential_env.clear();
    assert!(anonymous.validate().is_err());
    let mut missing = jp.clone();
    missing.cdn_credential_env.clear();
    assert!(missing.validate().is_err());
    let mut missing = jp.clone();
    missing.master_update.as_mut().unwrap().username_env = None;
    assert!(missing.validate().is_err());
    let mut discovery = jp.clone();
    discovery.master_update = None;
    discovery.cdn_credential_env.clear();
    assert!(discovery.validate().is_err());
}

#[test]
fn resource_snapshot_authorization_is_explicit_and_jp_keeps_schema_2() {
    use crate::region::Region;
    use sirius_net::authorization::CdnAuthorization;
    let root = "https://l14-prod-sg-patch-sirius.bilibiligame.net/prod/en_fixture";
    let valid = global_snapshot_config(Region::En, root);
    assert!(valid.validate().is_ok());
    // none + a credential reference for the root is ambiguous.
    let mut cfg = valid.clone();
    cfg.cdn_credential_env = BTreeMap::from([(root.into(), "SIRIUS_X".into())]);
    assert!(cfg.validate().is_err());
    // basic needs username_env and a credential reference.
    cfg.resource_snapshot.as_mut().unwrap().cdn_authorization = CdnAuthorization::Basic;
    assert!(cfg.validate().is_err());
    cfg.resource_snapshot.as_mut().unwrap().username_env = Some("SIRIUS_U".into());
    assert!(cfg.validate().is_ok());
    cfg.cdn_credential_env.clear();
    assert!(cfg.validate().is_err());
    // none rejects username_env; TTL is bounded.
    let mut cfg = valid.clone();
    cfg.resource_snapshot.as_mut().unwrap().username_env = Some("SIRIUS_U".into());
    assert!(cfg.validate().is_err());
    for ttl in [0, 9, 301] {
        let mut cfg = valid.clone();
        cfg.resource_snapshot
            .as_mut()
            .unwrap()
            .catalog_hash_ttl_seconds = ttl;
        assert!(cfg.validate().is_err(), "{ttl}");
    }
    // JP keeps its x-asset-version snapshots; the Global section is refused there.
    let mut jp = config();
    jp.resource_snapshot = valid.resource_snapshot.clone();
    assert!(jp.validate().is_err());
    let parsed: crate::game_settings::ResourceSnapshotConfig =
        yaml_serde::from_str("cdn_authorization: none\n").unwrap();
    assert_eq!(parsed.cdn_authorization, CdnAuthorization::None);
    assert_eq!(parsed.catalog_hash_ttl_seconds, 60);
    assert!(
        yaml_serde::from_str::<crate::game_settings::ResourceSnapshotConfig>("layout: x\n")
            .is_err()
    );
}

#[test]
fn retention_config_bounds() {
    use crate::master_registry::Retention;
    for (keep, valid) in [
        (0, false),
        (1, false),
        (2, true),
        (10_000, true),
        (10_001, false),
    ] {
        assert_eq!(
            Retention {
                keep_snapshots: keep
            }
            .valid(),
            valid
        );
    }
    assert!(yaml_serde::from_str::<Retention>("keep_snapshots: 2\nextra: 1\n").is_err());
    assert!(yaml_serde::from_str::<Retention>("keep_snapshots: -1\n").is_err());
    let keep = |n| Some(Retention { keep_snapshots: n });
    let directory = tempfile::tempdir().unwrap();
    // Root profile: a directory and a writer in this process are both required.
    let mut cfg = config();
    cfg.master_retention = keep(20);
    assert!(cfg.validate().is_err());
    cfg.master_directory = Some(directory.path().join("master"));
    assert!(cfg.validate().is_err());
    let mut cfg = master_sync_config("http://127.0.0.1:9".into(), directory.path().join("master"));
    cfg.validate().unwrap();
    for (n, ok) in [(1, false), (2, true), (10_000, true), (10_001, false)] {
        cfg.master_retention = keep(n);
        assert_eq!(cfg.validate().is_ok(), ok, "{n}");
    }
    let mut cfg = remote_master_config_at("https://cdn.example.invalid", directory.path());
    cfg.master_retention = keep(2);
    let parsed = cfg.validate();
    cfg.master_retention = None;
    assert_eq!(parsed.is_ok(), cfg.validate().is_ok());
    // Registry owner: retention applies only where synchronization writes snapshots.
    let mut owner =
        registry_owner_config("http://127.0.0.1:9".into(), directory.path().join("owner"))
            .owner
            .unwrap();
    let build = |owner: &crate::registry_owner::Config| {
        crate::registry_owner::Worker::new(crate::registry_owner::Settings {
            policy: owner.clone(),
            scope: registry_scope(),
            directory: directory.path().join("owner"),
            database: None,
            source_token: Some("owner-read".into()),
        })
    };
    owner.retention = keep(2);
    assert!(build(&owner).is_ok());
    owner.retention = keep(1);
    assert!(build(&owner).is_err());
    owner.retention = keep(2);
    owner.source = None;
    owner.local_interval_seconds = Some(300);
    assert!(build(&owner).is_err());
    let parsed: crate::registry_owner::Config =
        yaml_serde::from_str("internal_token_env: X\nretention:\n  keep_snapshots: 5\n").unwrap();
    assert_eq!(parsed.retention.unwrap().keep_snapshots, 5);
    assert!(yaml_serde::from_str::<crate::registry_owner::Config>(
        "internal_token_env: X\nretention:\n  keep: 5\n"
    )
    .is_err());
}
