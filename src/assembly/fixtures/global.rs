//! A region with one Global account, its game and its SDK.

use crate::config::{fixtures::global_config, Config};
use serde_json::{json, Value};
use sirius_core::region::Region;
use sirius_game::GameClient;
use sirius_testkit::{
    game_server::Fixture,
    global_game::{upstream, Upstream},
    sdk::{identity_file, sdk_mock, SdkMock},
};
use std::sync::Arc;

pub(crate) struct Env {
    _dir: tempfile::TempDir,
    _sdk: SdkMock,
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
        _sdk: sdk,
        script,
        f,
        cfg,
    }
}

pub(crate) fn status(c: &GameClient) -> Value {
    c.account_status().unwrap()["accounts"][0].clone()
}
