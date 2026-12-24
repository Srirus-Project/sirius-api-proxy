//! The section `master_notify` and what a worker is built from.
use crate::section::{needs_directory, NO_MASTER};
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, target_secrets, ConfigProblems, Problems},
    scope::Scope,
};
use sirius_net::origin::Origin;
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
        Ok(collect(|problems| self.check(problems, scope, directory))?)
    }
    pub fn check(&self, problems: &mut Problems, scope: &Scope, directory: Option<&Path>) {
        needs_directory(problems, directory);
        self.check_policy(problems, scope);
    }
    /// Checks independent of the service assembly that owns the published state.
    pub(crate) fn validate_policy(&self, scope: &Scope) -> Result<(), AppError> {
        Ok(collect(|problems| self.check_policy(problems, scope))?)
    }
    pub fn check_policy(&self, problems: &mut Problems, scope: &Scope) {
        problems.unless(scope.region.master_supported(), "", NO_MASTER);
        problems.unless(
            (1..=16).contains(&self.targets.len()),
            "targets",
            "must have 1 to 16 entries",
        );
        problems.range("interval_seconds", self.interval_seconds, 10..=3600);
        problems.range("request_timeout_ms", self.request_timeout_ms, 100..=30_000);
        let mut names = BTreeSet::new();
        problems.each("targets", &self.targets, |problems, target| {
            problems.identifier("name", &target.name);
            problems.unless(names.insert(&target.name), "name", "must be unique");
            problems.variable("token_env", &target.token_env, 256);
            if let Err(error) = Origin::parse(&target.origin, target.allow_http) {
                problems.push("origin", error.to_string());
            }
        });
    }
    /// Reads the token of every target, in their order.
    pub fn tokens(&self) -> Result<Vec<String>, ConfigProblems> {
        target_secrets(self.targets.iter().map(|t| &t.token_env))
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
