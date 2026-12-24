//! Download settings of the updater and the resource snapshot.

#[test]
fn master_network_configuration_is_bounded_and_old_yaml_keeps_defaults() {
    let old: crate::master_update::MasterUpdateConfig = yaml_serde::from_str(
        "username_env: U\nkey_hex_env: K\niv_hex_env: I\ninterval_seconds: 60",
    )
    .unwrap();
    // Master downloads retry by default (3 attempts), also when the block is partly written.
    assert_eq!(old.network.attempts, 3);
    assert_eq!(old.network.retry_delay_ms, 250);
    assert_eq!(old.network.update_timeout_seconds, 600);
    assert!(old.network.proxy_url_env.is_none());
    let partial: crate::master_update::MasterUpdateConfig = yaml_serde::from_str(
        "username_env: U\nkey_hex_env: K\niv_hex_env: I\ninterval_seconds: 60\nnetwork:\n  request_timeout_ms: 5000",
    )
    .unwrap();
    assert_eq!(partial.network.attempts, 3);
    assert_eq!(partial.network.request_timeout_ms, 5_000);
    let single: crate::master_update::MasterUpdateConfig = yaml_serde::from_str(
        "username_env: U\nkey_hex_env: K\niv_hex_env: I\ninterval_seconds: 60\nnetwork:\n  attempts: 1",
    )
    .unwrap();
    assert_eq!(single.network.attempts, 1);
    // A 1.2.3 block that only lowers the retry cap stays valid.
    let capped: crate::master_update::Network =
        yaml_serde::from_str("max_retry_delay_ms: 500").unwrap();
    assert!(capped.validate().is_ok());
    // A written but empty value is an error, not the default.
    for yaml in ["attempts: ~", "request_timeout_ms:"] {
        assert!(
            yaml_serde::from_str::<crate::master_update::Network>(yaml).is_err(),
            "{yaml}"
        );
    }
    // Other network blocks (the resource snapshot `.hash` request) keep one attempt.
    let snapshot: crate::game_settings::ResourceSnapshotConfig =
        yaml_serde::from_str("network:\n  request_timeout_ms: 5000").unwrap();
    assert_eq!(snapshot.network.attempts, 1);
    let snapshot: crate::game_settings::ResourceSnapshotConfig =
        yaml_serde::from_str("{}").unwrap();
    assert_eq!(snapshot.network.attempts, 1);
    for yaml in [
        "attempts: 0",
        "attempts: 9",
        "request_timeout_ms: 99",
        "connect_timeout_ms: 300001",
        "update_timeout_seconds: 0",
        "retry_delay_ms: 0",
        "max_retry_delay_ms: 1",
        "proxy_authorization_env: AUTH",
        "proxy_url_env: 'bad name'",
    ] {
        let network: crate::master_update::Network = yaml_serde::from_str(yaml).unwrap();
        assert!(network.validate().is_err(), "{yaml}");
    }
    assert!(yaml_serde::from_str::<crate::master_update::Network>("password: ignored").is_err());
}
