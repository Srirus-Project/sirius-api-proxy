//! Repeats the synchronization in its interval and whenever an owner announces something.
use super::Syncer;
use crate::{
    reconciler::{reconcile, PublicationStage},
    status::Failure,
};
use std::sync::Arc;
use tokio::sync::watch;

struct Stage(Arc<Syncer>);
impl PublicationStage for Stage {
    async fn pass(&mut self) {
        if let Err(Failure { cause, .. }) = self.0.check().await {
            tracing::warn!(
                event = "master_sync_failed",
                error_code = cause.code,
                stage = cause.step.name(),
                "Master sync failed; installed snapshot retained"
            );
        }
    }
    /// A registry owner takes the announcements itself, so none arrives without a hub.
    async fn woken(&self) {
        match &self.0.hub {
            Some(hub) => hub.sync_requested().await,
            None => std::future::pending().await,
        }
    }
}
impl Syncer {
    pub async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        let interval = self.interval;
        reconcile(Stage(self), interval, shutdown).await;
    }
}
