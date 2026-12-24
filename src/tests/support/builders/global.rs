//! Regional configurations of Global accounts.

use crate::{
    accounts::AccountConfig, client::GameClient, config::Config, global_account::LoginConfig,
    region::Region, tests::support::regional_config,
};
use serde_json::{json, Value};
use sirius_testkit::{
    game_server::Fixture,
    sdk::{app_key_env, identity_file, sdk_mock, SdkMock},
};
use std::{collections::BTreeMap, path::Path, sync::Arc};

pub(crate) use sirius_testkit::{
    global_game::{upstream, Upstream},
    protocol::global_pool,
};

fn login_config(sdk: &SdkMock) -> LoginConfig {
    LoginConfig {
        sdk_origin: sdk.url.clone(),
        sdk_app_key_env: app_key_env(),
        login_min_interval_seconds: 0,
        ..LoginConfig::default()
    }
}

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

pub(crate) struct Env {
    _dir: tempfile::TempDir,
    pub(crate) sdk: SdkMock,
    pub(crate) script: Arc<Upstream>,
    pub(crate) f: Fixture,
    pub(crate) cfg: Config,
}

pub(crate) async fn env(region: Region) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let sdk = sdk_mock().await;
    let script = Upstream::new(region.name());
    let f = upstream(script.clone()).await;
    let identity = identity_file(dir.path(), json!({}));
    let cfg = global_config(region, &f, &sdk, &identity);
    Env {
        _dir: dir,
        sdk,
        script,
        f,
        cfg,
    }
}

pub(crate) fn status(c: &GameClient) -> Value {
    c.account_status().unwrap()["accounts"][0].clone()
}
