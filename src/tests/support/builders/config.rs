//! Regional configurations, accounts and clients.

use crate::{client::GameClient, config::Config, error::AppError, tests::support::Fixture};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};

pub(crate) fn config() -> Config {
    let key = format!("SIRIUS_TEST_CDN_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&key, "fixture-cdn-secret");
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
    GameClient::for_test(cfg)
}

pub(crate) fn account_config() -> Config {
    let mut c = config();
    let id = format!("SIRIUS_RANK_ID_{}", uuid::Uuid::new_v4().simple());
    let credential = format!("{id}_SECRET");
    std::env::set_var(&id, "ranking-account");
    std::env::set_var(&credential, "ranking-secret");
    c.player_id_env = Some(id);
    c.player_credential_env = Some(credential);
    c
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
    let id = uuid::Uuid::new_v4().simple().to_string();
    c.api_token_env = format!("SIRIUS_TEST_API_{id}");
    c.internal_token_env = format!("SIRIUS_TEST_INTERNAL_{id}");
    std::env::set_var(&c.api_token_env, format!("public-{}", region.name()));
    std::env::set_var(&c.internal_token_env, format!("internal-{}", region.name()));
    c
}

pub(crate) fn pool_config() -> Config {
    let mut c = config();
    for name in ["one", "two"] {
        let id = format!("SIRIUS_POOL_{}", uuid::Uuid::new_v4().simple());
        let key = format!("{id}_KEY");
        std::env::set_var(&id, format!("player-{name}"));
        std::env::set_var(&key, format!("secret-{name}"));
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

pub(crate) fn strict_single_account_config() -> Config {
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    cfg.account_pool.failure_threshold = 1;
    cfg.account_pool.cooldown_seconds = 60;
    cfg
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
