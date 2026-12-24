//! Settings for tests.

use crate::Config;

/// A server on this host without TLS, with a short deadline and two retained snapshots.
pub fn local_config(database: &str, username: &str, password_env: &str) -> Config {
    Config {
        host: "127.0.0.1".into(),
        port: 5432,
        database: database.into(),
        username: username.into(),
        password_env: password_env.into(),
        root_certificate: None,
        plaintext_loopback: true,
        timeout_seconds: 10,
        read_timeout_seconds: None,
        keep_snapshots: 2,
        max_read_connections: 4,
    }
}
