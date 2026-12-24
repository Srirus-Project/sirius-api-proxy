//! Repeats the update in its interval.
use super::MasterUpdater;
use std::sync::Arc;

impl MasterUpdater {
    pub async fn run(self: Arc<Self>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                result = self.update_once() => {
                    match result {
                        Ok(_) => tracing::info!("Master update check completed"),
                        Err(error) => tracing::warn!(error_code=%error,"Master update failed; keeping installed snapshot"),
                    }
                }
            }
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep(self.interval) => {},
            }
        }
    }
}
