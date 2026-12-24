//! Regional configurations for tests, and those of the standalone registry. Their variables are set and
//! have contents of their own.

mod sections;

pub(crate) use sections::*;

use super::Config;
use sirius_core::{
    problems::{collect, ConfigProblems},
    region::Region,
};
use sirius_game::{AccountConfig, LoginConfig, ResourceSnapshotConfig};
use sirius_master::fixtures::registry_scope;
use sirius_master_pipeline::{fixtures::update_policy, hub::PublicationHub};
use sirius_net::authorization::CdnAuthorization;
use sirius_testkit::{
    env::{master_key_env, TempEnv},
    game_server::Fixture,
    sdk::{app_key_env, SdkMock},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

impl Config {
    /// The program judges the whole file, see `DeploymentConfig::validate`.
    pub(crate) fn validate(&self) -> Result<(), ConfigProblems> {
        collect(|problems| self.check(problems))
    }
}

/// JP without an account.
pub(crate) fn config() -> Config {
    let key = TempEnv::new("SIRIUS_TEST_CDN", "fixture-cdn-secret").keep();
    Config {
        master_database: None,
        master_git: None,
        master_notify: None,
        master_sync: None,
        node_routing: None,
        peer_token_env: None,
        client_auth: None,
        asset_dispatch: None,
        logging: None,
        region: Region::Jp,
        platform: None,
        protocol_directory: None,
        listen: Some("127.0.0.1:0".parse().unwrap()),
        internal_listen: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        environment: "release".into(),
        endpoint: "https://api.bang-dream-on.jp".into(),
        client_version: "1.0.3".into(),
        session_lock: true,
        upstream: Default::default(),
        response_cache: Default::default(),
        api_token_env: "unused".into(),
        internal_token_env: "unused".into(),
        internal_token_envs: Default::default(),
        accounts: Vec::new(),
        account_pool: Default::default(),
        global_login: None,
        player_id_env: None,
        player_credential_env: None,
        master_directory: None,
        master_retention: None,
        master_update: None,
        resource_snapshot: None,
        default_cdn_root: "https://static.bang-dream-on.jp".into(),
        cdn_credential_env: BTreeMap::from([("https://static.bang-dream-on.jp".into(), key)]),
    }
}

pub(crate) fn regional_config(region: Region) -> Config {
    let mut c = config();
    c.listen = None;
    c.region = region;
    if region != Region::Jp {
        c.endpoint = "https://api.example".into();
        c.default_cdn_root = "https://cdn.example".into();
        c.cdn_credential_env =
            BTreeMap::from([("https://cdn.example".into(), "UNSET_FIXTURE_CDN".into())]);
        c.client_version = "1.0.1".into();
    }
    let token = |prefix, kind| TempEnv::new(prefix, format!("{kind}-{}", region.name())).keep();
    c.api_token_env = token("SIRIUS_TEST_API", "public");
    c.internal_token_env = token("SIRIUS_TEST_INTERNAL", "internal");
    c
}

pub(crate) fn pool_config() -> Config {
    let mut c = config();
    for name in ["one", "two"] {
        let id = TempEnv::new("SIRIUS_POOL_ID", format!("player-{name}")).keep();
        let key = TempEnv::new("SIRIUS_POOL_KEY", format!("secret-{name}")).keep();
        c.accounts.push(AccountConfig {
            name: name.into(),
            player_id_env: Some(id),
            credential_env: Some(key),
            credentials_file: None,
            global_identity_file: None,
        });
    }
    c
}

pub(crate) fn single_account_config() -> Config {
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    cfg
}

/// A Global region with one guest account, which logs in at `sdk`.
pub(crate) fn global_config(region: Region, f: &Fixture, sdk: &SdkMock, identity: &Path) -> Config {
    let mut cfg = regional_config(region);
    cfg.endpoint = f.url.clone();
    cfg.cdn_credential_env = BTreeMap::new();
    cfg.accounts.push(AccountConfig {
        name: format!("{}-guest", region.name()),
        player_id_env: None,
        credential_env: None,
        credentials_file: None,
        global_identity_file: Some(identity.to_path_buf()),
    });
    cfg.global_login = Some(login_config(sdk));
    cfg
}
fn login_config(sdk: &SdkMock) -> LoginConfig {
    LoginConfig {
        sdk_origin: sdk.url.clone(),
        sdk_app_key_env: app_key_env(),
        login_min_interval_seconds: 0,
        ..LoginConfig::default()
    }
}

pub(crate) fn remote_master_config(cdn: &Fixture, directory: &Path) -> Config {
    remote_master_config_at(&cdn.url, directory)
}

pub(crate) fn remote_master_config_at(root: &str, directory: &Path) -> Config {
    let mut cfg = config();
    let reference = cfg.cdn_credential_env.values().next().unwrap().clone();
    cfg.default_cdn_root = root.into();
    cfg.cdn_credential_env = BTreeMap::from([(root.into(), reference)]);
    cfg.master_directory = Some(directory.into());
    let user = TempEnv::new("SIRIUS_UPDATE_USER", "fixture-user").keep();
    cfg.master_update = Some(update_policy(Some(user), master_key_env()));
    cfg
}

pub(crate) fn master_sync_config(origin: String, output: PathBuf) -> Config {
    let mut cfg = config();
    cfg.master_directory = Some(output);
    cfg.master_sync = Some(master_sync_settings(origin));
    cfg
}

/// Anonymous Global Master updater against a local mock CDN root.
pub(crate) fn global_master_config(region: Region, cdn_root: &str, directory: &Path) -> Config {
    let mut cfg = regional_config(region);
    cfg.default_cdn_root = cdn_root.into();
    cfg.cdn_credential_env = BTreeMap::new();
    cfg.master_directory = Some(directory.into());
    cfg.master_update = Some(update_policy(None, master_key_env()));
    cfg
}

/// Anonymous Global resource snapshots against a local mock CDN root.
pub(crate) fn global_snapshot_config(region: Region, cdn_root: &str) -> Config {
    let mut cfg = regional_config(region);
    cfg.default_cdn_root = cdn_root.into();
    cfg.cdn_credential_env = BTreeMap::new();
    cfg.resource_snapshot = Some(ResourceSnapshotConfig {
        cdn_authorization: CdnAuthorization::None,
        username_env: None,
        catalog_hash_ttl_seconds: 60,
        network: Default::default(),
    });
    cfg
}

/// The hub of a region whose workers a test runs without its routes.
pub(crate) fn publication_hub(cfg: &Config) -> Arc<PublicationHub> {
    Arc::new(PublicationHub::new(cfg.scope(), cfg.workers()))
}

pub(crate) fn standalone_registry_config(directory: PathBuf) -> sirius_registry::Config {
    let token = TempEnv::new("SIRIUS_REGISTRY_TEST", "owner-read").keep();
    sirius_registry::fixtures::files_config(registry_scope(), directory, token)
}

pub(crate) fn registry_owner_config(origin: String, directory: PathBuf) -> sirius_registry::Config {
    let mut cfg = standalone_registry_config(directory);
    std::env::set_var(&cfg.token_env, "registry-read");
    let admin = TempEnv::new("SIRIUS_REGISTRY_ADMIN", "registry-admin").keep();
    cfg.owner = Some(sirius_registry::fixtures::owner_config(
        master_sync_settings(origin),
        admin,
    ));
    cfg
}
