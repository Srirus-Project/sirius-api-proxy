//! Rejected account configurations.

use crate::{
    tests::support::{
        config, global_region_config,
        sdk::{app_key_env, device, identity_file, ACCESS_KEY, UID},
        write_private,
    },
    AccountConfig, GameClient, LoginConfig,
};
use serde_json::{json, Value};
use sirius_core::{error::AppError, region::Region};
use sirius_global_sdk::{OriginPolicy, SdkSessions};
use std::{collections::BTreeMap, path::PathBuf};

#[test]
fn configuration_rejects_unsafe_global_account_setups() {
    let dir = tempfile::tempdir().unwrap();
    let identity = identity_file(dir.path(), json!({}));
    let base = || {
        let mut cfg = global_region_config(Region::En);
        cfg.cdn_credential_env = BTreeMap::new();
        cfg.accounts.push(AccountConfig {
            name: "en-guest".into(),
            player_id_env: None,
            credential_env: None,
            credentials_file: None,
            global_identity_file: Some(identity.clone()),
        });
        cfg.global_login = Some(LoginConfig::default());
        cfg
    };
    assert!(base().validate(OriginPolicy::Official).is_ok());
    let mut cfg = base();
    cfg.session_lock = false;
    assert!(cfg.validate(OriginPolicy::Official).is_err());
    let mut cfg = base();
    cfg.global_login = None;
    assert!(cfg.validate(OriginPolicy::Official).is_err());
    for origin in [
        "https://example.com",
        "http://l11-sdk-login-intl.biligame.net",
        "https://l11-sdk-login-intl.biligame.net/",
    ] {
        let mut cfg = base();
        cfg.global_login.as_mut().unwrap().sdk_origin = origin.into();
        assert!(cfg.validate(OriginPolicy::Official).is_err(), "{origin}");
    }
    for mutate in [
        |l: &mut LoginConfig| l.max_logins_per_day = 0,
        |l: &mut LoginConfig| l.aegis_cooldown_seconds = 1,
        |l: &mut LoginConfig| l.sdk_timeout_ms = 10,
        |l: &mut LoginConfig| l.login_min_interval_seconds = 86_401,
        |l: &mut LoginConfig| l.concurrent_device_limit = 0,
    ] {
        let mut cfg = base();
        mutate(cfg.global_login.as_mut().unwrap());
        assert!(cfg.validate(OriginPolicy::Official).is_err());
    }
    // Static game credentials are JP only; identity files are Global only.
    let mut cfg = base();
    cfg.accounts[0].global_identity_file = None;
    cfg.accounts[0].credentials_file = Some(identity.clone());
    assert!(cfg.validate(OriginPolicy::Official).is_err());
    let mut cfg = base();
    cfg.accounts[0].player_id_env = Some("X".into());
    assert!(cfg.validate(OriginPolicy::Official).is_err());
    let mut cfg = base();
    cfg.accounts.clear();
    cfg.player_id_env = Some("A".into());
    cfg.player_credential_env = Some("B".into());
    assert!(cfg.validate(OriginPolicy::Official).is_err());
    let mut jp = config();
    jp.accounts.push(base().accounts[0].clone());
    assert!(jp.validate(OriginPolicy::Official).is_err());
    let mut jp = config();
    jp.global_login = Some(LoginConfig::default());
    assert!(jp.validate(OriginPolicy::Official).is_err());
    // YAML shape, including deny_unknown_fields.
    assert!(yaml_serde::from_str::<LoginConfig>(
        "sdk_origin: https://l12-sdk-login-intl.biligame.net\nmax_logins_per_day: 6\n"
    )
    .is_ok());
    assert!(yaml_serde::from_str::<LoginConfig>("area_id: 3\n").is_err());
    // Identity files: private, bounded, schema 1, no duplicate SDK identity in one region.
    let pool_config = |files: Vec<PathBuf>| {
        let mut cfg = base();
        cfg.accounts = files
            .into_iter()
            .enumerate()
            .map(|(i, path)| AccountConfig {
                name: format!("guest-{i}"),
                player_id_env: None,
                credential_env: None,
                credentials_file: None,
                global_identity_file: Some(path),
            })
            .collect();
        cfg
    };
    assert!(crate::accounts::Pool::load(&pool_config(vec![identity.clone()]), 1).is_ok());
    assert!(crate::accounts::Pool::load(
        &pool_config(vec![identity.clone(), identity_file(dir.path(), json!({}))]),
        1
    )
    .is_err());
    let write = |value: Value| {
        let path = dir
            .path()
            .join(format!("bad-{}.json", uuid::Uuid::new_v4().simple()));
        write_private(&path, &value);
        path
    };
    let good =
        json!({"schema": 1, "sdk": {"uid": UID, "access_key": ACCESS_KEY}, "device": device()});
    assert!(crate::accounts::Pool::load(&pool_config(vec![write(good.clone())]), 1).is_ok());
    let mut bad = Vec::new();
    for (pointer, value) in [
        ("/schema", json!(2)),
        ("/sdk/access_key", json!("")),
        ("/sdk/uid", json!(null)),
        ("/device/udid", json!("")),
        ("/device/unity_device_id", json!(" ")),
        ("/device/model", json!("line\nbreak")),
        ("/players", json!({"jp": {"expected_player_id": "x"}})),
        ("/extra", json!(1)),
    ] {
        let mut value_json = good.clone();
        if let Some(key) = pointer.strip_prefix('/').filter(|k| !k.contains('/')) {
            value_json[key] = value;
        } else {
            *value_json.pointer_mut(pointer).unwrap_or_else(|| {
                panic!("{pointer}");
            }) = value;
        }
        bad.push(write(value_json));
    }
    for path in bad {
        assert!(
            matches!(
                crate::accounts::Pool::load(&pool_config(vec![path.clone()]), 1),
                Err(AppError::Config(_))
            ),
            "{}",
            path.display()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let open = write(good);
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            crate::accounts::Pool::load(&pool_config(vec![open]), 1),
            Err(AppError::Config(message)) if message.contains("private")
        ));
    }
    // The SDK app key is required once an identity account exists.
    let mut cfg = base();
    cfg.global_login.as_mut().unwrap().sdk_app_key_env =
        format!("SIRIUS_UNSET_{}", uuid::Uuid::new_v4().simple());
    assert!(GameClient::new(cfg).is_err());
}

/// The configuration that the test constructors run with is not one a service accepts.
#[test]
fn services_and_their_configuration_check_refuse_a_loopback_sdk_origin() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = global_region_config(Region::En);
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
    cfg.validate(OriginPolicy::Official).unwrap();
    GameClient::new(cfg.clone()).unwrap();
    cfg.global_login.as_mut().unwrap().sdk_origin = "http://127.0.0.1:9".into();
    let refused = |error: Option<AppError>| {
        let text = error.unwrap().to_string();
        let setting = "invalid configuration: global_login.sdk_origin: ";
        assert!(text.starts_with(setting), "{text}");
    };
    refused(cfg.validate(OriginPolicy::Official).err());
    refused(GameClient::new(cfg.clone()).err());
    let sessions = SdkSessions::open(None).unwrap();
    refused(GameClient::with_sdk_sessions(cfg.clone(), sessions).err());
    GameClient::for_test(cfg);
}
