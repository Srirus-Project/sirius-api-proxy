//! Repeats the update in its interval.
use super::{MasterUpdater, UpdateError};
use crate::{
    reconciler::{reconcile, PublicationStage},
    status::Failure,
};
use chrono::{DateTime, Utc};
use std::{mem, sync::Arc};
use tokio::sync::watch;

/// The game announces nothing by itself, so nobody wakes this stage.
struct Stage {
    updater: Arc<MasterUpdater>,
    /// The beginning of the maintenance that the log has told.
    maintenance: Option<DateTime<Utc>>,
}
impl PublicationStage for Stage {
    async fn pass(&mut self) {
        let result = self.updater.check().await;
        self.tell_maintenance().await;
        match result {
            Ok(_) => tracing::info!("Master update check completed"),
            Err(Failure {
                error: UpdateError::Maintenance,
                ..
            }) => {}
            Err(Failure { error, cause }) => tracing::warn!(
                error_code = cause.code,
                stage = cause.step.name(),
                status = error.http_status(),
                "Master update failed; keeping installed snapshot"
            ),
        }
    }
}
impl Stage {
    /// Once at the start and once at the end, however many passes are in between and whatever they
    /// fail with.
    async fn tell_maintenance(&mut self) {
        let since = self.updater.maintenance_since().await;
        let before = mem::replace(&mut self.maintenance, since);
        if before == since {
            return;
        }
        if before.is_some() {
            tracing::info!(
                event = "master_update_maintenance_ended",
                "The game no longer reports maintenance to the Master update"
            );
        }
        if since.is_some() {
            tracing::warn!(
                event = "master_update_maintenance_started",
                "The game is under maintenance; Master update waits for its end"
            );
        }
    }
}
impl MasterUpdater {
    pub async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        let interval = self.interval;
        let stage = Stage {
            updater: self,
            maintenance: None,
        };
        reconcile(stage, interval, shutdown).await;
    }
}
