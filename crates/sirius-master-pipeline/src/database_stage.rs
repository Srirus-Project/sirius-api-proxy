//! Publishes the installed snapshot to PostgreSQL: the section `master_database` and its worker. A
//! failure never changes the installed snapshot and never stops another publisher.
use crate::{
    hub::PublicationHub,
    reconciler::{reconcile, PublicationStage},
};
use serde::Deserialize;
use serde_json::json;
use sirius_core::{error::AppError, region::Region, scope::Scope};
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
        if !region.master_supported()
            || directory.is_none_or(|p| p.as_os_str().is_empty())
            || !(10..=86400).contains(&self.interval_seconds)
        {
            return Err(AppError::Config(
                "invalid Master database publication configuration",
            ));
        }
        self.connection
            .validate()
            .map_err(|_| AppError::Config("invalid Master database connection configuration"))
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
    last_success: Option<db::Receipt>,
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
    pub async fn update_once(&mut self) -> Result<db::Receipt, db::Error> {
        self.hub
            .record_database(json!({"status":"running","last_success":self.last_success}));
        let result = db::publish(&self.config.connection, &self.source, self.scope.clone()).await;
        match &result {
            Ok(receipt) => {
                self.last_success = Some(receipt.clone());
                self.hub.record_database(json!({"status":"ready","checked_at":chrono::Utc::now(),"last_success":receipt}));
            }
            Err(error) => {
                let code = match error {
                    db::Error::NotFound => "not_found",
                    db::Error::InvalidRequest => "invalid_request",
                    db::Error::Config => "configuration",
                    db::Error::Secret => "secret_unavailable",
                    db::Error::Snapshot => "snapshot",
                    db::Error::Database => "database_operation",
                    db::Error::Timeout => "timeout",
                    db::Error::Integrity => "integrity",
                };
                self.hub.record_database(json!({"status":"failed","checked_at":chrono::Utc::now(),"error_code":code,"last_success":self.last_success}));
                tracing::warn!(
                    error_code = code,
                    "Master database publication failed; installed Master is unchanged"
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
        self.hub.installed_for_database().await;
    }
    fn stopped(&mut self) {
        self.hub
            .record_database(json!({"status":"stopped","last_success":self.last_success}));
    }
}
