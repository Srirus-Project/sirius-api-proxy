//! Settings and status of the workers that produce or publish data.

#[cfg(unix)]
use crate::client::GameClient;
use crate::{
    config::Config,
    tests::support::{config, master_key_env, regional_config, Fixture},
};
#[cfg(unix)]
use serde_json::Value;
use std::collections::BTreeMap;
#[cfg(unix)]
use std::time::Duration;

pub(crate) fn remote_master_config(cdn: &Fixture, directory: &std::path::Path) -> Config {
    remote_master_config_at(&cdn.url, directory)
}

pub(crate) fn remote_master_config_at(root: &str, directory: &std::path::Path) -> Config {
    let mut cfg = config();
    let reference = cfg.cdn_credential_env.values().next().unwrap().clone();
    cfg.default_cdn_root = root.into();
    cfg.cdn_credential_env = BTreeMap::from([(root.into(), reference)]);
    cfg.master_directory = Some(directory.into());
    let name = format!("SIRIUS_UPDATE_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(format!("{name}_USER"), "fixture-user");
    std::env::set_var(
        format!("{name}_KEY"),
        (0..32).map(|i| format!("{i:02x}")).collect::<String>(),
    );
    std::env::set_var(
        format!("{name}_IV"),
        (32..64).map(|i| format!("{i:02x}")).collect::<String>(),
    );
    cfg.master_update = Some(crate::config::MasterUpdateConfig {
        network: Default::default(),
        cdn_authorization: Default::default(),
        username_env: Some(format!("{name}_USER")),
        key_hex_env: format!("{name}_KEY"),
        iv_hex_env: format!("{name}_IV"),
        interval_seconds: 60,
    });
    cfg
}

pub(crate) fn master_sync_config(origin: String, output: std::path::PathBuf) -> Config {
    let mut cfg = config();
    cfg.master_directory = Some(output);
    cfg.master_sync = Some(master_sync_settings(origin));
    cfg
}
pub(crate) fn master_sync_settings(origin: String) -> crate::master_sync::Config {
    let token_env = format!("SIRIUS_MASTER_SYNC_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token_env, "owner-read");
    crate::master_sync::Config {
        origin,
        token_env,
        regional_paths: false,
        allow_http: true,
        interval_seconds: 60,
        timeout_seconds: 5,
        request_timeout_ms: 2000,
    }
}

pub(crate) fn notification_policy(origin: String) -> crate::master_notify::Config {
    let token_env = format!("SIRIUS_NOTIFY_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token_env, "consumer-admin");
    crate::master_notify::Config {
        targets: vec![crate::master_notify::TargetConfig {
            name: "consumer".into(),
            origin,
            token_env,
            regional_paths: false,
            allow_http: true,
        }],
        interval_seconds: 3600,
        request_timeout_ms: 1000,
    }
}

#[cfg(unix)]
pub(crate) async fn wait_git_status(
    game: &GameClient,
    status: &str,
    different: Option<&str>,
) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let value = game.master_git_status().await;
            if value["status"] == status
                && different.is_none_or(|old| {
                    value["last_success"]["commit"]
                        .as_str()
                        .is_some_and(|c| c != old)
                })
            {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

pub(crate) fn master_database_config() -> crate::master_database::Config {
    crate::master_database::Config {
        host: "127.0.0.1".into(),
        port: 5432,
        database: "sirius_test".into(),
        username: "postgres".into(),
        password_env: "SIRIUS_TEST_POSTGRES_PASSWORD".into(),
        root_certificate: None,
        plaintext_loopback: true,
        timeout_seconds: 10,
        read_timeout_seconds: None,
        keep_snapshots: 2,
        max_read_connections: 4,
    }
}

/// Anonymous Global Master updater against a local mock CDN root.
pub(crate) fn global_master_config(
    region: crate::region::Region,
    cdn_root: &str,
    directory: &std::path::Path,
) -> Config {
    let mut cfg = regional_config(region);
    cfg.default_cdn_root = cdn_root.into();
    cfg.cdn_credential_env = BTreeMap::new();
    cfg.master_directory = Some(directory.into());
    let (key_hex_env, iv_hex_env) = master_key_env();
    cfg.master_update = Some(crate::config::MasterUpdateConfig {
        network: Default::default(),
        cdn_authorization: crate::config::CdnAuthorization::None,
        username_env: None,
        key_hex_env,
        iv_hex_env,
        interval_seconds: 60,
    });
    cfg
}

/// Anonymous Global resource snapshots against a local mock CDN root.
pub(crate) fn global_snapshot_config(region: crate::region::Region, cdn_root: &str) -> Config {
    let mut cfg = regional_config(region);
    cfg.default_cdn_root = cdn_root.into();
    cfg.cdn_credential_env = BTreeMap::new();
    cfg.resource_snapshot = Some(crate::config::ResourceSnapshotConfig {
        cdn_authorization: crate::config::CdnAuthorization::None,
        username_env: None,
        catalog_hash_ttl_seconds: 60,
        network: Default::default(),
    });
    cfg
}
