//! The settings of the mirror.

use crate::Error;
use serde::Deserialize;
use sirius_postgres::Connection;
use sqlx::postgres::PgConnectOptions;
use std::{path::PathBuf, time::Duration};

/// One flat section of the configuration files: the server as in [`Connection`], the deadlines,
/// the read pool and the retention.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    pub database: String,
    pub username: String,
    pub password_env: String,
    pub root_certificate: Option<PathBuf>,
    /// Only literal loopback IPs may opt out of TLS, for local tunnels/test servers.
    #[serde(default)]
    pub plaintext_loopback: bool,
    /// Publication, import and migration deadline (also caps the default read deadline).
    #[serde(default = "timeout")]
    pub timeout_seconds: u64,
    /// Deadline for registry/HTTP reads (default: the smaller of timeout_seconds and 30).
    /// Independent of timeout_seconds, which keeps bounding publication, import and migration.
    #[serde(default)]
    pub read_timeout_seconds: Option<u64>,
    #[serde(default = "retention")]
    pub keep_snapshots: usize,
    /// Read pool size (registry and HTTP reads). Writers always use one connection:
    /// publication and migration are single serialized transactions.
    #[serde(default = "read_connections")]
    pub max_read_connections: u32,
}
fn port() -> u16 {
    5432
}
fn timeout() -> u64 {
    120
}
fn retention() -> usize {
    20
}
fn read_connections() -> u32 {
    4
}
impl Config {
    pub fn validate(&self) -> Result<(), Error> {
        if !(1..=600).contains(&self.timeout_seconds)
            || self
                .read_timeout_seconds
                .is_some_and(|s| !(1..=600).contains(&s))
            || !(1..=10000).contains(&self.keep_snapshots)
            || !(1..=64).contains(&self.max_read_connections)
        {
            return Err(Error::Config);
        }
        Ok(self.connection().validate()?)
    }
    fn connection(&self) -> Connection {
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
    pub(crate) fn read_timeout(&self) -> Duration {
        Duration::from_secs(
            self.read_timeout_seconds
                .unwrap_or(self.timeout_seconds.min(30)),
        )
    }
    /// Writer options with the password: server statement/lock deadlines follow timeout_seconds.
    pub fn options(&self) -> Result<PgConnectOptions, Error> {
        self.options_until(Duration::from_secs(self.timeout_seconds))
    }
    /// Reader options: a read the client abandons, or one queued behind a lock, is also cancelled
    /// by the server at the read deadline instead of running on for the writer budget.
    pub(crate) fn read_options(&self) -> Result<PgConnectOptions, Error> {
        self.options_until(self.read_timeout())
    }
    fn options_until(&self, deadline: Duration) -> Result<PgConnectOptions, Error> {
        self.validate()?;
        Ok(self
            .connection()
            .options("sirius-master-database", deadline)?)
    }
}
