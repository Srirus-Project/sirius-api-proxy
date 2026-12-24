//! The `asset_dispatch` section of a region and what the worker is built from.
use crate::{
    jobs::{self, Operation, Request},
    outbox::Identity,
};
use serde::Deserialize;
use sirius_core::{digest::digest, error::AppError, region::Region, scope::Scope, secret::secret};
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
        if self.state_directory.as_os_str().is_empty()
            || !(1..=16).contains(&self.targets.len())
            || !(10..=86400).contains(&self.interval_seconds)
            || !(100..=300_000).contains(&self.request_timeout_ms)
            || !(1..=100_000).contains(&self.history_capacity)
        {
            return Err(AppError::Config("invalid asset dispatch bounds"));
        }
        let mut keys = HashSet::new();
        for target in &self.targets {
            if target.token_env.is_empty()
                || target.token_env.len() > 256
                || !target
                    .token_env
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || !keys.insert((target.destination()?, target.profile.clone()))
            {
                return Err(AppError::Config(
                    "invalid or duplicate asset dispatch target",
                ));
            }
            target
                .client("configuration-validation", self.request_timeout_ms)
                .map_err(|_| AppError::Config("invalid asset dispatch transport"))?;
            target
                .identity(&ResourceSnapshot {
                    schema_version: 2,
                    region: Region::Jp,
                    environment: "validation".into(),
                    platform: "iOS",
                    client_version: "1".into(),
                    protocol_version: "1".into(),
                    master_version: None,
                    resource_version: "1".into(),
                    platform_hash: "hash".into(),
                    effective_cdn_root: String::new(),
                    credential_ref: String::new(),
                    observed_at: chrono::Utc::now(),
                    source: "remote",
                    catalog_layout: None,
                    catalog_url: None,
                    bundle_base_url: None,
                    cdn_authorization: None,
                })?
                .key()
                .map_err(|_| AppError::Config("invalid asset dispatch profile"))?;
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
impl Target {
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
