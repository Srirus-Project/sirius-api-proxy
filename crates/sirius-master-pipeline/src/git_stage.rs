//! Publishes the installed snapshot to Git: the section `master_git` and its worker. A failure never
//! changes the installed snapshot.
use crate::{
    hub::PublicationHub,
    reconciler::{reconcile, PublicationStage},
};
use serde::Deserialize;
use serde_json::json;
use sirius_core::{error::AppError, region::Region, scope::Scope};
use sirius_master_git as git;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub commit: git::CommitPolicy,
    pub state_directory: PathBuf,
    #[serde(default = "interval")]
    pub interval_seconds: u64,
    pub remote: Option<git::Remote>,
    /// `native` (default, 1.2.0 tree) or `indented_root` (re-indented tables + version.json).
    #[serde(default)]
    pub layout: git::Layout,
    /// Published branch, locally and on the remote.
    #[serde(default = "branch")]
    pub branch: String,
    /// Seconds for all Git commands of one publication attempt (10–600).
    #[serde(default = "timeout")]
    pub timeout_seconds: u64,
}
fn interval() -> u64 {
    300
}
fn branch() -> String {
    git::DEFAULT_BRANCH.into()
}
fn timeout() -> u64 {
    git::DEFAULT_TIMEOUT_SECONDS
}
impl Config {
    pub fn options(&self) -> git::Options {
        git::Options {
            layout: self.layout,
            branch: self.branch.clone(),
            timeout_seconds: self.timeout_seconds,
        }
    }
    /// `directory` is where the region installs its snapshots. The variables that the remote names
    /// are not read.
    pub fn validate(&self, region: Region, directory: Option<&Path>) -> Result<(), AppError> {
        self.commit
            .validate()
            .map_err(|_| AppError::Config("invalid Master Git commit policy"))?;
        self.options().validate().map_err(|error| match error {
            git::Error::TimeoutConfig => AppError::Config("invalid Master Git timeout_seconds"),
            _ => AppError::Config("invalid Master Git branch"),
        })?;
        if !cfg!(any(unix, windows))
            || !region.master_supported()
            || self.state_directory.as_os_str().is_empty()
            || directory.is_none_or(|p| p.as_os_str().is_empty() || p == self.state_directory)
            || !(10..=86400).contains(&self.interval_seconds)
        {
            return Err(AppError::Config(
                "invalid Master Git publication configuration",
            ));
        }
        if let Some(remote) = &self.remote {
            remote
                .validate_settings()
                .map_err(|_| AppError::Config("invalid Master Git remote configuration"))?;
        }
        Ok(())
    }
}
/// What a [`Worker`] is built from. Git reads its credentials itself, from the variables that
/// `policy.remote` names.
pub struct Settings {
    pub policy: Config,
    pub scope: Scope,
    /// The installed snapshots.
    pub directory: PathBuf,
}
pub struct Worker {
    config: Config,
    source: PathBuf,
    scope: Scope,
    hub: Arc<PublicationHub>,
    last_success: Option<git::Receipt>,
}
impl Worker {
    pub fn new(settings: Settings, hub: Arc<PublicationHub>) -> Result<Self, AppError> {
        let Settings {
            policy,
            scope,
            directory,
        } = settings;
        policy.validate(scope.region, Some(&directory))?;
        Ok(Self {
            config: policy,
            source: directory,
            scope,
            hub,
            last_success: None,
        })
    }
    pub async fn update_once(&mut self) -> Result<git::Receipt, git::Error> {
        self.hub
            .record_git(json!({"status":"running","last_success":self.last_success}));
        let result = match &self.config.remote {
            Some(remote) => {
                git::publish_with_options(
                    &self.source,
                    &self.config.state_directory,
                    self.scope.clone(),
                    remote,
                    &self.config.commit,
                    &self.config.options(),
                )
                .await
            }
            None => {
                git::commit_with_options(
                    &self.source,
                    &self.config.state_directory,
                    self.scope.clone(),
                    &self.config.commit,
                    &self.config.options(),
                )
                .await
            }
        };
        match &result {
            Ok(receipt) => {
                self.last_success = Some(receipt.clone());
                self.hub.record_git(json!({"status":"ready","checked_at":chrono::Utc::now(),"last_success":receipt}));
            }
            Err(error) => {
                let code = match error {
                    git::Error::CommitConfig => "commit_config",
                    git::Error::Ownership => "ownership",
                    git::Error::Locked => "locked",
                    git::Error::Snapshot => "snapshot",
                    git::Error::RemoteConfig => "remote_config",
                    git::Error::RemoteChanged => "remote_history",
                    git::Error::Git => "git_operation",
                    git::Error::LayoutConfig => "layout_config",
                    git::Error::AssetVersion => "asset_version_unavailable",
                    // Produced only by the explicit `master-git-adopt` command, never here.
                    git::Error::NotAdoptable => "not_adoptable",
                    // Rejected by `Config::validate` before the worker starts.
                    git::Error::TimeoutConfig => "timeout_config",
                };
                self.hub.record_git(json!({"status":"failed","checked_at":chrono::Utc::now(),"error_code":code,"last_success":self.last_success}));
                tracing::warn!(
                    error_code = code,
                    "Master Git publication failed; installed Master is unchanged"
                );
            }
        }
        result
    }
    pub async fn run(self, stop: watch::Receiver<bool>) {
        let interval = Duration::from_secs(self.config.interval_seconds);
        reconcile(self, interval, stop).await;
    }
}
impl PublicationStage for Worker {
    async fn pass(&mut self) {
        // The status and the log have the result already.
        let _ = self.update_once().await;
    }
    async fn woken(&self) {
        self.hub.installed_for_git().await;
    }
    fn stopped(&mut self) {
        self.hub
            .record_git(json!({"status":"stopped","last_success":self.last_success}));
    }
}
