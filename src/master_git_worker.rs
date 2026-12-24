//! Configured local/remote Master Git publication independent of snapshot installation.
use crate::{error::AppError, master_git};
use serde::Deserialize;
use serde_json::json;
use sirius_core::{region::Region, scope::Scope};
use sirius_master_pipeline::hub::PublicationHub;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub commit: master_git::CommitPolicy,
    pub state_directory: PathBuf,
    #[serde(default = "interval")]
    pub interval_seconds: u64,
    pub remote: Option<master_git::Remote>,
    /// `native` (default, 1.2.0 tree) or `indented_root` (re-indented tables + version.json).
    #[serde(default)]
    pub layout: master_git::Layout,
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
    master_git::DEFAULT_BRANCH.into()
}
fn timeout() -> u64 {
    master_git::DEFAULT_TIMEOUT_SECONDS
}
impl Config {
    pub fn options(&self) -> master_git::Options {
        master_git::Options {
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
            master_git::Error::TimeoutConfig => {
                AppError::Config("invalid Master Git timeout_seconds")
            }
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
    last_success: Option<master_git::Receipt>,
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
    pub async fn update_once(&mut self) -> Result<master_git::Receipt, master_git::Error> {
        self.hub
            .record_git(json!({"status":"running","last_success":self.last_success}));
        let result = match &self.config.remote {
            Some(remote) => {
                master_git::publish_with_options(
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
                master_git::commit_with_options(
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
                    master_git::Error::CommitConfig => "commit_config",
                    master_git::Error::Ownership => "ownership",
                    master_git::Error::Locked => "locked",
                    master_git::Error::Snapshot => "snapshot",
                    master_git::Error::RemoteConfig => "remote_config",
                    master_git::Error::RemoteChanged => "remote_history",
                    master_git::Error::Git => "git_operation",
                    master_git::Error::LayoutConfig => "layout_config",
                    master_git::Error::AssetVersion => "asset_version_unavailable",
                    // Produced only by the explicit `master-git-adopt` command, never here.
                    master_git::Error::NotAdoptable => "not_adoptable",
                    // Rejected by `Config::validate` before the worker starts.
                    master_git::Error::TimeoutConfig => "timeout_config",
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
    pub async fn run(mut self, mut stop: tokio::sync::watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                break;
            }
            tokio::select! { biased; _=stop.changed()=>break, _=self.update_once()=>{} }
            tokio::select! { biased; _=stop.changed()=>break, _=self.hub.installed_for_git()=>{}, _=tokio::time::sleep(Duration::from_secs(self.config.interval_seconds))=>{} }
        }
        self.hub
            .record_git(json!({"status":"stopped","last_success":self.last_success}));
    }
}
