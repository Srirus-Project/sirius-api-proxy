//! The `node_routing` section of a region profile.
use serde::Deserialize;
use sirius_core::{error::AppError, region::Region, secret::secret};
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
        if self.targets.len() > 16
            || (self.targets.is_empty() && self.local_priority.is_none())
            || !(100..=300_000).contains(&self.timeout_ms)
            || !(1..=4096).contains(&self.max_inflight)
            || !(1..=100).contains(&self.failure_threshold)
            || !(100..=300_000).contains(&self.cooldown_ms)
        {
            return Err(AppError::Config("invalid node routing bounds"));
        }
        self.transport
            .validate()
            .map_err(|_| AppError::Config("invalid peer transport policy"))?;
        let mut names = BTreeSet::new();
        let mut destinations = BTreeSet::new();
        for target in &self.targets {
            if target.name.is_empty()
                || target.name.len() > 64
                || target.name == "local"
                || !target
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                || !names.insert(&target.name)
                || target.token_env.is_empty()
                || target.token_env.len() > 256
                || !target
                    .token_env
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(AppError::Config(
                    "invalid or duplicate node name or credential reference",
                ));
            }
            self.peer(target, "validation", region)
                .map_err(|_| AppError::Config("invalid peer destination"))?;
            let url = url::Url::parse(&target.origin)
                .map_err(|_| AppError::Config("invalid peer destination"))?;
            if !destinations.insert((url.origin().ascii_serialization(), target.regional_paths)) {
                return Err(AppError::Config("duplicate peer destination"));
            }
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
