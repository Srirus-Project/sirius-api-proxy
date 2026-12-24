//! The settings of the mirror.

use crate::Error;
use serde::Deserialize;
use sirius_core::{
    problems::{collect, Problems},
    secret::password,
};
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
        collect(|problems| self.check(problems)).map_err(|_| Error::Config)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.range("timeout_seconds", self.timeout_seconds, 1..=600);
        if let Some(seconds) = self.read_timeout_seconds {
            problems.range("read_timeout_seconds", seconds, 1..=600);
        }
        problems.range("keep_snapshots", self.keep_snapshots, 1..=10_000);
        problems.range("max_read_connections", self.max_read_connections, 1..=64);
        for fault in self.connection().faults() {
            problems.push(fault.setting(), fault.to_string());
        }
    }
    /// Reports a variable that would change the connection, and a password that cannot be used.
    pub fn check_environment(&self, problems: &mut Problems) {
        if let Err(fault) = self.connection().check_environment() {
            problems.push(fault.setting(), fault.to_string());
        }
        let name = &self.password_env;
        match password(name) {
            Ok(password) => {
                let short = password.len() <= 4096;
                problems.holds(short, "password_env", name, "must hold at most 4096 bytes");
            }
            Err(fault) => problems.push("password_env", fault.to_string()),
        }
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
