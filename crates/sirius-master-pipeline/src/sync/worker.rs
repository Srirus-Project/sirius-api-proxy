//! Repeats the synchronization in its interval and whenever an owner announces something.
use super::Syncer;
use crate::{
    metrics::Installed,
    reconciler::{reconcile, PublicationStage},
    status::Failure,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

struct Stage {
    syncer: Arc<Syncer>,
    installed: Installed,
}
impl PublicationStage for Stage {
    async fn pass(&mut self) {
        if let Err(Failure { cause, .. }) = self.syncer.check().await {
            tracing::warn!(
                event = "master_sync_failed",
                error_code = cause.code,
                stage = cause.step.name(),
                "Master sync failed; installed snapshot retained"
            );
        }
        self.installed.refresh().await;
    }
    fn pause(&self) -> Duration {
        self.syncer.interval
    }
    /// A registry owner takes the announcements itself, so none arrives without a hub.
    async fn woken(&mut self) {
        match &self.syncer.hub {
            Some(hub) => hub.sync_requested().await,
            None => std::future::pending().await,
        }
    }
}
impl Syncer {
    pub async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        let stage = Stage {
            installed: self.resume().await,
            syncer: self,
        };
        reconcile(stage, shutdown).await;
    }
}
