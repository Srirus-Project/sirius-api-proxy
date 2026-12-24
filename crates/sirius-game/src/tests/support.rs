//! Settings and clients for the tests of this crate, and the fakes they talk to.

pub(super) mod global;

use crate::{AccountConfig, GameClient, GameSettings, ResourceSnapshotConfig, UpstreamConfig};
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    region::{Platform, Region},
    rpc::PROFILE,
};
use sirius_internal::{executor::LocalExecutor, peer::Operation};
use sirius_net::authorization::CdnAuthorization;
use sirius_testkit::{env::TempEnv, paths::protocol_directory};
use std::{collections::BTreeMap, sync::Arc};

pub(super) use sirius_testkit::{
    cdn::*, files::*, game_server::*, http::peer_http_server, protocol::*, proxy::*, relay::*,
    replies::*, sdk, tls::untrusted_tls_fixture,
};

/// JP without an account.
pub(super) fn config() -> GameSettings {
    let key = TempEnv::new("SIRIUS_TEST_CDN", "fixture-cdn-secret").keep();
    GameSettings {
        region: Region::Jp,
        platform: Platform::Ios,
        protocol_directory: protocol_directory("jp"),
        environment: "release".into(),
        endpoint: "https://api.bang-dream-on.jp".into(),
        client_version: "1.0.3".into(),
        session_lock: true,
        upstream: Default::default(),
        response_cache: Default::default(),
        accounts: Vec::new(),
        account_pool: Default::default(),
        global_login: None,
        player_id_env: None,
        player_credential_env: None,
        resource_snapshot: None,
        default_cdn_root: "https://static.bang-dream-on.jp".into(),
        cdn_credential_env: BTreeMap::from([("https://static.bang-dream-on.jp".into(), key)]),
        user_agent: concat!("sirius-api-proxy/", env!("CARGO_PKG_VERSION")),
    }
}

/// A Global region without an account, with the platform and the bundle that it has by default.
pub(super) fn global_region_config(region: Region) -> GameSettings {
    let mut c = config();
    c.region = region;
    c.platform = region.default_platform();
    c.protocol_directory = protocol_directory("global");
    c.endpoint = "https://api.example".into();
    c.default_cdn_root = "https://cdn.example".into();
    c.cdn_credential_env =
        BTreeMap::from([("https://cdn.example".into(), "UNSET_FIXTURE_CDN".into())]);
    c.client_version = "1.0.1".into();
    c
}

pub(super) fn client(f: &Fixture, mut cfg: GameSettings) -> Arc<GameClient> {
    cfg.endpoint = f.url.clone();
    GameClient::for_test(cfg)
}

/// A public read on this node, as a region without routing makes it.
pub(super) async fn public_call(
    c: &Arc<GameClient>,
    operation: Operation,
) -> Result<Value, AppError> {
    c.clone().run(&operation, None).await
}

pub(super) async fn profile_call(c: &Arc<GameClient>) -> Result<Value, AppError> {
    c.call(PROFILE, json!({"playerProfileId":"1"})).await
}

pub(super) fn account_config() -> GameSettings {
    let mut c = config();
    c.player_id_env = Some(TempEnv::new("SIRIUS_RANK_ID", "ranking-account").keep());
    c.player_credential_env = Some(TempEnv::new("SIRIUS_RANK_SECRET", "ranking-secret").keep());
    c
}

pub(super) fn pool_config() -> GameSettings {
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

pub(super) fn single_account_config() -> GameSettings {
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    cfg
}

pub(super) fn strict_single_account_config() -> GameSettings {
    let mut cfg = single_account_config();
    cfg.account_pool.failure_threshold = 1;
    cfg.account_pool.cooldown_seconds = 60;
    cfg
}

/// Anonymous Global resource snapshots against a local mock CDN root.
pub(super) fn global_snapshot_config(region: Region, cdn_root: &str) -> GameSettings {
    let mut cfg = global_region_config(region);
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

pub(super) fn memory_cache(ttl_ms: u64) -> sirius_cache::Config {
    sirius_cache::Config::Memory {
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::new(),
        ttl_ms,
        max_entries: 4,
        max_bytes: 8192,
        max_entry_bytes: 4096,
    }
}

pub(super) fn proxy_policy(url: &str) -> UpstreamConfig {
    UpstreamConfig {
        proxy_url_env: Some(TempEnv::new("TEST_PROXY", url).keep()),
        ..Default::default()
    }
}
