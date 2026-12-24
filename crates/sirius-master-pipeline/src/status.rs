//! What the passes of a worker have led to, for its status document and its log.
//!
//! A stage renders a document of its own and adds [`Progress`], which means the same everywhere and also
//! writes the metrics of the worker. An error is told as a [`Step`] and a code. Both are closed sets, so
//! neither a path nor a URL nor a part of an answer can get into a document, a log or a metric.

use crate::metrics::{self, Installed, Meter, Sink};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use sirius_core::scope::Scope;
use sirius_master::error::MasterError;
use std::{
    path::PathBuf,
    sync::{Mutex, PoisonError, RwLock},
};
use tokio::time::Instant;

/// The document that an internal route shows about a worker. The worker replaces it as a whole.
pub struct StatusDocument(RwLock<Value>);
impl StatusDocument {
    pub fn new(document: Value) -> Self {
        Self(RwLock::new(document))
    }
    pub fn set(&self, document: Value) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = document;
    }
    pub fn get(&self) -> Value {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// What a pass is doing. Beside an error it tells which part is broken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    /// Waits for its turn and takes the write lock of the snapshots.
    #[default]
    Lock,
    /// Asks the game what it has now.
    Version,
    /// Reads the manifest of the source.
    Manifest,
    /// Loads the tables.
    Download,
    /// Decrypts the tables if they are encrypted, and verifies them.
    Decode,
    /// Makes the result visible: moves `CURRENT`, pushes the commit, commits the transaction.
    Publish,
}
impl Step {
    pub fn name(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Version => "version",
            Self::Manifest => "manifest",
            Self::Download => "download",
            Self::Decode => "decode",
            Self::Publish => "publish",
        }
    }
}

/// The step that a pass has reached. It lives outside the work, because work that is dropped at its
/// deadline cannot say any more where it was.
#[derive(Default)]
pub(crate) struct Position(Mutex<Step>);
impl Position {
    pub(crate) fn enter(&self, step: Step) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = step;
    }
    pub(crate) fn step(&self) -> Step {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Why a pass failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cause {
    pub step: Step,
    /// Stable: alerts select it.
    pub code: &'static str,
}

/// A pass that installed nothing: the error for whoever called, and its cause for the operator.
#[derive(Debug)]
pub struct Failure<E> {
    pub error: E,
    pub cause: Cause,
}

/// The code of a failure of the snapshot store.
pub(crate) fn store_code(error: &MasterError) -> &'static str {
    match error {
        MasterError::Busy => "writer_busy",
        MasterError::NotFound => "not_found",
        MasterError::Io(_) => "storage",
        MasterError::Format => "invalid_format",
        MasterError::Limit => "size_limit",
        MasterError::Integrity => "integrity",
        MasterError::Cipher => "decryption",
        MasterError::Key => "invalid_key",
    }
}

/// How a pass ended.
pub enum Outcome {
    /// Something new was carried over.
    Changed,
    /// There was nothing to do, which is a success as well.
    Unchanged,
    Failure(Cause),
    /// A state of the game and not a fault of the worker. It neither adds to the failures nor ends
    /// them.
    Maintenance,
    /// Nothing was tried, because the last attempts failed. What they left stays.
    Held,
}

impl Outcome {
    pub fn success(changed: bool) -> Self {
        match changed {
            true => Self::Changed,
            false => Self::Unchanged,
        }
    }
    /// Of a pass that installs snapshots, from its answer.
    pub(crate) fn installation(answer: &Value) -> Self {
        Self::success(answer["action"] == "updated")
    }
    /// For the metrics.
    fn result(&self) -> &'static str {
        match self {
            Self::Changed => metrics::CHANGED,
            Self::Unchanged => metrics::UNCHANGED,
            Self::Failure(_) => metrics::FAILED,
            Self::Maintenance => "maintenance",
            Self::Held => "held",
        }
    }
}

/// How far a worker has come, without what it did or why it failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Failed passes since the last success.
    pub consecutive_failures: u32,
    pub last_success_at: Option<DateTime<Utc>>,
}
impl Tally {
    /// From a document that [`Progress::describe`] has completed, or from the one that a worker has
    /// before its first pass.
    pub(crate) fn read(document: &Value) -> Self {
        let failures = document["consecutive_failures"].as_u64().unwrap_or(0);
        let succeeded = document["last_success_at"].as_str();
        Self {
            consecutive_failures: failures.try_into().unwrap_or(u32::MAX),
            last_success_at: succeeded.and_then(|at| at.parse().ok()),
        }
    }
}

/// What a worker remembers of its passes. A later pass replaces only what it knows better, so neither
/// a running nor a failed one hides the last success.
///
/// The default has no metrics. It is for work that is a part of the passes of another worker.
#[derive(Default)]
pub struct Progress {
    meter: Option<Meter>,
    /// When the pass that is running began.
    began: Option<Instant>,
    checked: Option<DateTime<Utc>>,
    succeeded: Option<DateTime<Utc>>,
    failed: Option<(DateTime<Utc>, Cause)>,
    /// Since the last success.
    failures: u32,
    /// Since when the game has been under maintenance.
    maintenance: Option<DateTime<Utc>>,
}
impl Progress {
    /// The passes of the worker that `meter` names.
    pub fn of(meter: Meter) -> Self {
        Self {
            meter: Some(meter),
            ..Self::default()
        }
    }
    /// For a worker that installs snapshots in `directory`, before its first pass. The metrics begin with
    /// the snapshot that is there, and with its installation as the last success. The documents know
    /// only the passes of this process.
    pub async fn resume(&self, directory: PathBuf, scope: Scope) -> Installed {
        let mut installed = Installed::new(directory, scope);
        if let (Some(at), Some(meter)) = (installed.refresh().await, &self.meter) {
            meter.succeeded(at);
        }
        installed
    }
    /// A pass begins now.
    pub fn begin(&mut self) {
        self.began = Some(Instant::now());
    }
    /// Counts the pass that ends `now`.
    pub fn settle(&mut self, now: DateTime<Utc>, outcome: Outcome) {
        self.checked = Some(now);
        match outcome {
            Outcome::Changed | Outcome::Unchanged => {
                self.succeeded = Some(now);
                self.failures = 0;
                self.maintenance_ended();
            }
            Outcome::Failure(cause) => {
                self.failed = Some((now, cause));
                self.failures = self.failures.saturating_add(1);
            }
            Outcome::Maintenance => {
                self.maintenance.get_or_insert(now);
            }
            Outcome::Held => {}
        }
        self.measure(now, outcome);
    }
    fn measure(&mut self, now: DateTime<Utc>, outcome: Outcome) {
        let took = self.began.take().map(|began| began.elapsed());
        let Some(meter) = &self.meter else {
            return;
        };
        meter.run(outcome.result(), took.unwrap_or_default());
        meter.consecutive_failures(self.failures);
        match outcome {
            Outcome::Changed | Outcome::Unchanged => meter.succeeded(now),
            Outcome::Failure(cause) => self.also_failed(cause),
            Outcome::Maintenance | Outcome::Held => {}
        }
    }
    /// Another fault of a pass that failed. The metrics have every one, the document only that of the
    /// outcome.
    pub fn also_failed(&self, cause: Cause) {
        if let Some(meter) = &self.meter {
            meter.failure(cause.step.name(), cause.code);
        }
    }
    /// Failed passes since the last success.
    pub fn failures(&self) -> u32 {
        self.failures
    }
    pub fn tally(&self) -> Tally {
        Tally {
            consecutive_failures: self.failures,
            last_success_at: self.succeeded,
        }
    }
    /// The game has announced something. A failure alone does not show that: the pass may not have
    /// asked the game, or not have reached it.
    pub(crate) fn maintenance_ended(&mut self) {
        self.maintenance = None;
    }
    pub(crate) fn maintenance_since(&self) -> Option<DateTime<Utc>> {
        self.maintenance
    }
    /// Adds the keys that every status document has to the one of a stage.
    pub fn describe(&self, mut document: Value) -> Value {
        document["last_checked_at"] = json!(self.checked);
        document["last_success_at"] = json!(self.succeeded);
        document["consecutive_failures"] = json!(self.failures);
        document["last_error"] = match self.failed {
            Some((at, Cause { step, code })) => json!({"step":step.name(),"code":code,"at":at}),
            None => Value::Null,
        };
        if let Some(since) = self.maintenance {
            document["maintenance_since"] = json!(since);
        }
        document
    }
}

/// What a sink answers about a publication that succeeded.
pub(crate) trait Receipt: Clone + Serialize {
    /// The hash of the content that the sink has now.
    fn content(&self) -> &str;
    /// Whether this publication brought it there.
    fn changed(&self) -> bool;
}

/// The status of a stage that publishes the installed snapshot to `sink`.
pub(crate) struct Publications<R> {
    progress: Progress,
    sink: Sink,
    last: Option<R>,
}
impl<R: Receipt> Publications<R> {
    pub(crate) fn new(meter: Meter, sink: Sink) -> Self {
        Self {
            progress: Progress::of(meter),
            sink,
            last: None,
        }
    }
    pub(crate) fn begin(&mut self) -> Value {
        self.progress.begin();
        self.document(json!({"status":"running"}))
    }
    /// Counts the pass that ends now. Reading the snapshot is a part of the publication, so its
    /// failures have codes and no step of their own.
    pub(crate) fn settle<E>(
        &mut self,
        result: &Result<R, E>,
        code: impl FnOnce(&E) -> &'static str,
    ) -> Value {
        let now = Utc::now();
        match result {
            Ok(receipt) => {
                let new = self.sink.published(receipt.content(), receipt.changed());
                self.last = Some(receipt.clone());
                self.progress.settle(now, Outcome::success(new));
                self.document(json!({"status":"ready","checked_at":now}))
            }
            Err(error) => {
                let (step, code) = (Step::Publish, code(error));
                let cause = Cause { step, code };
                self.progress.settle(now, Outcome::Failure(cause));
                self.document(json!({"status":"failed","checked_at":now,"error_code":code}))
            }
        }
    }
    pub(crate) fn stopped(&self) -> Value {
        self.document(json!({"status":"stopped"}))
    }
    fn document(&self, document: Value) -> Value {
        let mut document = self.progress.describe(document);
        document["last_success"] = json!(self.last);
        document
    }
}
