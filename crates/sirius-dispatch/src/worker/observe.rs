//! What the game has now.
use super::Worker;
use crate::outbox::Error;
use sirius_internal::snapshot::ResourceSnapshot;

impl Worker {
    /// Observation does not dispatch synchronously from any public/internal snapshot route.
    pub fn observe(&mut self, snapshot: &ResourceSnapshot) -> Result<(), Error> {
        if snapshot.region != self.scope.region
            || snapshot.environment != self.scope.environment
            || snapshot.platform != self.scope.platform.name()
        {
            return Err(Error::Invalid);
        }
        for remote in &self.remotes {
            let identity = remote
                .target
                .identity(snapshot)
                .map_err(|_| Error::Invalid)?;
            self.outbox.observe(identity)?;
        }
        Ok(())
    }
    /// Logs the begin and the end of a maintenance once each. It ends with the next snapshot: other
    /// failures do not tell whether the game is back.
    pub(super) fn note_maintenance(&mut self, maintenance: bool) {
        if std::mem::replace(&mut self.maintenance, maintenance) == maintenance {
            return;
        }
        let region = self.scope.region.name();
        if maintenance {
            tracing::info!(
                region,
                event = "asset_observation_paused",
                "Game is under maintenance; no asset version is observed"
            );
        } else {
            tracing::info!(
                region,
                event = "asset_observation_resumed",
                "Asset versions are observed again after the maintenance"
            );
        }
    }
}
