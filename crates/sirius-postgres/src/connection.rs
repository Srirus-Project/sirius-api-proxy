//! One server, the identity used there and the transport rules.
use crate::{ambient, Error};
use sqlx::{
    postgres::{PgConnectOptions, PgSslMode},
    ConnectOptions,
};
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Connection {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    /// The environment variable with the password, never the password itself.
    pub password_env: String,
    /// Replaces the built-in roots. Without it the certificate needs a public issuer.
    pub root_certificate: Option<PathBuf>,
    /// Only literal loopback IPs may opt out of TLS, for local tunnels/test servers.
    pub plaintext_loopback: bool,
}
impl Connection {
    /// Checks the settings alone: neither the password nor the environment is read.
    pub fn validate(&self) -> Result<(), Error> {
        self.faults().into_iter().next().map_or(Ok(()), Err)
    }
    /// Everything that [`Self::validate`] refuses, in the order of the settings.
    pub fn faults(&self) -> Vec<Error> {
        let text = |s: &str| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control);
        let variable = |s: &str| {
            (1..=128).contains(&s.len())
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        };
        let loopback = || self.address().is_some_and(|ip| ip.is_loopback());
        let checks = [
            (
                text(&self.host) && !self.host.contains(['/', '\\', '@', '?', '#', ' ']),
                Error::Host,
            ),
            (self.port != 0, Error::Port),
            (text(&self.database), Error::Database),
            (text(&self.username), Error::Username),
            (variable(&self.password_env), Error::PasswordVariable),
            (
                !self.plaintext_loopback || (self.root_certificate.is_none() && loopback()),
                Error::Plaintext,
            ),
            (
                self.root_certificate.as_deref().is_none_or(small_file),
                Error::RootCertificate,
            ),
        ];
        let refused = checks.into_iter().filter(|(valid, _)| !valid);
        refused.map(|(_, error)| error).collect()
    }
    /// Whether the environment leaves the connection alone. The password is not looked at.
    ///
    /// SQLx's defaults read PG* options, including client certificate/key paths. Reject ambient
    /// libpq configuration that would survive the explicit settings of [`Self::options`] instead of
    /// accidentally importing another service's identity, trust roots or server options.
    pub fn check_environment(&self) -> Result<(), Error> {
        ambient::conflict(&self.host).map_or(Ok(()), |variable| Err(Error::Environment(variable)))
    }
    /// The checked options of one pool, with the password. The server itself ends a statement or
    /// a wait for a lock at `deadline`, so one that the client has given up does not run on.
    pub fn options(
        &self,
        application: &str,
        deadline: Duration,
    ) -> Result<PgConnectOptions, Error> {
        self.validate()?;
        self.check_environment()?;
        let password = std::env::var(&self.password_env).map_err(|_| Error::Password)?;
        if password.is_empty() || password.len() > 4096 {
            return Err(Error::Password);
        }
        let mut options = PgConnectOptions::new_without_pgpass()
            .host(&self.host)
            .port(self.port)
            .database(&self.database)
            .username(&self.username)
            .password(&password)
            .application_name(application)
            .ssl_mode(if self.plaintext_loopback {
                PgSslMode::Disable
            } else {
                PgSslMode::VerifyFull
            })
            .options([
                ("statement_timeout", deadline.as_millis().to_string()),
                ("lock_timeout", deadline.as_millis().to_string()),
            ])
            .disable_statement_logging();
        if let Some(address) = self.address() {
            options = options.hostaddr(address);
        }
        if let Some(path) = &self.root_certificate {
            options = options.ssl_root_cert(path);
        }
        Ok(options)
    }
    /// The host, if it is an IP address and not a name.
    fn address(&self) -> Option<IpAddr> {
        self.host.parse().ok()
    }
}
/// Whether `path` is a regular file of 1 byte to 1 MiB.
fn small_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && (1..=1024 * 1024).contains(&m.len()))
}
