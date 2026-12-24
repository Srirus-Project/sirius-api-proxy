//! Settings for the tests of every crate that calls the game. The caller sets the variables that hold
//! their secrets.

use crate::GameSettings;
use sirius_core::region::{Platform, Region};
use std::{collections::BTreeMap, path::PathBuf};

/// JP without an account. `cdn_credential_env` names the variable of its CDN credential.
pub fn jp(protocol_directory: PathBuf, cdn_credential_env: String) -> GameSettings {
    let cdn_root = "https://static.bang-dream-on.jp";
    GameSettings {
        region: Region::Jp,
        platform: Platform::Ios,
        protocol_directory,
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
        default_cdn_root: cdn_root.into(),
        cdn_credential_env: BTreeMap::from([(cdn_root.into(), cdn_credential_env)]),
        user_agent: concat!("sirius-api-proxy/", env!("CARGO_PKG_VERSION")),
    }
}

/// A Global region without an account, with the platform and the bundle that it has by default. Its
/// CDN credential is missing.
pub fn global(region: Region, protocol_directory: PathBuf) -> GameSettings {
    let cdn_root = "https://cdn.example";
    let unset = "UNSET_FIXTURE_CDN".to_owned();
    GameSettings {
        region,
        platform: region.default_platform(),
        endpoint: "https://api.example".into(),
        client_version: "1.0.1".into(),
        default_cdn_root: cdn_root.into(),
        cdn_credential_env: BTreeMap::from([(cdn_root.into(), unset.clone())]),
        ..jp(protocol_directory, unset)
    }
}
