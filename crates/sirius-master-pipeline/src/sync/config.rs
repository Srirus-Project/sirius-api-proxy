//! The section `master_sync` and what a syncer is built from.
use serde::Deserialize;
use sirius_core::{error::AppError, scope::Scope, secret::secret};
use sirius_master::retention::Retention;
use sirius_net::origin::Origin;
use std::path::PathBuf;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub origin: String,
    pub token_env: String,
    #[serde(default)]
    pub regional_paths: bool,
    #[serde(default)]
    pub allow_http: bool,
    pub interval_seconds: u64,
    #[serde(default = "update_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "request_timeout")]
    pub request_timeout_ms: u64,
}
fn update_timeout() -> u64 {
    600
}
fn request_timeout() -> u64 {
    60_000
}
impl Config {
    pub fn validate(&self) -> Result<(), AppError> {
        if !(60..=86400).contains(&self.interval_seconds)
            || !(1..=3600).contains(&self.timeout_seconds)
            || !(100..=300_000).contains(&self.request_timeout_ms)
            || self.token_env.is_empty()
            || self.token_env.len() > 256
            || !self
                .token_env
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(AppError::Config("invalid Master sync policy"));
        }
        Origin::parse(&self.origin, self.allow_http)
            .map_err(|_| AppError::Config("invalid Master owner origin"))?;
        Ok(())
    }
    /// Reads the token for the owner.
    pub fn token(&self) -> Result<String, AppError> {
        Ok(secret(&self.token_env)?)
    }
}

/// What a [`Syncer`](super::Syncer) is built from.
pub struct Settings {
    pub policy: Config,
    pub scope: Scope,
    /// Where the snapshots are installed.
    pub directory: PathBuf,
    /// What the owner accepts for reading.
    pub token: String,
    /// Of `directory`. How long the owner keeps its snapshots does not matter here.
    pub retention: Option<Retention>,
}
