//! The worker that keeps the snapshots of a registry up to date and publishes them to its database.
use crate::config::OwnerConfig;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sirius_core::{error::AppError, scope::Scope};
use sirius_internal::hint::UpdateHint;
use sirius_master_db as db;
use sirius_master_pipeline::{
    database_stage,
    metrics::{Installed, Meter, Sink},
    reconciler::{doubled, reconcile, PublicationStage},
    status::{Cause, Outcome, Progress, StatusDocument, Step, Tally},
    sync::{self, Syncer},
};
use std::{
    mem,
    path::PathBuf,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex, PoisonError,
    },
    time::Duration,
};
use tokio::sync::{watch, Notify};

/// The wait after a failed publication, which doubles with every further one, and its limit. The next
/// regular pass may come before.
const RETRY: Duration = Duration::from_secs(60);
const LONGEST_RETRY: Duration = Duration::from_secs(30 * 60);

/// What a caller asks for. Requests of one kind before the next pass are one request.
const REFRESH: u8 = 1;
const PUBLISH_LOCAL: u8 = 2;

/// What an [`Owner`] is built from.
pub(crate) struct Settings {
    pub policy: OwnerConfig,
    pub scope: Scope,
    /// Where the snapshots are installed: the served ones, or the staged ones of `database`.
    pub directory: PathBuf,
    pub database: Option<db::Config>,
    /// What `policy.source` accepts for reading.
    pub source_token: Option<String>,
}
/// How far the two halves of the passes have come.
#[derive(Clone, Copy, Default)]
pub(crate) struct Tallies {
    /// Of the synchronization with the source. It stays at the beginning without one.
    pub sync: Tally,
    pub publication: Tally,
}
/// Keeps the snapshots of a registry up to date and publishes them. Every pass ends in its status.
pub struct Owner {
    sync: Option<Arc<Syncer>>,
    scope: Scope,
    directory: PathBuf,
    database: Option<db::Config>,
    interval: Duration,
    meter: Meter,
    wake: Notify,
    published: Notify,
    pending: AtomicU8,
    status: StatusDocument,
    tallies: Mutex<Tallies>,
}
impl Owner {
    pub(crate) fn new(settings: Settings) -> Result<Arc<Self>, AppError> {
        let Settings {
            policy,
            scope,
            directory,
            database,
            source_token,
        } = settings;
        policy.validate()?;
        let interval = policy.interval_seconds();
        let sync = policy
            .source
            .map(|source| {
                let settings = sync::Settings {
                    token: source_token.ok_or(AppError::Config("invalid Master owner token"))?,
                    policy: source,
                    scope: scope.clone(),
                    directory: directory.clone(),
                    retention: policy.retention,
                };
                Syncer::new(settings, None)
            })
            .transpose()?;
        if directory.as_os_str().is_empty() {
            return Err(AppError::Config(
                "registry publication directory is required",
            ));
        }
        Ok(Arc::new(Self {
            sync,
            directory,
            database,
            interval: Duration::from_secs(interval),
            meter: Meter::new(scope.region, "registry_owner"),
            scope,
            wake: Notify::new(),
            published: Notify::new(),
            pending: AtomicU8::new(0),
            status: StatusDocument::new(json!({"status":"pending","last_success":null})),
            tallies: Mutex::default(),
        }))
    }
    pub(crate) fn has_source(&self) -> bool {
        self.sync.is_some()
    }
    pub fn refresh(&self) {
        self.request(REFRESH);
    }
    pub(crate) fn publish_local(&self) {
        self.request(PUBLISH_LOCAL);
    }
    fn request(&self, kind: u8) {
        self.pending.fetch_or(kind, Ordering::Release);
        self.wake.notify_one();
    }
    pub(crate) fn hint(&self, hint: &UpdateHint) -> Result<(), AppError> {
        if !self.has_source() {
            return Err(AppError::NotFound);
        }
        if hint.scope != self.scope || !sirius_core::digest::hash_valid(&hint.content_sha256) {
            return Err(AppError::InvalidRequest);
        }
        self.refresh();
        Ok(())
    }
    /// Wakes the outbound notifier after a successful publication. The notifier
    /// still reads the served backend, so a wake never announces unpublished content.
    pub(crate) async fn publication_notified(&self) {
        self.published.notified().await;
    }
    pub(crate) fn status(&self) -> Value {
        self.status.get()
    }
    pub(crate) fn tallies(&self) -> Tallies {
        *self.tallies.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        reconcile(Stage::new(self).await, shutdown).await;
    }
    /// Installs what the source has now. Null without a source.
    async fn pull(&self) -> Result<Value, Fault> {
        let Some(sync) = &self.sync else {
            return Ok(Value::Null);
        };
        sync.check().await.map_err(|failure| Fault {
            code: "owner_sync_failed",
            cause: failure.cause,
        })
    }
    /// Verifies the installed snapshot and brings it to where it is served from.
    async fn publish(&self) -> Result<db::Receipt, Fault> {
        let scope = self.scope.clone();
        let (result, code) = match &self.database {
            Some(database) => (
                db::publish(database, &self.directory, scope).await,
                "database_publish_failed",
            ),
            None => (
                db::verify_current(&self.directory, scope).await,
                "local_verification_failed",
            ),
        };
        result.map_err(|error| Fault {
            code,
            cause: Cause {
                step: Step::Publish,
                code: database_stage::code(&error),
            },
        })
    }
}

/// Why one half of a pass failed. `code` names the half in the status and the log, `cause` tells more.
struct Fault {
    code: &'static str,
    cause: Cause,
}
impl Fault {
    fn log(&self) {
        tracing::warn!(
            error_code = self.code,
            stage = self.cause.step.name(),
            "Registry owner update failed; published data retained"
        );
    }
}

/// An [`Owner`] at work. A pass has two halves: the synchronization with the source, and the publication
/// of what is installed then. The second one follows whatever became of the first, because a snapshot is
/// installed completely or not at all.
struct Stage {
    owner: Arc<Owner>,
    /// Whether the next pass asks the source. Only a request for a local publication prevents it.
    pull: bool,
    progress: Progress,
    /// That of each half alone.
    sync: Progress,
    publication: Progress,
    /// Where the second half writes to, if the snapshots are not served from their directory.
    database: Option<Sink>,
    installed: Installed,
    last_success: Value,
    /// The hash of the content that was published last.
    published: Value,
}
impl Stage {
    async fn new(owner: Arc<Owner>) -> Self {
        let progress = Progress::of(owner.meter);
        let database = owner.database.as_ref();
        Self {
            pull: true,
            installed: progress
                .resume(owner.directory.clone(), owner.scope.clone())
                .await,
            progress,
            sync: Progress::default(),
            publication: Progress::default(),
            database: database.map(|_| Sink::database(owner.scope.region)),
            last_success: Value::Null,
            published: Value::Null,
            owner,
        }
    }
    fn report(&self, mut document: Value) {
        document["last_success"] = self.last_success.clone();
        let publication = json!({"content_sha256":self.published});
        document["publication"] = self.publication.describe(publication);
        self.owner.status.set(self.progress.describe(document));
    }
    /// Counts both halves of the pass that ends now.
    fn settle(&mut self, pulled: Result<Value, Fault>, published: Result<db::Receipt, Fault>) {
        let now = Utc::now();
        match &pulled {
            // The source was not asked, or there is none.
            Ok(Value::Null) => {}
            Ok(_) => self.sync.settle(now, Outcome::Unchanged),
            Err(fault) => self.sync.settle(now, Outcome::Failure(fault.cause)),
        }
        let new = match &published {
            Ok(receipt) => self.published(now, receipt),
            Err(fault) => {
                let outcome = Outcome::Failure(fault.cause);
                self.publication.settle(now, outcome);
                false
            }
        };
        let document = match (pulled, published) {
            (Ok(pulled), Ok(receipt)) => {
                let new = new || pulled["action"] == "updated";
                self.progress.settle(now, Outcome::success(new));
                let mirrored = self.database.is_some();
                let receipt = json!({
                    "sync": pulled,
                    "database": mirrored.then_some(&receipt),
                    "local": (!mirrored).then_some(&receipt),
                });
                self.last_success = json!({"completed_at":now,"receipt":receipt});
                json!({"status":"ready"})
            }
            (Err(fault), Ok(_)) | (Ok(_), Err(fault)) => self.failed(now, fault),
            // The document names the first one.
            (Err(first), Err(second)) => {
                let document = self.failed(now, first);
                self.progress.also_failed(second.cause);
                second.log();
                document
            }
        };
        let tallies = Tallies {
            sync: self.sync.tally(),
            publication: self.publication.tally(),
        };
        let shared = self.owner.tallies.lock();
        *shared.unwrap_or_else(PoisonError::into_inner) = tallies;
        self.report(document);
    }
    /// Answers whether the content is new to those who read the registry through its database.
    fn published(&mut self, now: DateTime<Utc>, receipt: &db::Receipt) -> bool {
        let new = match &mut self.database {
            Some(database) => database.published(&receipt.content_sha256, receipt.changed),
            None => false,
        };
        self.published = json!(receipt.content_sha256);
        self.publication.settle(now, Outcome::success(new));
        self.owner.published.notify_one();
        new
    }
    fn failed(&mut self, now: DateTime<Utc>, fault: Fault) -> Value {
        fault.log();
        self.progress.settle(now, Outcome::Failure(fault.cause));
        json!({"status":"failed","error_code":fault.code})
    }
}
impl PublicationStage for Stage {
    async fn pass(&mut self) {
        let pull = mem::replace(&mut self.pull, true);
        self.progress.begin();
        self.report(json!({"status":"running"}));
        let pulled = match pull {
            true => self.owner.pull().await,
            false => Ok(Value::Null),
        };
        let published = self.owner.publish().await;
        self.settle(pulled, published);
        self.installed.refresh().await;
    }
    fn pause(&self) -> Duration {
        match self.publication.failures() {
            0 => self.owner.interval,
            failures => doubled(RETRY, failures, LONGEST_RETRY).min(self.owner.interval),
        }
    }
    async fn woken(&mut self) {
        self.owner.wake.notified().await;
        let pending = self.owner.pending.swap(0, Ordering::AcqRel);
        if pending & PUBLISH_LOCAL != 0 {
            // Local publication is independent of source reachability. If both were requested, the
            // following pass reconciles the source.
            if pending & REFRESH != 0 {
                self.owner.refresh();
            }
            self.pull = false;
        }
    }
    fn stopped(&mut self) {
        self.report(json!({"status":"stopped"}));
    }
}
