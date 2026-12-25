//! Global accounts with an SDK mock and a scripted game.

use super::global_region_config;
use crate::{keepalive, AccountConfig, GameClient, GameSettings, LoginConfig};
use serde_json::{json, Value};
use sirius_core::region::Region;
use sirius_testkit::{
    game_server::Fixture,
    sdk::{app_key_env, identity_file, sdk_mock, SdkMock},
};
use std::{collections::BTreeMap, path::Path, sync::Arc};

pub(in crate::tests) use sirius_testkit::{
    global_game::{upstream, Upstream},
    protocol::global_pool,
};

pub(in crate::tests) fn global_config(
    region: Region,
    f: &Fixture,
    sdk: &SdkMock,
    identity: &Path,
) -> GameSettings {
    let mut cfg = global_region_config(region);
    cfg.endpoint = f.url.clone();
    cfg.cdn_credential_env = BTreeMap::new();
    cfg.accounts.push(AccountConfig {
        name: format!("{}-guest", region.name()),
        player_id_env: None,
        credential_env: None,
        credentials_file: None,
        global_identity_file: Some(identity.to_path_buf()),
    });
    cfg.global_login = Some(LoginConfig {
        sdk_origin: sdk.url.clone(),
        sdk_app_key_env: app_key_env(),
        login_min_interval_seconds: 0,
        ..LoginConfig::default()
    });
    cfg
}

pub(in crate::tests) struct Env {
    _dir: tempfile::TempDir,
    pub(in crate::tests) sdk: SdkMock,
    pub(in crate::tests) script: Arc<Upstream>,
    pub(in crate::tests) f: Fixture,
    pub(in crate::tests) cfg: GameSettings,
}

pub(in crate::tests) async fn env(region: Region) -> Env {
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

/// One check of the keepalive worker. Returns how many identities it has revalidated.
pub(in crate::tests) async fn sdk_keepalive(c: &Arc<GameClient>) -> usize {
    let worker = keepalive::Worker::for_client(c.clone()).unwrap();
    worker.check().await
}

pub(in crate::tests) fn status(c: &GameClient) -> Value {
    c.account_status().unwrap()["accounts"][0].clone()
}
