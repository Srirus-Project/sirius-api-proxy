//! Bounds of the Global login settings.

use crate::{global_account::LoginConfig, global_sdk::OriginPolicy};
use std::path::{Path, PathBuf};

#[test]
fn sdk_state_settings_are_bounded() {
    let mut login = LoginConfig::default();
    assert!(login.state_directory.is_none());
    assert_eq!(login.sdk_refusal_retry_seconds, 86_400);
    login.validate(OriginPolicy::Official).unwrap();
    for retry in [3_599, 30 * 86_400 + 1] {
        login.sdk_refusal_retry_seconds = retry;
        assert!(login.validate(OriginPolicy::Official).is_err());
    }
    login.sdk_refusal_retry_seconds = 3_600;
    login.state_directory = Some(PathBuf::new());
    assert!(login.validate(OriginPolicy::Official).is_err());
    login.state_directory = Some("/var/lib/sirius/sdk".into());
    login.validate(OriginPolicy::Official).unwrap();
    let parsed: LoginConfig = yaml_serde::from_str(
        "state_directory: /data/sdk-sessions\nsdk_refusal_retry_seconds: 172800\n",
    )
    .unwrap();
    assert_eq!(
        parsed.state_directory.as_deref(),
        Some(Path::new("/data/sdk-sessions"))
    );
    assert_eq!(parsed.sdk_refusal_retry_seconds, 172_800);
    // Keepalive: 20 days by default, 1..28 days (the access_key lapses after 30).
    assert_eq!(login.sdk_keepalive_seconds, 20 * 86_400);
    for keepalive in [86_399, 28 * 86_400 + 1] {
        login.sdk_keepalive_seconds = keepalive;
        assert!(login.validate(OriginPolicy::Official).is_err());
    }
    login.sdk_keepalive_seconds = 86_400;
    login.validate(OriginPolicy::Official).unwrap();
    let parsed: LoginConfig = yaml_serde::from_str("sdk_keepalive_seconds: 604800\n").unwrap();
    assert_eq!(parsed.sdk_keepalive_seconds, 604_800);
}

#[test]
fn a_loopback_sdk_origin_is_refused_in_configuration() {
    let login = LoginConfig {
        sdk_origin: "http://127.0.0.1:9".into(),
        ..LoginConfig::default()
    };
    assert!(login.validate(OriginPolicy::Official).is_err());
    login.validate(OriginPolicy::Loopback).unwrap();
}
