//! What the workers write for `/metrics`. The names and the labels of these metrics are here and nowhere
//! else.
//!
//! A label has few values: a region, the name of a worker, a constant, or the name of a target from the
//! configuration. A version is one only in the `_info` metric, which drops the versions of the past.
//! Without a recorder all of this does nothing.

use chrono::{DateTime, Utc};
use metrics::{
    counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram, Counter, Gauge,
};
use sirius_core::{region::Region, scope::Scope};
use sirius_master::history::history;
use std::{path::PathBuf, time::Duration};

/// How long the passes take, with the upper bounds of the buckets in seconds. The recorder needs them
/// before the first pass.
pub const RUN_DURATION: (&str, &[f64]) = (
    "sirius_master_run_duration_seconds",
    &[
        0.1, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0,
    ],
);
const RUNS: &str = "sirius_master_runs_total";
const FAILURES: &str = "sirius_master_failures_total";
const CONSECUTIVE_FAILURES: &str = "sirius_master_consecutive_failures";
const LAST_SUCCESS: &str = "sirius_master_last_success_timestamp_seconds";
const PUBLICATIONS: &str = "sirius_master_publications_total";
const NOTICES: &str = "sirius_master_notices_total";
const SNAPSHOT: &str = "sirius_master_snapshot_info";

fn describe() {
    describe_counter!(RUNS, "Passes of a Master worker by their result.");
    describe_counter!(FAILURES, "Failures of a Master worker by step and reason.");
    describe_gauge!(
        CONSECUTIVE_FAILURES,
        "Failed passes of a Master worker since its last success."
    );
    describe_gauge!(
        LAST_SUCCESS,
        "When the last successful pass of a Master worker ended, in Unix time."
    );
    describe_histogram!(
        RUN_DURATION.0,
        "How long the passes of a Master worker take."
    );
    describe_counter!(
        PUBLICATIONS,
        "New Master contents that a sink has received."
    );
    describe_counter!(
        NOTICES,
        "Notices to a consumer of Master data by their result."
    );
    describe_gauge!(SNAPSHOT, "The installed Master snapshot; always 1.");
}

/// The results that every worker can have. They are there from the start, because a counter that
/// appears with its first event does not show an increase.
pub(crate) const CHANGED: &str = "changed";
pub(crate) const UNCHANGED: &str = "unchanged";
pub(crate) const FAILED: &str = "failed";

/// Writes what becomes of the passes of one worker.
#[derive(Clone, Copy)]
pub struct Meter {
    region: &'static str,
    worker: &'static str,
}
impl Meter {
    /// `worker` is its name in the application log.
    pub fn new(region: Region, worker: &'static str) -> Self {
        describe();
        let meter = Self {
            region: region.name(),
            worker,
        };
        for result in [CHANGED, UNCHANGED, FAILED] {
            meter.runs(result).increment(0);
        }
        meter.consecutive_failures(0);
        meter
    }
    fn runs(&self, result: &'static str) -> Counter {
        counter!(RUNS, "region" => self.region, "worker" => self.worker, "result" => result)
    }
    pub(crate) fn run(&self, result: &'static str, took: Duration) {
        self.runs(result).increment(1);
        histogram!(RUN_DURATION.0, "region" => self.region, "worker" => self.worker).record(took);
    }
    pub(crate) fn failure(&self, step: &'static str, code: &'static str) {
        counter!(FAILURES, "region" => self.region, "worker" => self.worker, "step" => step, "code" => code)
            .increment(1);
    }
    pub(crate) fn consecutive_failures(&self, count: u32) {
        gauge!(CONSECUTIVE_FAILURES, "region" => self.region, "worker" => self.worker).set(count);
    }
    pub(crate) fn succeeded(&self, at: DateTime<Utc>) {
        let seconds = at.timestamp_millis() as f64 / 1000.0;
        gauge!(LAST_SUCCESS, "region" => self.region, "worker" => self.worker).set(seconds);
    }
}

/// A place that Master contents get to. Counts those that are new there.
pub struct Sink {
    received: Counter,
    /// The content that is there, as far as this process knows.
    holds: Option<String>,
}
impl Sink {
    /// The directory of the installed snapshots.
    pub(crate) fn files(region: Region) -> Self {
        Self::new(region, "files")
    }
    pub(crate) fn git(region: Region) -> Self {
        Self::new(region, "git")
    }
    pub fn database(region: Region) -> Self {
        Self::new(region, "database")
    }
    fn new(region: Region, sink: &'static str) -> Self {
        describe();
        let received = counter!(PUBLICATIONS, "region" => region.name(), "sink" => sink);
        received.increment(0);
        Self {
            received,
            holds: None,
        }
    }
    /// Counts a content that is known to be new.
    pub(crate) fn received(&self) {
        self.received.increment(1);
    }
    /// A publication of the content with this hash has succeeded. Answers whether the sink has it only
    /// now. `changed` is what the publication says itself. It is false when an earlier attempt brought
    /// the content there but failed afterwards, for example at the push of a commit.
    pub fn published(&mut self, content: &str, changed: bool) -> bool {
        let before = self.holds.replace(content.to_owned());
        let new = changed || before.is_some_and(|before| before != content);
        if new {
            self.received();
        }
        new
    }
}

/// Counts the notices to the targets of one region.
pub(crate) struct Notices(&'static str);
impl Notices {
    pub(crate) fn new<'a>(region: Region, targets: impl Iterator<Item = &'a str>) -> Self {
        describe();
        let notices = Self(region.name());
        for target in targets {
            for accepted in [true, false] {
                notices.to(target, accepted).increment(0);
            }
        }
        notices
    }
    fn to(&self, target: &str, accepted: bool) -> Counter {
        let result = if accepted { "accepted" } else { FAILED };
        counter!(NOTICES, "region" => self.0, "target" => target.to_owned(), "result" => result)
    }
    pub(crate) fn sent(&self, target: &str, accepted: bool) {
        self.to(target, accepted).increment(1);
    }
}

/// Shows which snapshot is installed in a directory.
pub struct Installed {
    directory: PathBuf,
    scope: Scope,
    shown: Option<Version>,
}
#[derive(PartialEq)]
struct Version {
    master: String,
    /// Empty when the snapshot does not name one.
    resource: String,
}
impl Installed {
    pub fn new(directory: PathBuf, scope: Scope) -> Self {
        describe();
        Self {
            directory,
            scope,
            shown: None,
        }
    }
    /// Reads `CURRENT`, which a command of an operator can move as well as a worker. Answers when the
    /// snapshot was installed, if it says so.
    pub async fn refresh(&mut self) -> Option<DateTime<Utc>> {
        let (directory, scope) = (self.directory.clone(), self.scope.clone());
        let newest = tokio::task::spawn_blocking(move || history(&directory, scope, 1));
        // Without a snapshot that can be read there is nothing to show.
        let newest = newest.await.ok().and_then(Result::ok);
        let newest = newest.and_then(|mut history| history.entries.pop());
        let installed_at = newest.as_ref().and_then(|entry| entry.published_at);
        self.show(newest.map(|entry| Version {
            master: entry.version,
            resource: entry.resource_version.unwrap_or_default(),
        }));
        installed_at
    }
    fn show(&mut self, version: Option<Version>) {
        if self.shown == version {
            return;
        }
        // The exporter leaves out an `_info` metric with the value 0.
        for (version, value) in [(&self.shown, 0.0), (&version, 1.0)] {
            if let Some(version) = version {
                self.series(version).set(value);
            }
        }
        self.shown = version;
    }
    fn series(&self, version: &Version) -> Gauge {
        gauge!(
            SNAPSHOT,
            "region" => self.scope.region.name(),
            "version" => version.master.clone(),
            "resource_version" => version.resource.clone()
        )
    }
}
