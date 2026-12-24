//! Which connections are refused, and what an accepted one is made of.

mod ambient;
mod settings;

use crate::Connection;
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(10);

/// A local connection without TLS.
fn connection(password_env: &str) -> Connection {
    Connection {
        host: "127.0.0.1".into(),
        port: 5432,
        database: "explicit".into(),
        username: "explicit".into(),
        password_env: password_env.into(),
        root_certificate: None,
        plaintext_loopback: true,
    }
}
fn tls_connection(password_env: &str) -> Connection {
    Connection {
        host: "db.example".into(),
        plaintext_loopback: false,
        ..connection(password_env)
    }
}
