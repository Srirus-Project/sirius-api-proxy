//! What the cycles of the worker come to: how each ended, the count of the failures in a row and the
//! deliveries by their state. The status document and the metrics tell the same from here.
use chrono::{DateTime, Utc};
use serde::Serialize;

/// How a cycle of the worker ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cycle {
    /// The game was observed, and every updater that was asked has answered.
    Completed,
    /// The same without an observation, because the game is under maintenance.
    Maintenance,
    /// Something went wrong: the observation, the ledger or a request to an updater.
    Failed,
}
impl Cycle {
    pub(crate) const ALL: [Self; 3] = [Self::Completed, Self::Maintenance, Self::Failed];
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Maintenance => "maintenance",
            Self::Failed => "failed",
        }
    }
}

/// How far the worker has come, for whoever must not see a delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// Failed cycles since the last completed one. A cycle during a maintenance of the game counts as
    /// neither of them.
    pub consecutive_failures: u32,
    pub last_success_at: Option<DateTime<Utc>>,
    /// The targets that do not get what the game has now before an operator helps. Older deliveries
    /// that failed do not count.
    pub given_up: usize,
}
impl Progress {
    pub(crate) fn settle(&mut self, outcome: Cycle) {
        match outcome {
            Cycle::Completed => {
                self.consecutive_failures = 0;
                self.last_success_at = Some(Utc::now());
            }
            Cycle::Failed => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1)
            }
            Cycle::Maintenance => {}
        }
    }
}
/// Working ledger only, like the list's `total`; archived completions are excluded.
#[derive(Clone, Default, Serialize)]
pub struct EntryCounts {
    pub total: usize,
    pub capacity: usize,
    pub pending: usize,
    pub sending: usize,
    pub submitted: usize,
    pub completed: usize,
    pub failed: usize,
    /// Pending entries the updater refused as busy since this process started.
    pub busy_retrying: usize,
}
