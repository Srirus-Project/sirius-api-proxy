//! Listener, access log, compression and client token settings.

use sirius_testkit::{env::TempEnv, postgres};

pub(crate) fn listener_tls_config(root: &std::path::Path) -> crate::server::TlsConfig {
    let (certificate_file, private_key_file) = sirius_testkit::tls::listener_files(root);
    crate::server::TlsConfig {
        certificate_file,
        private_key_file,
        handshake_timeout_ms: 100,
    }
}

pub(crate) fn access_log_config(path: std::path::PathBuf) -> crate::access_log::Config {
    crate::access_log::Config {
        output: crate::access_log::Output::File {
            path,
            rotation: crate::access_log::Rotation::Never,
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
pub(crate) fn client_auth_config(port: u16) -> crate::client_auth::Config {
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

pub(crate) fn compression_on() -> Option<crate::http_compression::Config> {
    Some(crate::http_compression::Config { enabled: true })
}
