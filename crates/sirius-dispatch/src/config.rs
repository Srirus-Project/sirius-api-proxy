//! The `asset_dispatch` section of a region and what the worker is built from.
use crate::{
    jobs::{self, Operation, Request},
    names::component,
    outbox::Identity,
};
use serde::Deserialize;
use sirius_core::{
    digest::digest,
    error::AppError,
    problems::{collect, target_secrets, ConfigProblems, Problems},
    scope::Scope,
};
use sirius_internal::snapshot::ResourceSnapshot;
use std::{collections::HashSet, path::PathBuf};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub state_directory: PathBuf,
    pub interval_seconds: u64,
    pub request_timeout_ms: u64,
    pub history_capacity: usize,
    pub targets: Vec<Target>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub origin: String,
    pub token_env: String,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub allow_http: bool,
    pub profile: String,
    pub profile_revision: String,
    pub require_full_catalog: bool,
    pub require_full_export: bool,
    pub require_publication: bool,
}
impl Config {
    pub fn validate(&self) -> Result<(), AppError> {
        Ok(collect(|problems| self.check(problems))?)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.unless(
            !self.state_directory.as_os_str().is_empty(),
            "state_directory",
            "must not be empty",
        );
        problems.unless(
            (1..=16).contains(&self.targets.len()),
            "targets",
            "must have 1 to 16 entries",
        );
        problems.range("interval_seconds", self.interval_seconds, 10..=86_400);
        problems.range("request_timeout_ms", self.request_timeout_ms, 100..=300_000);
        problems.range("history_capacity", self.history_capacity, 1..=100_000);
        let mut keys = HashSet::new();
        problems.each("targets", &self.targets, |problems, target| {
            target.check(problems);
            if let Ok(destination) = target.destination() {
                problems.unless(
                    keys.insert((destination, &target.profile)),
                    "profile",
                    "another target already gets this profile at the same origin",
                );
            }
        });
    }
    /// Reads the token of every target, in their order.
    pub fn tokens(&self) -> Result<Vec<String>, ConfigProblems> {
        target_secrets(self.targets.iter().map(|t| &t.token_env))
    }
}
impl Target {
    fn check(&self, problems: &mut Problems) {
        problems.variable("token_env", &self.token_env, 256);
        // The time limit of the section has a check of its own, so any valid one will do here.
        let client = jobs::Client::new(&self.origin, "validation", self.allow_http, 1_000);
        match client {
            Ok(client) => problems.unless(
                client.with_user_agent(self.user_agent.as_deref()).is_ok(),
                "user_agent",
                "must have 1 to 256 printable ASCII characters",
            ),
            Err(_) => problems.push(
                "origin",
                "must be an HTTPS origin, or HTTP with allow_http, without credentials, path or \
                 query",
            ),
        }
        problems.identifier("profile", &self.profile);
        problems.unless(
            component(&self.profile_revision),
            "profile_revision",
            "must have 1 to 256 letters, digits, dots, underscores and hyphens",
        );
    }
    /// The digest of the normalized origin, which stands for it in the ledger and in the log.
    pub(crate) fn destination(&self) -> Result<String, AppError> {
        let url = url::Url::parse(&self.origin)
            .map_err(|_| AppError::Config("invalid asset dispatch origin"))?;
        Ok(digest(url.as_str().as_bytes()))
    }
    pub(crate) fn client(&self, token: &str, timeout_ms: u64) -> Result<jobs::Client, jobs::Error> {
        jobs::Client::new(&self.origin, token, self.allow_http, timeout_ms)?
            .with_user_agent(self.user_agent.as_deref())
    }
    /// What this target must get for the resources of `snapshot`.
    pub(crate) fn identity(&self, snapshot: &ResourceSnapshot) -> Result<Identity, AppError> {
        Ok(Identity {
            destination_sha256: self.destination()?,
            request: Request {
                region: snapshot.region,
                profile: self.profile.clone(),
                operation: Operation::Update,
            },
            profile_revision: self.profile_revision.clone(),
            environment: snapshot.environment.clone(),
            platform: snapshot.platform.into(),
            resource_version: snapshot.resource_version.clone(),
            platform_hash: snapshot.platform_hash.clone(),
            require_full_catalog: self.require_full_catalog,
            require_full_export: self.require_full_export,
            require_publication: self.require_publication,
        })
    }
}
/// What a [`Worker`](crate::worker::Worker) is built from.
pub struct Settings {
    /// What the state directory belongs to.
    pub scope: Scope,
    pub policy: Config,
    /// One for every target of `policy`.
    pub tokens: Vec<String>,
}
