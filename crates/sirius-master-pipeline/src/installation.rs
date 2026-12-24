//! What a pass that installs snapshots has done. Whoever asks for it decides by [`Installation`]; its JSON
//! is only shown, as the `result` of the status document and as the answer of the command.
use serde::Serialize;
use sirius_master::retention::{retain, Retention};
use std::path::Path;

#[derive(Clone, Serialize)]
pub struct Installation<D> {
    action: Action,
    /// What the kind of the installation tells about its source and the snapshot.
    #[serde(flatten)]
    details: D,
    /// Old snapshots that were removed after the pass. Absent without a retention.
    #[serde(skip_serializing_if = "Option::is_none")]
    pruned_snapshots: Option<usize>,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Updated,
    Unchanged,
}
impl<D> Installation<D> {
    /// There is a new snapshot, and `CURRENT` points to it.
    pub(crate) fn updated(details: D) -> Self {
        Self::new(Action::Updated, details)
    }
    /// The installed snapshot is the one that the source has.
    pub(crate) fn unchanged(details: D) -> Self {
        Self::new(Action::Unchanged, details)
    }
    fn new(action: Action, details: D) -> Self {
        Self {
            action,
            details,
            pruned_snapshots: None,
        }
    }
    pub fn changed(&self) -> bool {
        self.action == Action::Updated
    }
    /// Removes what `retention` no longer keeps. A failure of that is in the log and changes nothing
    /// here.
    pub(crate) async fn prune(&mut self, directory: &Path, retention: Option<Retention>) {
        self.pruned_snapshots = retain(directory, retention).await;
    }
}
