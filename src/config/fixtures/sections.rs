//! Single sections of a configuration.

use sirius_http::{access_log, compression, listener::TlsConfig};
use sirius_master_pipeline::{fixtures, notify, sync};
use sirius_telemetry::sink;
use sirius_testkit::{env::TempEnv, postgres, tls};
use std::path::{Path, PathBuf};

pub(crate) fn listener_tls_config(root: &Path) -> TlsConfig {
    let (certificate_file, private_key_file) = tls::listener_files(root);
    TlsConfig {
        certificate_file,
        private_key_file,
        handshake_timeout_ms: 100,
    }
}

pub(crate) fn access_log_config(path: PathBuf) -> access_log::Config {
    access_log::Config {
        output: sink::Output::File {
            path,
            rotation: sink::Rotation::Never,
            max_files: 7,
        },
        trusted_proxies: vec![
            "127.0.0.0/8".into(),
            "10.0.0.0/8".into(),
            "::1/128".into(),
            "fd00::/8".into(),
        ],
        ..Default::default()
    }
}

pub(crate) const CLIENT_KEY: &str = "client-signing-key-0123456789abcdef";

/// Per-client tokens of users in a database on this port.
pub(crate) fn client_auth_config(port: u16) -> sirius_client_auth::Config {
    let key = TempEnv::new("SIRIUS_CLIENT_KEY", CLIENT_KEY).keep();
    let password = TempEnv::new("SIRIUS_CLIENT_DB", "unused-db-pass").keep();
    sirius_client_auth::fixtures::local_config(
        key,
        port,
        postgres::DATABASE,
        postgres::USER,
        password,
    )
}

pub(crate) fn compression_on() -> Option<compression::Config> {
    Some(compression::Config { enabled: true })
}

pub(crate) fn master_sync_settings(origin: String) -> sync::Config {
    let token = TempEnv::new("SIRIUS_MASTER_SYNC_TEST", "owner-read").keep();
    fixtures::sync_policy(origin, token)
}

pub(crate) fn notification_policy(origin: String) -> notify::Config {
    let token = TempEnv::new("SIRIUS_NOTIFY_TEST", "consumer-admin").keep();
    fixtures::notification_policy(origin, token)
}

/// Valid settings for tests that reach no server or name another port.
pub(crate) fn master_database_config() -> sirius_master_db::Config {
    sirius_master_db::fixtures::local_config(
        postgres::DATABASE,
        postgres::USER,
        postgres::PASSWORD_ENV,
    )
}

/// The server of the ignored tests.
pub(crate) fn test_database() -> sirius_master_db::Config {
    let mut config = master_database_config();
    config.port = postgres::port();
    config
}

pub(crate) fn routing_target(
    name: &str,
    origin: String,
    priority: i32,
) -> sirius_routing::TargetConfig {
    let token_env = TempEnv::new("SIRIUS_ROUTING_TEST", "node-secret").keep();
    sirius_routing::fixtures::target(name, origin, priority, token_env)
}
