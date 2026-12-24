//! Settings and status of the workers that produce or publish data.

use crate::{
    adapters::GameMasterTargets,
    config::Config,
    error::AppError,
    master_database_worker, master_git_worker, master_notify,
    master_sync::Syncer,
    master_update::{MasterUpdater, UpdateError},
    region_runtime::RegionRuntime,
    tests::support::{config, regional_config, Fixture},
};
#[cfg(unix)]
use serde_json::Value;
use sirius_core::scope::Scope;
use sirius_master_pipeline::hub::PublicationHub;
use sirius_testkit::{
    env::{master_key_env, TempEnv},
    postgres,
};
#[cfg(unix)]
use std::time::Duration;
use std::{collections::BTreeMap, sync::Arc};

/// The updater of a region, connected to its client as in the service.
pub(crate) fn master_updater(
    cfg: &Config,
    region: &RegionRuntime,
) -> Result<Arc<MasterUpdater>, UpdateError> {
    let targets = Box::new(GameMasterTargets(region.client().clone()));
    MasterUpdater::new(cfg.update_settings()?, targets, region.hub().clone())
}

/// The other workers of a region around its hub, as in the service.
pub(crate) fn region_syncer(cfg: &Config, hub: Arc<PublicationHub>) -> Arc<Syncer> {
    Syncer::new(cfg.sync_settings().unwrap(), Some(hub)).unwrap()
}
pub(crate) fn region_git_worker(
    cfg: &Config,
    hub: Arc<PublicationHub>,
) -> master_git_worker::Worker {
    master_git_worker::Worker::new(cfg.git_settings().unwrap(), hub).unwrap()
}
pub(crate) fn region_notifier(cfg: &Config, hub: Arc<PublicationHub>) -> master_notify::Worker {
    master_notify::Worker::new(cfg.notify_settings().unwrap(), hub).unwrap()
}
pub(crate) fn region_database_worker(
    cfg: &Config,
    hub: Arc<PublicationHub>,
) -> master_database_worker::Worker {
    master_database_worker::Worker::new(cfg.database_settings().unwrap(), hub).unwrap()
}
/// The syncer of a registry owner: it reports to no hub.
pub(crate) fn standalone_syncer(
    policy: crate::master_sync::Config,
    scope: Scope,
    directory: std::path::PathBuf,
    retention: Option<crate::master_registry::Retention>,
) -> Result<Arc<Syncer>, AppError> {
    let settings = crate::master_sync::Settings {
        token: policy.token()?,
        policy,
        scope,
        directory,
        retention,
    };
    Syncer::new(settings, None)
}

pub(crate) fn remote_master_config(cdn: &Fixture, directory: &std::path::Path) -> Config {
    remote_master_config_at(&cdn.url, directory)
}

pub(crate) fn remote_master_config_at(root: &str, directory: &std::path::Path) -> Config {
    let mut cfg = config();
    let reference = cfg.cdn_credential_env.values().next().unwrap().clone();
    cfg.default_cdn_root = root.into();
    cfg.cdn_credential_env = BTreeMap::from([(root.into(), reference)]);
    cfg.master_directory = Some(directory.into());
    let (key_hex_env, iv_hex_env) = master_key_env();
    cfg.master_update = Some(crate::master_update::MasterUpdateConfig {
        network: Default::default(),
        cdn_authorization: Default::default(),
        username_env: Some(TempEnv::new("SIRIUS_UPDATE_USER", "fixture-user").keep()),
        key_hex_env,
        iv_hex_env,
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
    crate::master_sync::Config {
        origin,
        token_env: TempEnv::new("SIRIUS_MASTER_SYNC_TEST", "owner-read").keep(),
        regional_paths: false,
        allow_http: true,
        interval_seconds: 60,
        timeout_seconds: 5,
        request_timeout_ms: 2000,
    }
}

pub(crate) fn notification_policy(origin: String) -> crate::master_notify::Config {
    crate::master_notify::Config {
        targets: vec![crate::master_notify::TargetConfig {
            name: "consumer".into(),
            origin,
            token_env: TempEnv::new("SIRIUS_NOTIFY_TEST", "consumer-admin").keep(),
            regional_paths: false,
            allow_http: true,
        }],
        interval_seconds: 3600,
        request_timeout_ms: 1000,
    }
}

#[cfg(unix)]
pub(crate) async fn wait_git_status(
    hub: &PublicationHub,
    status: &str,
    different: Option<&str>,
) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let value = hub.git_status();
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

/// Valid settings for tests that reach no server or name another port.
pub(crate) fn master_database_config() -> crate::master_database::Config {
    sirius_master_db::fixtures::local_config(
        postgres::DATABASE,
        postgres::USER,
        postgres::PASSWORD_ENV,
    )
}
/// The server of the ignored tests.
pub(crate) fn test_database() -> crate::master_database::Config {
    let mut config = master_database_config();
    config.port = postgres::port();
    config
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
    cfg.master_update = Some(crate::master_update::MasterUpdateConfig {
        network: Default::default(),
        cdn_authorization: sirius_net::authorization::CdnAuthorization::None,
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
    cfg.resource_snapshot = Some(crate::game_settings::ResourceSnapshotConfig {
        cdn_authorization: sirius_net::authorization::CdnAuthorization::None,
        username_env: None,
        catalog_hash_ttl_seconds: 60,
        network: Default::default(),
    });
    cfg
}
