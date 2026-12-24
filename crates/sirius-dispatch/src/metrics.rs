//! What the worker writes for `/metrics`. The names and the labels of these metrics are here and nowhere
//! else.
//!
//! The values of the labels are fixed lists, apart from the region. A target is in none of them.
//! Without a recorder all of this does nothing.

use crate::{
    control::EntryCounts,
    failure::{FailureCode, OTHER},
};
use metrics::{
    counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram, Counter,
};
use sirius_core::region::Region;
use std::{collections::BTreeMap, time::Duration};

/// How long the cycles take, with the upper bounds of the buckets in seconds. The recorder needs them
/// before the first cycle.
pub const RUN_DURATION: (&str, &[f64]) = (
    "sirius_asset_dispatch_run_duration_seconds",
    &[0.1, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0],
);
const RUNS: &str = "sirius_asset_dispatch_runs_total";
const FAILURES: &str = "sirius_asset_dispatch_failures_total";
const LAST_SUCCESS: &str = "sirius_asset_dispatch_last_success_timestamp_seconds";
const ENTRIES: &str = "sirius_asset_dispatch_entries";
const FAILED_ENTRIES: &str = "sirius_asset_dispatch_failed_entries";

/// How a cycle of the worker ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cycle {
    /// The game was observed, and every updater that was asked has answered.
    Completed,
    /// The same without an observation, because the game is under maintenance.
    Maintenance,
    /// There was at least one [`Meter::failure`].
    Failed,
}
impl Cycle {
    const ALL: [Self; 3] = [Self::Completed, Self::Maintenance, Self::Failed];
    fn name(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Maintenance => "maintenance",
            Self::Failed => "failed",
        }
    }
}

/// Writes what the worker of one region does.
#[derive(Clone, Copy)]
pub(crate) struct Meter(&'static str);
impl Meter {
    pub(crate) fn new(region: Region) -> Self {
        describe_counter!(RUNS, "Cycles of the asset dispatcher by their result.");
        describe_counter!(
            FAILURES,
            "What went wrong in the cycles of the asset dispatcher, by step and reason."
        );
        describe_histogram!(
            RUN_DURATION.0,
            "How long the cycles of the asset dispatcher take."
        );
        describe_gauge!(
            LAST_SUCCESS,
            "When the last completed cycle of the asset dispatcher ended, in Unix time."
        );
        describe_gauge!(ENTRIES, "Deliveries in the working ledger by their state.");
        describe_gauge!(
            FAILED_ENTRIES,
            "Failed deliveries in the working ledger by their reason."
        );
        let meter = Self(region.name());
        // A counter that appears with its first event does not show an increase.
        for cycle in Cycle::ALL {
            meter.runs(cycle).increment(0);
        }
        meter
    }
    fn runs(self, cycle: Cycle) -> Counter {
        counter!(RUNS, "region" => self.0, "result" => cycle.name())
    }
    /// A cycle ends now.
    pub(crate) fn run(self, cycle: Cycle, took: Duration) {
        self.runs(cycle).increment(1);
        histogram!(RUN_DURATION.0, "region" => self.0).record(took);
        if cycle == Cycle::Completed {
            let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
            gauge!(LAST_SUCCESS, "region" => self.0).set(now);
        }
    }
    /// Something went wrong in a cycle.
    pub(crate) fn failure(self, step: &'static str, code: &'static str) {
        counter!(FAILURES, "region" => self.0, "step" => step, "code" => code).increment(1);
    }
    /// The ledger as it is now. `failed` has only the codes that occur.
    pub(crate) fn ledger(self, entries: &EntryCounts, failed: &BTreeMap<&'static str, usize>) {
        for (state, count) in [
            ("pending", entries.pending),
            ("sending", entries.sending),
            ("submitted", entries.submitted),
            ("completed", entries.completed),
            ("failed", entries.failed),
        ] {
            gauge!(ENTRIES, "region" => self.0, "state" => state).set(count as f64);
        }
        let codes = FailureCode::ALL.iter().map(|code| code.name());
        for code in codes.chain([OTHER]) {
            let count = failed.get(code).copied().unwrap_or_default();
            gauge!(FAILED_ENTRIES, "region" => self.0, "code" => code).set(count as f64);
        }
    }
}
