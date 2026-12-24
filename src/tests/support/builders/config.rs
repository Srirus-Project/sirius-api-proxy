//! Regional configurations, accounts, clients and what is built around a client.

use crate::{client::GameClient, config::Config, error::AppError, tests::support::Fixture};
use axum::Router;
use serde_json::{json, Value};
use sirius_api::fixtures::ServedRegion;
use sirius_http::health;
use sirius_master::admission::Gate;
use sirius_master_pipeline::hub::PublicationHub;
use sirius_testkit::env::TempEnv;
use std::{collections::BTreeMap, sync::Arc};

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
        region: crate::region::Region::Jp,
        platform: None,
        protocol_directory: crate::config::default_protocol_directory(),
        listen: Some("127.0.0.1:0".parse().unwrap()),
        tls: None,
        access_log: None,
        http_compression: None,
        environment: "release".into(),
        endpoint: "https://api.bang-dream-on.jp".into(),
        client_version: "1.0.3".into(),
        session_lock: true,
        upstream: Default::default(),
        response_cache: Default::default(),
        api_token_env: "unused".into(),
        internal_token_env: "unused".into(),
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

pub(crate) fn client(f: &Fixture, mut cfg: Config) -> Arc<GameClient> {
    cfg.endpoint = f.url.clone();
    GameClient::for_test(cfg.game_settings())
}

/// What the API serves for a region with the client of [`client`].
pub(crate) fn api_region(f: &Fixture, cfg: Config) -> ServedRegion {
    region_around(&cfg, client(f, cfg.clone()))
}
/// The same for a region that contacts no game in the test.
pub(crate) fn idle_region(cfg: &Config) -> ServedRegion {
    region_around(cfg, GameClient::new(cfg.game_settings()).unwrap())
}
/// The same around a client that the test uses on its own, too.
pub(crate) fn region_around(cfg: &Config, client: Arc<GameClient>) -> ServedRegion {
    region_with_gate(cfg, client, Gate::tables())
}
/// The same with a gate for Master tables that the test holds.
pub(crate) fn region_with_gate(
    cfg: &Config,
    client: Arc<GameClient>,
    tables: Gate,
) -> ServedRegion {
    ServedRegion::new(cfg.api_settings().unwrap(), cfg.workers(), client, tables).unwrap()
}
/// The routes of a service that has only this region, with the tokens `api` and `internal`.
pub(crate) fn service_routes(region: &ServedRegion) -> Router {
    health::router("sirius-api-proxy", crate::config::VERSION)
        .merge(region.router("api", "internal"))
}

/// The hub of a region whose workers a test runs without its routes.
pub(crate) fn publication_hub(cfg: &Config) -> Arc<PublicationHub> {
    Arc::new(PublicationHub::new(cfg.scope(), cfg.workers()))
}

pub(crate) fn regional_config(region: crate::region::Region) -> Config {
    let mut c = config();
    c.listen = None;
    c.region = region;
    if region != crate::region::Region::Jp {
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
        c.accounts.push(crate::accounts::AccountConfig {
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

pub(crate) async fn profile_call(c: &Arc<GameClient>) -> Result<Value, AppError> {
    c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
        .await
}
