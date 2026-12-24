//! What the configuration of a region gives to its game client.

use crate::config::fixtures::regional_config;
use serde_json::json;
use sirius_core::region::{Platform, Region};
use sirius_game::{AccountConfig, LoginConfig};
use sirius_testkit::{
    paths::{protocol_directory, workspace_root},
    sdk::{app_key_env, identity_file},
};
use std::collections::BTreeMap;

/// The transcripts in `tests/fixtures/game-wire` have this name without its version.
#[test]
fn the_game_client_names_this_program_and_its_version() {
    let expected = format!("sirius-api-proxy/{}", env!("CARGO_PKG_VERSION"));
    for region in [Region::Jp, Region::En] {
        assert_eq!(regional_config(region).game_settings().user_agent, expected);
    }
}

/// What a region leaves out is settled before the client gets it: the client has no defaults that
/// depend on the region.
#[test]
fn the_game_client_gets_the_platform_and_the_bundle_of_its_region() {
    for (region, platform, family) in [
        (Region::Jp, Platform::Ios, "jp"),
        (Region::Hk, Platform::Android, "global"),
        (Region::En, Platform::Android, "global"),
        (Region::Kr, Platform::Android, "global"),
    ] {
        let settings = regional_config(region).game_settings();
        assert_eq!((settings.region, settings.platform), (region, platform));
        assert_eq!(
            workspace_root().join(settings.protocol_directory),
            protocol_directory(family)
        );
    }
}

/// The client itself refuses it too, but a configuration is judged without building one.
#[test]
fn a_configuration_with_a_loopback_sdk_origin_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = regional_config(Region::En);
    cfg.cdn_credential_env = BTreeMap::new();
    cfg.accounts.push(AccountConfig {
        name: "en-guest".into(),
        player_id_env: None,
        credential_env: None,
        credentials_file: None,
        global_identity_file: Some(identity_file(dir.path(), json!({}))),
    });
    cfg.global_login = Some(LoginConfig {
        sdk_app_key_env: app_key_env(),
        ..LoginConfig::default()
    });
    cfg.validate().unwrap();
    cfg.global_login.as_mut().unwrap().sdk_origin = "http://127.0.0.1:9".into();
    let refused = cfg.validate().unwrap_err().to_string();
    assert!(
        refused.starts_with("global_login.sdk_origin: "),
        "{refused}"
    );
}
