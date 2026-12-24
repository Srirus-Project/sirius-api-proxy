//! The section `master_notify` and what a worker is built from.
use super::Target;
use serde::Deserialize;
use sirius_core::{error::AppError, scope::Scope, secret::secret};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub targets: Vec<TargetConfig>,
    #[serde(default = "interval")]
    pub interval_seconds: u64,
    #[serde(default = "timeout")]
    pub request_timeout_ms: u64,
}
fn interval() -> u64 {
    30
}
fn timeout() -> u64 {
    5000
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetConfig {
    pub name: String,
    pub origin: String,
    pub token_env: String,
    #[serde(default)]
    pub regional_paths: bool,
    #[serde(default)]
    pub allow_http: bool,
}
impl Config {
    /// `directory` is where the region installs its snapshots.
    pub fn validate(&self, scope: &Scope, directory: Option<&Path>) -> Result<(), AppError> {
        if directory.is_none_or(|p| p.as_os_str().is_empty()) {
            return Err(bad_config());
        }
        self.validate_policy(scope)
    }
    /// Checks independent of the service assembly that owns the published state.
    pub fn validate_policy(&self, scope: &Scope) -> Result<(), AppError> {
        if !scope.region.master_supported()
            || self.targets.is_empty()
            || self.targets.len() > 16
            || !(10..=3600).contains(&self.interval_seconds)
            || !(100..=30_000).contains(&self.request_timeout_ms)
        {
            return Err(bad_config());
        }
        let mut names = BTreeSet::new();
        for target in &self.targets {
            if target.name.is_empty()
                || target.name.len() > 64
                || !target
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                || !names.insert(&target.name)
                || target.token_env.is_empty()
                || target.token_env.len() > 256
                || !target
                    .token_env
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(bad_config());
            }
            Target::new(
                &target.origin,
                "validation",
                scope.clone(),
                target.regional_paths,
                target.allow_http,
                self.request_timeout_ms,
            )
            .map_err(|_| bad_config())?;
        }
        Ok(())
    }
    /// Reads the token of every target, in their order.
    pub fn tokens(&self) -> Result<Vec<String>, AppError> {
        self.targets
            .iter()
            .map(|t| Ok(secret(&t.token_env)?))
            .collect()
    }
}
pub(super) fn bad_config() -> AppError {
    AppError::Config("invalid Master notification configuration")
}

/// What a [`Worker`](super::Worker) is built from.
pub struct Settings {
    pub policy: Config,
    pub scope: Scope,
    /// The installed snapshots.
    pub directory: PathBuf,
    /// One for every target of `policy`.
    pub tokens: Vec<String>,
}
