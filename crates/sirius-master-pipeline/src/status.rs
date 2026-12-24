//! What the passes of a worker have led to, for its status document and its log.
//!
//! A stage renders a document of its own and adds [`Progress`], which means the same everywhere. An
//! error is told as a [`Step`] and a code. Both are closed sets, so neither a path nor a URL nor a
//! part of an answer can get into a document or a log.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use sirius_master::error::MasterError;
use std::sync::{Mutex, PoisonError};

/// What a pass is doing. Beside an error it tells which part is broken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Step {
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
    pub(crate) fn name(self) -> &'static str {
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
pub(crate) struct Cause {
    pub step: Step,
    /// Stable: alerts select it.
    pub code: &'static str,
}

/// A pass that installed nothing: the error for whoever called, and its cause for the operator.
#[derive(Debug)]
pub(crate) struct Failure<E> {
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
pub(crate) enum Outcome {
    /// Also when there was nothing to do.
    Success,
    Failure(Cause),
    /// A state of the game and not a fault of the worker. It neither adds to the failures nor ends
    /// them.
    Maintenance,
    /// Nothing was tried, because the last attempts failed. What they left stays.
    Held,
}

/// What a worker remembers of its passes. A later pass replaces only what it knows better, so neither
/// a running nor a failed one hides the last success.
#[derive(Default)]
pub(crate) struct Progress {
    checked: Option<DateTime<Utc>>,
    succeeded: Option<DateTime<Utc>>,
    failed: Option<(DateTime<Utc>, Cause)>,
    /// Since the last success.
    failures: u32,
    /// Since when the game has been under maintenance.
    maintenance: Option<DateTime<Utc>>,
}
impl Progress {
    /// Counts a pass that ended `now`.
    pub(crate) fn settle(&mut self, now: DateTime<Utc>, outcome: Outcome) {
        self.checked = Some(now);
        match outcome {
            Outcome::Success => {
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
    pub(crate) fn describe(&self, mut document: Value) -> Value {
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

/// The status of a stage that publishes the installed snapshot and gets a receipt for it.
pub(crate) struct Publications<R> {
    progress: Progress,
    last: Option<R>,
}
impl<R> Default for Publications<R> {
    fn default() -> Self {
        Self {
            progress: Progress::default(),
            last: None,
        }
    }
}
impl<R: Clone + Serialize> Publications<R> {
    pub(crate) fn running(&self) -> Value {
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
                self.last = Some(receipt.clone());
                self.progress.settle(now, Outcome::Success);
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
