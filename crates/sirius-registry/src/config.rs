//! The configuration file of a registry and the credentials that it names.
use serde::Deserialize;
use sirius_core::{error::AppError, scope::Scope, secret::secret};
use sirius_http::{access_log, compression, listener::TlsConfig, metrics};
use sirius_master::retention::Retention;
use sirius_master_db as db;
use sirius_master_pipeline::{notify, sync};
use std::{
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub token_env: String,
    #[serde(deserialize_with = "sirius_core::scope::config_scope")]
    pub scope: Scope,
    #[serde(default)]
    pub regional_paths: bool,
    pub backend: Backend,
    pub owner: Option<OwnerConfig>,
    /// Outbound update hints to consumers after the served state changes.
    pub notify: Option<notify::Config>,
    pub tls: Option<TlsConfig>,
    pub logging: Option<sirius_telemetry::Config>,
    pub access_log: Option<access_log::Config>,
    /// Opt-in negotiated gzip/zstd for the public Master routes only.
    pub http_compression: Option<compression::Config>,
    /// Opens `GET /metrics`; absent there is no such route.
    pub metrics: Option<metrics::Config>,
}
#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Backend {
    Files { directory: PathBuf },
    Postgres { connection: db::Config },
}
impl Config {
    pub fn load(path: &Path) -> Result<Self, AppError> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(|_| invalid())?
            .take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        if bytes.len() > 65536 {
            return Err(invalid());
        }
        yaml_serde::from_slice(&bytes).map_err(|_| invalid())
    }
    /// Judges the text alone: no variable is read.
    pub fn validate(&self) -> Result<(), AppError> {
        if !self.scope.region.master_supported()
            || self.scope.environment.is_empty()
            || self.scope.environment.len() > 256
            || !self
                .scope
                .environment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !usable_name(&self.token_env)
        {
            return Err(invalid());
        }
        if let Some(log) = &self.logging {
            log.validate().map_err(|_| invalid())?;
        }
        if let Some(tls) = &self.tls {
            tls.validate().map_err(|_| invalid())?;
        }
        if let Some(log) = &self.access_log {
            log.validate().map_err(|_| invalid())?;
        }
        if let Some(metrics) = &self.metrics {
            metrics.validate()?;
        }
        match &self.backend {
            Backend::Files { directory } if directory.as_os_str().is_empty() => {
                return Err(invalid());
            }
            Backend::Files { .. } => {}
            Backend::Postgres { connection } => connection.validate().map_err(|_| invalid())?,
        }
        if let Some(owner) = &self.owner {
            if let Some(source) = &owner.source {
                source.validate()?;
            }
            // Only a database needs a directory beside the served one.
            let staged = matches!(self.backend, Backend::Postgres { .. });
            if !usable_name(&owner.internal_token_env)
                || owner.staging_directory.is_some() != staged
            {
                return Err(invalid());
            }
            owner.validate()?;
        }
        if let Some(policy) = &self.notify {
            policy.validate_policy(&self.scope)?;
        }
        Ok(())
    }
    /// Reads the tokens that callers present and those that this service sends. The password of
    /// the database is read for every connection.
    pub fn secrets(&self) -> Result<Secrets, AppError> {
        let inbound = |name: &str| {
            let token = secret(name)?;
            if token.len() > 4096 || !token.bytes().all(|b| (33..=126).contains(&b)) {
                return Err(invalid());
            }
            Ok(token)
        };
        let owner = self.owner.as_ref();
        let source = owner.and_then(|o| o.source.as_ref());
        Ok(Secrets {
            token: inbound(&self.token_env)?,
            internal: owner.map(|o| inbound(&o.internal_token_env)).transpose()?,
            source: source.map(|s| s.token()).transpose()?,
            consumers: match &self.notify {
                Some(policy) => policy.tokens()?,
                None => Vec::new(),
            },
            metrics: self.metrics.as_ref().map(|m| m.token()).transpose()?,
        })
    }
}
/// Whether `name` can be a variable. What it holds is not looked at.
fn usable_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
pub(crate) fn invalid() -> AppError {
    AppError::Config("invalid standalone registry configuration")
}

/// The section `owner`: this registry writes what it serves.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerConfig {
    pub source: Option<sync::Config>,
    /// Local-only reconciliation interval; rejected when a source is configured.
    pub local_interval_seconds: Option<u64>,
    pub internal_token_env: String,
    /// Required for PostgreSQL; file backends use their serving directory.
    pub staging_directory: Option<PathBuf>,
    /// Retention of the directory this owner writes (the files backend directory or
    /// `staging_directory`). Requires `source`: only synchronization writes snapshots here.
    #[serde(default)]
    pub retention: Option<Retention>,
}
impl OwnerConfig {
    pub(crate) fn validate(&self) -> Result<(), AppError> {
        if self.source.is_some() && self.local_interval_seconds.is_some() {
            return Err(AppError::Config(
                "local interval requires a local-only registry publisher",
            ));
        }
        if !(60..=86400).contains(&self.interval_seconds()) {
            return Err(AppError::Config("invalid registry publication interval"));
        }
        if self
            .retention
            .is_some_and(|r| self.source.is_none() || !r.valid())
        {
            return Err(AppError::Config(
                "registry owner retention requires a source and keep_snapshots 2..10000",
            ));
        }
        Ok(())
    }
    pub(crate) fn interval_seconds(&self) -> u64 {
        match &self.source {
            Some(source) => source.interval_seconds,
            None => self.local_interval_seconds.unwrap_or(300),
        }
    }
}

/// The credentials of a registry, beside the password of its database. Deliberately not Debug.
pub struct Secrets {
    /// Opens the public routes.
    pub token: String,
    /// Opens the routes of the owner, if there is one.
    pub internal: Option<String>,
    /// For the service that the owner reads from.
    pub source: Option<String>,
    /// One for every target of `notify`.
    pub consumers: Vec<String>,
    /// Opens `/metrics`, if the configuration has that section.
    pub metrics: Option<String>,
}
