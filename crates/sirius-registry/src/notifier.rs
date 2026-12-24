//! Tells the consumers of a registry what it serves now.
use crate::{
    config::invalid,
    owner::Owner,
    source::{Selection, Source},
};
use serde_json::{json, Value};
use sirius_core::error::AppError;
use sirius_master::published::PublishedManifest;
use sirius_master_pipeline::notify::{Config, Targets};
use std::{sync::Arc, time::Duration};
use tokio::sync::{watch, RwLock};

/// The document that an internal route shows about the notifier.
pub(crate) type Status = Arc<RwLock<Value>>;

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
    status: Status,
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
            source,
            owner,
            status: Arc::new(RwLock::new(
                json!({"status":"pending","content_sha256":null,"targets":[]}),
            )),
        })
    }
    pub(crate) fn status(&self) -> Status {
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
        let hash = match self.served_hash().await {
            Ok(hash) => hash,
            Err(_) => {
                *self.status.write().await = json!({"status":"unavailable","error_code":"served_state_unavailable","content_sha256":null,"targets":self.targets.status()});
                return Err("served_state_unavailable");
            }
        };
        let result = self.targets.deliver(&hash).await;
        let status = if result.is_ok() { "ready" } else { "retrying" };
        *self.status.write().await = json!({"status":status,"content_sha256":hash,"checked_at":chrono::Utc::now(),"targets":self.targets.status()});
        result.map_err(|_| "delivery_incomplete")
    }
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {biased;
                _ = shutdown.changed() => break,
                result = self.reconcile() => {
                    if let Err(code) = result {
                        tracing::warn!(error_code = code, "Registry notification incomplete; retrying on next interval");
                    }
                }
            }
            tokio::select! {biased;
                _ = shutdown.changed() => break,
                _ = async {
                    match &self.owner {
                        Some(owner) => owner.publication_notified().await,
                        None => std::future::pending().await,
                    }
                } => {},
                _ = tokio::time::sleep(self.interval) => {},
            }
        }
        let mut status = self.status.write().await;
        status["status"] = json!("stopped");
    }
}
