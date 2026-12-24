//! Announces the installed snapshot at the start, after every installation and in its interval.
use super::{Error, Settings, Targets};
use crate::hub::PublicationHub;
use sirius_core::{error::AppError, scope::Scope};
use sirius_master::published::{manifest, PublishedManifest};
use std::{path::PathBuf, sync::Arc, time::Duration};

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
            let document = manifest(&directory, None, scope).map_err(|_| Error::Delivery)?;
            let manifest: PublishedManifest =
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
