//! Tells the consumers of a registry what it serves now.
use crate::{
    config::invalid,
    owner::Owner,
    source::{Selection, Source},
};
use chrono::Utc;
use serde_json::json;
use sirius_core::error::AppError;
use sirius_master::published::PublishedManifest;
use sirius_master_pipeline::{
    metrics::Meter,
    notify::{Config, Targets},
    reconciler::{reconcile, PublicationStage},
    status::{Cause, Outcome, Progress, StatusDocument, Step},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

/// Announces the content this process currently serves: CURRENT for files, the
/// committed database state for PostgreSQL. A staged snapshot whose database
/// publication failed is therefore never announced. Hints only wake consumers,
/// which still fetch and verify the manifest themselves.
pub struct Notifier {
    targets: Targets,
    interval: Duration,
    source: Arc<Source>,
    /// Wakes the notifier when it has published.
    owner: Option<Arc<Owner>>,
    progress: Progress,
    status: Arc<StatusDocument>,
}
impl Notifier {
    /// `tokens` has one for every target of `policy`.
    pub(crate) fn new(
        policy: &Config,
        tokens: &[String],
        source: Arc<Source>,
        owner: Option<Arc<Owner>>,
    ) -> Result<Self, AppError> {
        Ok(Self {
            targets: Targets::new(policy, tokens, source.scope().clone()).map_err(|_| invalid())?,
            interval: Duration::from_secs(policy.interval_seconds),
            progress: Progress::of(Meter::new(source.scope().region, "registry_notify")),
            source,
            owner,
            status: Arc::new(StatusDocument::new(
                json!({"status":"pending","content_sha256":null,"targets":[]}),
            )),
        })
    }
    pub(crate) fn status(&self) -> Arc<StatusDocument> {
        self.status.clone()
    }
    async fn served_hash(&self) -> Result<String, AppError> {
        let document = self.source.manifest(Selection::Current).await?;
        let manifest: PublishedManifest =
            serde_json::from_slice(&document.bytes).map_err(|_| AppError::MasterUnavailable)?;
        Ok(manifest.content_sha256)
    }
    /// Deliver the served hash to every target that has not accepted it.
    pub async fn reconcile(&mut self) -> Result<usize, &'static str> {
        self.progress.begin();
        let (mut document, result) = match self.served_hash().await {
            Ok(hash) => {
                let result = self.targets.deliver(&hash).await;
                let status = if result.is_ok() { "ready" } else { "retrying" };
                (
                    json!({"status":status,"content_sha256":hash,"checked_at":Utc::now()}),
                    result.map_err(|_| (Step::Publish, "delivery_incomplete")),
                )
            }
            Err(_) => {
                let code = "served_state_unavailable";
                (
                    json!({"status":"unavailable","error_code":code,"content_sha256":null}),
                    Err((Step::Manifest, code)),
                )
            }
        };
        let outcome = match result {
            Ok(accepted) => Outcome::success(accepted > 0),
            Err((step, code)) => Outcome::Failure(Cause { step, code }),
        };
        self.progress.settle(Utc::now(), outcome);
        document["targets"] = json!(self.targets.status());
        self.status.set(self.progress.describe(document));
        result.map_err(|(_, code)| code)
    }
    pub async fn run(self, shutdown: watch::Receiver<bool>) {
        reconcile(self, shutdown).await;
    }
}
impl PublicationStage for Notifier {
    async fn pass(&mut self) {
        if let Err(code) = self.reconcile().await {
            tracing::warn!(
                error_code = code,
                "Registry notification incomplete; retrying on next interval"
            );
        }
    }
    fn pause(&self) -> Duration {
        self.interval
    }
    async fn woken(&mut self) {
        match &self.owner {
            Some(owner) => owner.publication_notified().await,
            None => std::future::pending().await,
        }
    }
    fn stopped(&mut self) {
        let mut document = self.status.get();
        document["status"] = json!("stopped");
        self.status.set(document);
    }
}
