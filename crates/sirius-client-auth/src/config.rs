//! The `client_auth` section of a region profile.
use serde::Deserialize;
use sirius_core::error::AppError;
use sirius_postgres::Connection;
use std::path::PathBuf;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Environment reference for the HS256 signing key shared with the token issuer.
    pub signing_key_env: String,
    /// Lifetime of a cached positive decision; 0 disables caching (0–3600, default 60).
    #[serde(default = "cache_seconds")]
    pub cache_seconds: u64,
    #[serde(default = "cache_entries")]
    pub cache_entries: usize,
    pub database: Database,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Database {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    pub database: String,
    pub username: String,
    pub password_env: String,
    pub root_certificate: Option<PathBuf>,
    #[serde(default)]
    pub plaintext_loopback: bool,
    #[serde(default = "timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "connections")]
    pub max_connections: u32,
}
fn cache_seconds() -> u64 {
    60
}
fn cache_entries() -> usize {
    10_000
}
fn port() -> u16 {
    5432
}
fn timeout() -> u64 {
    10
}
fn connections() -> u32 {
    4
}
pub(crate) fn invalid() -> AppError {
    AppError::Config("invalid client authorization configuration")
}
impl Config {
    pub fn validate(&self) -> Result<(), AppError> {
        if self.signing_key_env.is_empty()
            || self.signing_key_env.len() > 128
            || !self
                .signing_key_env
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || self.signing_key_env == self.database.password_env
            || self.cache_seconds > 3600
            || !(1..=100_000).contains(&self.cache_entries)
            || !(1..=60).contains(&self.database.timeout_seconds)
            || !(1..=64).contains(&self.database.max_connections)
        {
            return Err(invalid());
        }
        self.database.connection().validate().map_err(|_| invalid())
    }
}
impl Database {
    pub(crate) fn connection(&self) -> Connection {
        Connection {
            host: self.host.clone(),
            port: self.port,
            database: self.database.clone(),
            username: self.username.clone(),
            password_env: self.password_env.clone(),
            root_certificate: self.root_certificate.clone(),
            plaintext_loopback: self.plaintext_loopback,
        }
    }
}
