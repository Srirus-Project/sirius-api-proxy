//! What the game has now, and what it had before.
use super::{label, Remote, Worker};
use crate::{
    failure::FailureCode,
    outbox::{Error, Identity, State},
};
use sirius_internal::snapshot::ResourceSnapshot;
use std::collections::VecDeque;

/// Enough for sixteen versions at the greatest number of targets.
const REMEMBERED: usize = 256;

/// The identities that this process has recorded for all targets, the latest one last.
///
/// The ledger has no order, so a restart begins without one. What is missing here is older than
/// everything in it.
#[derive(Default)]
pub(super) struct Observed(VecDeque<Identity>);
impl Observed {
    /// Answers whether this is a change: the first resources of the target, or others than before.
    fn record(&mut self, identity: &Identity) -> bool {
        let mut latest = self.0.iter().rev();
        if latest.find(|known| known.same_delivery(identity)) == Some(identity) {
            return false;
        }
        self.0.retain(|known| known != identity);
        if self.0.len() == REMEMBERED {
            self.0.pop_front();
        }
        self.0.push_back(identity.clone());
        true
    }
    /// What `remote` has to get now, if this process knows it already.
    fn latest(&self, remote: &Remote) -> Option<&Identity> {
        let mut latest = self.0.iter().rev();
        latest.find(|identity| remote.receives(identity))
    }
    /// What the target of `identity` had to get after it.
    pub(super) fn newer_than<'a>(
        &'a self,
        identity: &'a Identity,
    ) -> impl Iterator<Item = &'a Identity> {
        let later = self.0.iter().rev().take_while(move |i| *i != identity);
        later.filter(move |i| i.same_delivery(identity))
    }
}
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
            let region = self.scope.region.name();
            let profile = remote.target.profile.as_str();
            let target = label(&remote.destination);
            for key in self.outbox.record(identity.clone())? {
                self.refusals.remove(&key);
                tracing::info!(
                    region,
                    profile,
                    target,
                    event = "asset_dispatch_replaced",
                    "Outdated asset job dropped before an updater accepted it"
                );
            }
            let entry = self.outbox.entries().get(&identity.key()?);
            let superseded = matches!(
                entry.map(|entry| &entry.state),
                Some(State::Failed { code, .. }) if code == FailureCode::Superseded.name()
            );
            // The game went back to resources that were given up for later ones.
            if self.observed.record(&identity) && superseded {
                tracing::warn!(
                    region,
                    profile,
                    target,
                    error_code = FailureCode::Superseded.name(),
                    "Asset dispatch requires operator reconciliation"
                );
            }
        }
        Ok(())
    }
    /// How many targets have failed to get what the game has now. Nothing tries that again by itself.
    pub(super) fn given_up(&self) -> usize {
        let remotes = self.remotes.iter();
        let latest = remotes.filter_map(|remote| self.observed.latest(remote)?.key().ok());
        let failed = latest.filter(|key| {
            let entry = self.outbox.entries().get(key);
            entry.is_some_and(|entry| matches!(entry.state, State::Failed { .. }))
        });
        failed.count()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::identity;

    /// A forgotten identity counts as older than every remembered one, which it is.
    #[test]
    fn observed_identities_keep_their_order_and_are_bounded() {
        let mut observed = Observed::default();
        let mut elsewhere = identity("v0");
        elsewhere.request.profile = "subset".into();
        assert!(observed.record(&elsewhere));
        let versions: Vec<_> = (0..=REMEMBERED)
            .map(|i| identity(&format!("v{i}")))
            .collect();
        for version in &versions {
            assert!(observed.record(version));
            assert!(!observed.record(version));
        }
        assert_eq!(observed.0.len(), REMEMBERED);
        assert_eq!(observed.newer_than(&versions[0]).count(), REMEMBERED);
        let newer: Vec<_> = observed.newer_than(&versions[REMEMBERED - 2]).collect();
        assert_eq!(newer, [&versions[REMEMBERED], &versions[REMEMBERED - 1]]);
        // The game goes back.
        assert!(observed.record(&versions[1]));
        assert_eq!(observed.0.len(), REMEMBERED);
        assert_eq!(observed.newer_than(&versions[1]).count(), 0);
        let newer: Vec<_> = observed.newer_than(&versions[REMEMBERED]).collect();
        assert_eq!(newer, [&versions[1]]);
    }
}
