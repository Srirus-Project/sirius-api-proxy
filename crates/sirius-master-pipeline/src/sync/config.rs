//! The section `master_sync` and what a syncer is built from.
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, setting_secret, ConfigProblem, Problems},
    scope::Scope,
};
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
        Ok(collect(|problems| self.check(problems))?)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.range("interval_seconds", self.interval_seconds, 60..=86_400);
        problems.range("timeout_seconds", self.timeout_seconds, 1..=3600);
        problems.range("request_timeout_ms", self.request_timeout_ms, 100..=300_000);
        problems.variable("token_env", &self.token_env, 256);
        if let Err(error) = Origin::parse(&self.origin, self.allow_http) {
            problems.push("origin", error.to_string());
        }
    }
    /// Reads the token for the owner.
    pub fn token(&self) -> Result<String, ConfigProblem> {
        setting_secret("token_env", &self.token_env)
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
