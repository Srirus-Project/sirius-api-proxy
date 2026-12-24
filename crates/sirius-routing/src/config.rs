//! The `node_routing` section of a region profile.
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, target_secrets, ConfigProblems, Problems},
    region::Region,
};
use sirius_internal::peer::client::{Client, Error, Policy};
use std::collections::BTreeSet;

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub local_priority: Option<i32>,
    pub targets: Vec<TargetConfig>,
    pub timeout_ms: u64,
    pub max_inflight: usize,
    pub failure_threshold: u32,
    pub cooldown_ms: u64,
    pub transport: Policy,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            local_priority: Some(0),
            targets: Vec::new(),
            timeout_ms: 20_000,
            max_inflight: 64,
            failure_threshold: 3,
            cooldown_ms: 30_000,
            transport: Default::default(),
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetConfig {
    pub name: String,
    pub origin: String,
    pub token_env: String,
    #[serde(default = "priority")]
    pub priority: i32,
    #[serde(default)]
    pub regional_paths: bool,
    #[serde(default)]
    pub allow_http: bool,
}
fn priority() -> i32 {
    10
}
impl Config {
    pub fn validate(&self, region: Region) -> Result<(), AppError> {
        Ok(collect(|problems| self.check(problems, region))?)
    }
    pub fn check(&self, problems: &mut Problems, region: Region) {
        problems.unless(
            self.targets.len() <= 16,
            "targets",
            "must have at most 16 entries",
        );
        problems.unless(
            !self.targets.is_empty() || self.local_priority.is_some(),
            "",
            "needs a target or local_priority",
        );
        problems.range("timeout_ms", self.timeout_ms, 100..=300_000);
        problems.range("max_inflight", self.max_inflight, 1..=4096);
        problems.range("failure_threshold", self.failure_threshold, 1..=100);
        problems.range("cooldown_ms", self.cooldown_ms, 100..=300_000);
        problems.within("transport", |problems| self.transport.check(problems));
        let mut names = BTreeSet::new();
        let mut destinations = BTreeSet::new();
        problems.each("targets", &self.targets, |problems, target| {
            problems.identifier("name", &target.name);
            problems.unless(
                target.name != "local" && names.insert(&target.name),
                "name",
                "must be unique, and not the reserved name local",
            );
            problems.variable("token_env", &target.token_env, 256);
            let client = Client::new(
                &target.origin,
                "validation",
                region,
                target.regional_paths,
                target.allow_http,
                Policy::default(),
            );
            problems.unless(
                client.is_ok(),
                "origin",
                "must be an HTTPS origin, or HTTP with allow_http, without credentials, path or \
                 query, for a region that has nodes",
            );
            if let Ok(url) = url::Url::parse(&target.origin) {
                let destination = (url.origin().ascii_serialization(), target.regional_paths);
                problems.unless(
                    destinations.insert(destination),
                    "origin",
                    "must not be the origin of another target with the same kind of paths",
                );
            }
        });
    }
    /// Reads the token of every target, in their order.
    pub fn tokens(&self) -> Result<Vec<String>, ConfigProblems> {
        target_secrets(self.targets.iter().map(|t| &t.token_env))
    }
    /// The client of one of the targets.
    pub(crate) fn peer(
        &self,
        target: &TargetConfig,
        token: &str,
        region: Region,
    ) -> Result<Client, Error> {
        Client::new(
            &target.origin,
            token,
            region,
            target.regional_paths,
            target.allow_http,
            self.transport.clone(),
        )
    }
}
/// What the routing of a region is built from.
pub struct Settings {
    pub region: Region,
    pub policy: Config,
    /// One for every target of `policy`.
    pub tokens: Vec<String>,
}
