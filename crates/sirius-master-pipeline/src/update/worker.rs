//! Repeats the update in its interval.
use super::{backoff::Backoff, MasterUpdater, UpdateError};
use crate::{
    metrics::Installed,
    reconciler::{reconcile, PublicationStage},
    status::Failure,
};
use chrono::{DateTime, Utc};
use std::{
    mem,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// The game announces nothing by itself, so nobody wakes this stage.
struct Stage {
    updater: Arc<MasterUpdater>,
    /// The beginning of the maintenance that the log has told.
    maintenance: Option<DateTime<Utc>>,
    installed: Installed,
    backoff: Backoff,
}
impl PublicationStage for Stage {
    async fn pass(&mut self) {
        let now = Instant::now();
        let result = self.updater.check(&mut self.backoff, now).await;
        self.tell_maintenance().await;
        let wait = self.backoff.wait(now).map(|wait| wait.as_millis() as u64);
        match result {
            Ok(_) => tracing::info!("Master update check completed"),
            Err(Failure {
                error: UpdateError::Maintenance,
                ..
            }) => {}
            Err(Failure {
                error: UpdateError::Held,
                ..
            }) => tracing::info!(
                event = "master_update_held",
                cooldown_ms = wait,
                "The announced Master version failed repeatedly; its next attempt waits"
            ),
            Err(Failure { error, cause }) => tracing::warn!(
                error_code = cause.code,
                stage = cause.step.name(),
                status = error.http_status(),
                cooldown_ms = wait.filter(|_| error.blames_version()),
                "Master update failed; keeping installed snapshot"
            ),
        }
        self.installed.refresh().await;
    }
    fn pause(&self) -> Duration {
        self.updater.interval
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
        let stage = Stage {
            maintenance: None,
            installed: self.resume().await,
            backoff: Backoff::new(self.interval),
            updater: self,
        };
        reconcile(stage, shutdown).await;
    }
}
