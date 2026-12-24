//! One server, the identity used there and the transport rules.
use crate::{ambient, Error};
use sqlx::{
    postgres::{PgConnectOptions, PgSslMode},
    ConnectOptions,
};
use std::{net::IpAddr, path::PathBuf, time::Duration};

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
        let text = |s: &str| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control);
        if !text(&self.host) || self.host.contains(['/', '\\', '@', '?', '#', ' ']) {
            return Err(Error::Host);
        }
        if self.port == 0 {
            return Err(Error::Port);
        }
        if !text(&self.database) {
            return Err(Error::Database);
        }
        if !text(&self.username) {
            return Err(Error::Username);
        }
        if self.password_env.is_empty()
            || self.password_env.len() > 128
            || !self
                .password_env
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(Error::PasswordVariable);
        }
        let loopback = || self.address().is_some_and(|ip| ip.is_loopback());
        if self.plaintext_loopback && (self.root_certificate.is_some() || !loopback()) {
            return Err(Error::Plaintext);
        }
        if let Some(path) = &self.root_certificate {
            let m = std::fs::symlink_metadata(path).map_err(|_| Error::RootCertificate)?;
            if !m.is_file() || m.file_type().is_symlink() || m.len() > 1024 * 1024 || m.len() == 0 {
                return Err(Error::RootCertificate);
            }
        }
        Ok(())
    }
    /// The checked options of one pool, with the password. The server itself ends a statement or
    /// a wait for a lock at `deadline`, so one that the client has given up does not run on.
    pub fn options(
        &self,
        application: &str,
        deadline: Duration,
    ) -> Result<PgConnectOptions, Error> {
        self.validate()?;
        // SQLx's defaults read PG* options, including client certificate/key paths. Reject ambient
        // libpq configuration that would survive the explicit settings below instead of
        // accidentally importing another service's identity, trust roots or server options.
        if let Some(variable) = ambient::conflict(&self.host) {
            return Err(Error::Environment(variable));
        }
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
