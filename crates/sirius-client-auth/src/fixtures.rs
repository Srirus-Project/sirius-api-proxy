//! Settings for tests.

use crate::{Config, Database};

/// A user store on this host without TLS, with a short deadline and a small cache. The arguments that
/// end with `_env` name the variables of the secrets.
pub fn local_config(
    signing_key_env: String,
    port: u16,
    database: &str,
    username: &str,
    password_env: String,
) -> Config {
    Config {
        signing_key_env,
        cache_seconds: 60,
        cache_entries: 16,
        database: Database {
            host: "127.0.0.1".into(),
            port,
            database: database.into(),
            username: username.into(),
            password_env,
            root_certificate: None,
            plaintext_loopback: true,
            timeout_seconds: 2,
            max_connections: 2,
        },
    }
}
