//! Publishes the installed snapshot to PostgreSQL: the section `master_database` and its worker. A
//! failure never changes the installed snapshot and never stops another publisher.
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
use sirius_master_db as db;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub connection: db::Config,
    #[serde(default = "interval")]
    pub interval_seconds: u64,
}
fn interval() -> u64 {
    300
}
impl Config {
    /// `directory` is where the region installs its snapshots.
    pub fn validate(&self, region: Region, directory: Option<&Path>) -> Result<(), AppError> {
        Ok(collect(|problems| self.check(problems, region, directory))?)
    }
    pub fn check(&self, problems: &mut Problems, region: Region, directory: Option<&Path>) {
        problems.unless(region.master_supported(), "", NO_MASTER);
        needs_directory(problems, directory);
        problems.range("interval_seconds", self.interval_seconds, 10..=86_400);
        problems.within("connection", |problems| self.connection.check(problems));
    }
}
/// What a [`Worker`] is built from. The password stays in its variable until a connection needs it.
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
    status: Publications<db::Receipt>,
}
impl Worker {
    pub fn new(settings: Settings, hub: Arc<PublicationHub>) -> Result<Self, AppError> {
        let Settings {
            policy,
            scope,
            directory,
        } = settings;
        policy.validate(scope.region, Some(&directory))?;
        let meter = Meter::new(scope.region, hub::Worker::Database.name());
        let sink = Sink::database(scope.region);
        Ok(Self {
            config: policy,
            source: directory,
            scope,
            hub,
            status: Publications::new(meter, sink),
        })
    }
    pub async fn update_once(&mut self) -> Result<db::Receipt, db::Error> {
        self.hub.record_database(self.status.begin());
        let result = db::publish(&self.config.connection, &self.source, self.scope.clone()).await;
        self.hub.record_database(self.status.settle(&result, code));
        if let Err(error) = &result {
            tracing::warn!(
                error_code = code(error),
                "Master database publication failed; installed Master is unchanged"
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
        self.hub.installed_for_database().await;
    }
    fn stopped(&mut self) {
        self.hub.record_database(self.status.stopped());
    }
}
impl Receipt for db::Receipt {
    fn content(&self) -> &str {
        &self.content_sha256
    }
    fn changed(&self) -> bool {
        self.changed
    }
}
/// Stable: alerts select these.
pub fn code(error: &db::Error) -> &'static str {
    match error {
        db::Error::NotFound => "not_found",
        db::Error::InvalidRequest => "invalid_request",
        db::Error::Config => "configuration",
        db::Error::Secret => "secret_unavailable",
        db::Error::Snapshot => "snapshot",
        db::Error::Database => "database_operation",
        db::Error::Timeout => "timeout",
        db::Error::Integrity => "integrity",
    }
}
