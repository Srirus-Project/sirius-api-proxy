//! Publishes the installed snapshot to Git: the section `master_git` and its worker. A failure never
//! changes the installed snapshot.
use crate::{
    hub::{self, PublicationHub},
    metrics::{Meter, Sink},
    reconciler::{reconcile, PublicationStage},
    section::{needs_directory, NO_MASTER},
    status::{Publications, Receipt},
};
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, Problems},
    region::Region,
    scope::Scope,
};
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
        Ok(collect(|problems| self.check(problems, region, directory))?)
    }
    pub fn check(&self, problems: &mut Problems, region: Region, directory: Option<&Path>) {
        problems.within("commit", |problems| self.commit.check(problems));
        self.options().check(problems);
        problems.unless(cfg!(any(unix, windows)), "", "is only for Unix and Windows");
        problems.unless(region.master_supported(), "", NO_MASTER);
        problems.unless(
            !self.state_directory.as_os_str().is_empty(),
            "state_directory",
            "must not be empty",
        );
        needs_directory(problems, directory);
        problems.unless(
            directory != Some(&self.state_directory),
            "state_directory",
            "must not be the master_directory of the region",
        );
        problems.range("interval_seconds", self.interval_seconds, 10..=86_400);
        if let Some(remote) = &self.remote {
            problems.within("remote", |problems| remote.check(problems));
        }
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
    status: Publications<git::Receipt>,
}
impl Worker {
    pub fn new(settings: Settings, hub: Arc<PublicationHub>) -> Result<Self, AppError> {
        let Settings {
            policy,
            scope,
            directory,
        } = settings;
        policy.validate(scope.region, Some(&directory))?;
        let meter = Meter::new(scope.region, hub::Worker::Git.name());
        let sink = Sink::git(scope.region);
        Ok(Self {
            config: policy,
            source: directory,
            scope,
            hub,
            status: Publications::new(meter, sink),
        })
    }
    pub async fn update_once(&mut self) -> Result<git::Receipt, git::Error> {
        self.hub.record_git(self.status.begin());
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
        self.hub.record_git(self.status.settle(&result, code));
        if let Err(error) = &result {
            tracing::warn!(
                error_code = code(error),
                "Master Git publication failed; installed Master is unchanged"
            );
        }
        result
    }
    pub async fn run(self, stop: watch::Receiver<bool>) {
        reconcile(self, stop).await;
    }
}
impl PublicationStage for Worker {
    async fn pass(&mut self) {
        // The status and the log have the result already.
        let _ = self.update_once().await;
    }
    fn pause(&self) -> Duration {
        Duration::from_secs(self.config.interval_seconds)
    }
    async fn woken(&mut self) {
        self.hub.installed_for_git().await;
    }
    fn stopped(&mut self) {
        self.hub.record_git(self.status.stopped());
    }
}
impl Receipt for git::Receipt {
    fn content(&self) -> &str {
        &self.content_sha256
    }
    fn changed(&self) -> bool {
        self.changed
    }
}
/// Stable: alerts select these.
fn code(error: &git::Error) -> &'static str {
    match error {
        git::Error::CommitConfig => "commit_config",
        git::Error::Ownership => "ownership",
        git::Error::Locked => "locked",
        git::Error::Snapshot => "snapshot",
        git::Error::RemoteConfig(_) => "remote_config",
        git::Error::RemoteChanged => "remote_history",
        git::Error::Git => "git_operation",
        git::Error::LayoutConfig => "layout_config",
        git::Error::AssetVersion => "asset_version_unavailable",
        // Produced only by the explicit `master-git-adopt` command, never here.
        git::Error::NotAdoptable => "not_adoptable",
        // Rejected by `Config::validate` before the worker starts.
        git::Error::TimeoutConfig => "timeout_config",
    }
}
