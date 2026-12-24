//! Repeats the update in its interval.
use super::MasterUpdater;
use crate::reconciler::{reconcile, PublicationStage};
use std::sync::Arc;
use tokio::sync::watch;

/// The game announces nothing by itself, so nobody wakes this stage.
struct Stage(Arc<MasterUpdater>);
impl PublicationStage for Stage {
    async fn pass(&mut self) {
        match self.0.update_once().await {
            Ok(_) => tracing::info!("Master update check completed"),
            Err(error) => {
                tracing::warn!(error_code=%error,"Master update failed; keeping installed snapshot")
            }
        }
    }
}
impl MasterUpdater {
    pub async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        let interval = self.interval;
        reconcile(Stage(self), interval, shutdown).await;
    }
}
