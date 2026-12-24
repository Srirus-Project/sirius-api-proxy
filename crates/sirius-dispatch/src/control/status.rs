//! The document of `GET .../asset-dispatch/status`.
use crate::{
    failure::{FailureCode, OTHER},
    outbox::{Outbox, State},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

/// Worker state for `GET .../asset-dispatch/status`. Every string is a closed-set constant:
/// no origin, token, target label, updater body or error text is ever stored here.
#[derive(Clone, Serialize)]
pub struct DispatchStatus {
    /// `pending`, `observing`, `reconciling`, `idle` or `stopped`.
    pub status: &'static str,
    /// `shutdown`, `asset_outbox_storage` or `exited` once stopped.
    pub stop_reason: Option<&'static str>,
    pub updated_at: DateTime<Utc>,
    pub cycle_started_at: Option<DateTime<Utc>>,
    pub last_cycle_at: Option<DateTime<Utc>>,
    pub next_cycle_at: Option<DateTime<Utc>>,
    pub last_observation: Option<ObservationStatus>,
    pub last_reconcile: Option<ReconcileStatus>,
    pub entries: EntryCounts,
    /// Working-ledger failures by code; unknown persisted codes count as `other`.
    pub failed_by_code: BTreeMap<&'static str, usize>,
}
#[derive(Clone, Serialize)]
pub struct ObservationStatus {
    pub at: DateTime<Utc>,
    /// `recorded`, `maintenance`, `unavailable`, `rejected`, `capacity_exhausted` or
    /// `storage_failed`.
    pub result: &'static str,
    /// Only for `recorded`; already validated as a dispatch identity component.
    pub resource_version: Option<String>,
}
#[derive(Clone, Serialize)]
pub struct ReconcileStatus {
    pub at: DateTime<Utc>,
    /// `completed` or `storage_failed`.
    pub result: &'static str,
    pub batch: usize,
    pub transport_errors: usize,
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
impl DispatchStatus {
    pub fn pending(outbox: &Outbox, capacity: usize) -> Self {
        let (entries, failed_by_code) = summarize(outbox, capacity, &HashMap::new());
        Self {
            status: "pending",
            stop_reason: None,
            updated_at: Utc::now(),
            cycle_started_at: None,
            last_cycle_at: None,
            next_cycle_at: None,
            last_observation: None,
            last_reconcile: None,
            entries,
            failed_by_code,
        }
    }
    /// What the worker leaves behind when it ends for `reason`.
    pub(crate) fn stop(&mut self, reason: &'static str) {
        self.status = "stopped";
        self.stop_reason = Some(reason);
        self.cycle_started_at = None;
        self.next_cycle_at = None;
    }
}
/// One pass over the working ledger (at most `history_capacity` entries).
pub(crate) fn summarize(
    outbox: &Outbox,
    capacity: usize,
    refusals: &HashMap<String, u32>,
) -> (EntryCounts, BTreeMap<&'static str, usize>) {
    let mut counts = EntryCounts {
        total: outbox.entries().len(),
        capacity,
        ..Default::default()
    };
    let mut failed = BTreeMap::new();
    for (key, entry) in outbox.entries() {
        match &entry.state {
            State::Pending => {
                counts.pending += 1;
                counts.busy_retrying += usize::from(refusals.contains_key(key));
            }
            State::Sending { .. } => counts.sending += 1,
            State::Submitted { .. } => counts.submitted += 1,
            State::Completed { .. } => counts.completed += 1,
            State::Failed { code, .. } => {
                counts.failed += 1;
                let code = FailureCode::from_name(code).map_or(OTHER, FailureCode::name);
                *failed.entry(code).or_default() += 1;
            }
        }
    }
    (counts, failed)
}
