//! Bounded owner-to-consumer wakeup delivery. Acceptance is not synchronization success.
use crate::error::AppError;
use reqwest::{header, StatusCode};
use serde::Deserialize;
use sirius_core::{scope::Scope, secret::secret};
use sirius_internal::{hint::UpdateHint, paths};
use sirius_master_pipeline::hub::PublicationHub;
use sirius_net::{client::http_client, origin::Origin, response::read_body, token::ServiceToken};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid Master notification destination or hint")]
    Config,
    #[error("Master notification delivery failed")]
    Delivery,
}

/// One consumer's delivery state. A restart may resend the current hint safely.
/// Failed requests do not advance the acknowledgement, so the caller can retry.
pub struct Target {
    http: reqwest::Client,
    url: reqwest::Url,
    token: ServiceToken,
    scope: Scope,
    accepted: Option<String>,
}
impl Target {
    pub fn new(
        origin: &str,
        token: &str,
        scope: Scope,
        regional_paths: bool,
        allow_http: bool,
        timeout_ms: u64,
    ) -> Result<Self, Error> {
        if !scope.region.master_supported() || !(100..=30_000).contains(&timeout_ms) {
            return Err(Error::Config);
        }
        let origin = Origin::parse(origin, allow_http).map_err(|_| Error::Config)?;
        let token = ServiceToken::new(token).map_err(|_| Error::Config)?;
        let http = http_client(
            Duration::from_millis(timeout_ms.min(5_000)),
            Duration::from_millis(timeout_ms),
        )
        .map_err(|_| Error::Config)?;
        Ok(Self {
            http,
            url: origin.at(&paths::master_sync(scope.region, regional_paths)),
            token,
            scope,
            accepted: None,
        })
    }
    /// Returns false when this content was already acknowledged. Callers must
    /// obtain the hash from committed CURRENT, never an uncommitted staging tree.
    pub async fn deliver(&mut self, content_sha256: &str) -> Result<bool, Error> {
        if content_sha256.len() != 64 || !content_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Config);
        }
        if self.accepted.as_deref() == Some(content_sha256) {
            return Ok(false);
        }
        let hint = UpdateHint {
            scope: self.scope.clone(),
            content_sha256: content_sha256.into(),
        };
        let response = self
            .token
            .authorize(self.http.post(self.url.clone()))
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&hint).map_err(|_| Error::Config)?)
            .send()
            .await
            .map_err(|_| Error::Delivery)?;
        if response.status() != StatusCode::ACCEPTED {
            return Err(Error::Delivery);
        }
        let bytes = read_body(response, 1024)
            .await
            .map_err(|_| Error::Delivery)?;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reply {
            status: String,
        }
        let reply: Reply = serde_json::from_slice(&bytes).map_err(|_| Error::Delivery)?;
        if reply.status != "accepted" {
            return Err(Error::Delivery);
        }
        self.accepted = Some(content_sha256.into());
        Ok(true)
    }
}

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
    pub(crate) fn validate_policy(&self, scope: &Scope) -> Result<(), AppError> {
        if !scope.region.master_supported()
            || self.targets.is_empty()
            || self.targets.len() > 16
            || !(10..=3600).contains(&self.interval_seconds)
            || !(100..=30_000).contains(&self.request_timeout_ms)
        {
            return Err(bad_config());
        }
        let mut names = std::collections::BTreeSet::new();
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
    pub(crate) fn tokens(&self) -> Result<Vec<String>, AppError> {
        self.targets.iter().map(|t| secret(&t.token_env)).collect()
    }
}
fn bad_config() -> AppError {
    AppError::Config("invalid Master notification configuration")
}
/// Configured consumers for one scope. Holds no publication state of its own:
/// callers supply the committed content hash they actually serve.
pub(crate) struct Targets(Vec<(String, Target)>);
impl Targets {
    /// `tokens` has one for every target of `policy`.
    pub(crate) fn new(policy: &Config, tokens: &[String], scope: Scope) -> Result<Self, AppError> {
        policy.validate_policy(&scope)?;
        if tokens.len() != policy.targets.len() {
            return Err(bad_config());
        }
        let mut targets = Vec::new();
        for (target, token) in policy.targets.iter().zip(tokens) {
            targets.push((
                target.name.clone(),
                Target::new(
                    &target.origin,
                    token,
                    scope.clone(),
                    target.regional_paths,
                    target.allow_http,
                    policy.request_timeout_ms,
                )
                .map_err(|_| {
                    AppError::Config("invalid Master notification destination or token")
                })?,
            ));
        }
        Ok(Self(targets))
    }
    /// Try every target even if another target fails. Successful targets deduplicate.
    pub(crate) async fn deliver(&mut self, hash: &str) -> Result<usize, Error> {
        let mut delivered = 0;
        let mut failed = false;
        for (name, target) in &mut self.0 {
            match target.deliver(hash).await {
                Ok(sent) => delivered += usize::from(sent),
                Err(_) => {
                    failed = true;
                    tracing::warn!(target_name = %name, "Master notification was not accepted");
                }
            }
        }
        if failed {
            Err(Error::Delivery)
        } else {
            Ok(delivered)
        }
    }
    /// Names and acknowledged content only; origins and credentials stay private.
    pub(crate) fn status(&self) -> Vec<serde_json::Value> {
        self.0
            .iter()
            .map(|(name, target)| serde_json::json!({"name":name,"accepted_content_sha256":target.accepted}))
            .collect()
    }
}

/// What a [`Worker`] is built from.
pub struct Settings {
    pub policy: Config,
    pub scope: Scope,
    /// The installed snapshots.
    pub directory: PathBuf,
    /// One for every target of `policy`.
    pub tokens: Vec<String>,
}
pub struct Worker {
    targets: Targets,
    directory: PathBuf,
    scope: Scope,
    interval: Duration,
    hub: Arc<PublicationHub>,
}
impl Worker {
    pub fn new(settings: Settings, hub: Arc<PublicationHub>) -> Result<Self, AppError> {
        let Settings {
            policy,
            scope,
            directory,
            tokens,
        } = settings;
        policy.validate(&scope, Some(&directory))?;
        Ok(Self {
            targets: Targets::new(&policy, &tokens, scope.clone())?,
            directory,
            scope,
            interval: Duration::from_secs(policy.interval_seconds),
            hub,
        })
    }
    /// Reconcile the durable committed pointer; never modify publication state.
    pub async fn reconcile(&mut self) -> Result<usize, Error> {
        let directory = self.directory.clone();
        let scope = self.scope.clone();
        let hash = tokio::task::spawn_blocking(move || {
            let document = crate::master_registry::manifest(&directory, None, scope)
                .map_err(|_| Error::Delivery)?;
            let manifest: crate::master_registry::PublishedManifest =
                serde_json::from_slice(&document.bytes).map_err(|_| Error::Delivery)?;
            Ok::<_, Error>(manifest.content_sha256)
        })
        .await
        .map_err(|_| Error::Delivery)??;
        self.targets.deliver(&hash).await
    }
    pub async fn run(mut self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                result = self.reconcile() => {
                    if result.is_err() { tracing::warn!("Master notification reconciliation incomplete; retrying on next interval"); }
                }
            }
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = self.hub.installed_for_notices() => {},
                _ = tokio::time::sleep(self.interval) => {},
            }
        }
    }
}
