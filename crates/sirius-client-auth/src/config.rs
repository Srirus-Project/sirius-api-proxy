//! The `client_auth` section of a region profile.
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, Problems},
};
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
        Ok(collect(|problems| self.check(problems))?)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.variable("signing_key_env", &self.signing_key_env, 128);
        problems.unless(
            self.signing_key_env != self.database.password_env,
            "signing_key_env",
            "must not be the variable of database.password_env",
        );
        problems.range("cache_seconds", self.cache_seconds, 0..=3600);
        problems.range("cache_entries", self.cache_entries, 1..=100_000);
        problems.within("database", |problems| {
            problems.range("timeout_seconds", self.database.timeout_seconds, 1..=60);
            problems.range("max_connections", self.database.max_connections, 1..=64);
            for fault in self.database.connection().faults() {
                problems.push(fault.setting(), fault.to_string());
            }
        });
    }
}
impl Database {
    /// Reports a variable that would change the connection. The password is not looked at.
    pub fn check_environment(&self, problems: &mut Problems) {
        if let Err(fault) = self.connection().check_environment() {
            problems.push(fault.setting(), fault.to_string());
        }
    }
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
