//! Repeats the synchronization in its interval and whenever an owner announces something.
use super::Syncer;
use std::sync::Arc;

impl Syncer {
    /// Waits for an announcement. A registry owner takes them itself, so none arrives here.
    async fn requested(&self) {
        match &self.hub {
            Some(hub) => hub.sync_requested().await,
            None => std::future::pending().await,
        }
    }
    pub async fn run(self: Arc<Self>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                result = self.update_once() => {
                    if result.is_err() {
                        tracing::warn!(error_code = "master_sync_failed", "Master sync failed; installed snapshot retained");
                    }
                }
            }
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = self.requested() => {},
                _ = tokio::time::sleep(self.interval) => {},
            }
        }
    }
}
