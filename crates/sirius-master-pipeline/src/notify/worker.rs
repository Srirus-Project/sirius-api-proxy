//! Announces the installed snapshot at the start, after every installation and in its interval.
use super::{Error, Settings, Targets};
use crate::{
    hub::PublicationHub,
    metrics::Meter,
    reconciler::{reconcile, PublicationStage},
    status::{Cause, Outcome, Progress, Step},
};
use chrono::Utc;
use sirius_core::{error::AppError, scope::Scope};
use sirius_master::published::{manifest, PublishedManifest};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::watch;

pub struct Worker {
    targets: Targets,
    directory: PathBuf,
    scope: Scope,
    interval: Duration,
    hub: Arc<PublicationHub>,
    progress: Progress,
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
            progress: Progress::of(Meter::new(scope.region, "master_notify")),
            directory,
            scope,
            interval: Duration::from_secs(policy.interval_seconds),
            hub,
        })
    }
    /// Reconcile the durable committed pointer; never modify publication state.
    pub async fn reconcile(&mut self) -> Result<usize, Error> {
        self.progress.begin();
        let result = match self.installed_hash().await {
            Ok(hash) => self.targets.deliver(&hash).await,
            Err(error) => Err(error),
        };
        let outcome = match &result {
            Ok(accepted) => Outcome::success(*accepted > 0),
            Err(error) => Outcome::Failure(Cause {
                step: match error {
                    Error::Snapshot => Step::Manifest,
                    Error::Config | Error::Delivery => Step::Publish,
                },
                code: error.code(),
            }),
        };
        self.progress.settle(Utc::now(), outcome);
        result
    }
    /// The content that consumers find when they ask now.
    async fn installed_hash(&self) -> Result<String, Error> {
        let directory = self.directory.clone();
        let scope = self.scope.clone();
        tokio::task::spawn_blocking(move || {
            let document = manifest(&directory, None, scope).map_err(|_| Error::Snapshot)?;
            let manifest: PublishedManifest =
                serde_json::from_slice(&document.bytes).map_err(|_| Error::Snapshot)?;
            Ok::<_, Error>(manifest.content_sha256)
        })
        .await
        .map_err(|_| Error::Snapshot)?
    }
    pub async fn run(self, shutdown: watch::Receiver<bool>) {
        reconcile(self, shutdown).await;
    }
}
impl PublicationStage for Worker {
    async fn pass(&mut self) {
        if let Err(error) = self.reconcile().await {
            tracing::warn!(
                error_code = error.code(),
                "Master notification reconciliation incomplete; retrying on next interval"
            );
        }
    }
    fn pause(&self) -> Duration {
        self.interval
    }
    async fn woken(&mut self) {
        self.hub.installed_for_notices().await;
    }
}
