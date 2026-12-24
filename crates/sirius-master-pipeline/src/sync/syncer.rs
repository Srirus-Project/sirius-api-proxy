//! One pass of the synchronization: pin, compare, load, verify, ask again, install.
use super::{error::Fault, owner::Owner, Error, Settings};
use crate::{
    hub::{self, PublicationHub},
    installation::Installation,
    metrics::{Installed, Meter, Sink},
    status::{Cause, Failure, Outcome, Position, Progress, Step},
};
use chrono::Utc;
use serde::Serialize;
use serde_json::{json, Value};
use sirius_core::{digest::digest, error::AppError, scope::Scope};
use sirius_master::{
    error::MasterError,
    import::prepare_registry,
    published::{manifest, table, table_intact, PublishedManifest},
    retention::Retention,
    snapshot::ImportReceipt,
    store::WriterLock,
    tables::File,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Mutex, time::Instant};

pub struct Syncer {
    owner: Owner,
    scope: Scope,
    output: PathBuf,
    pub(super) hub: Option<Arc<PublicationHub>>,
    /// Held during a pass, so there is never more than one.
    progress: Mutex<Progress>,
    files: Sink,
    timeout: Duration,
    pub(super) interval: Duration,
    retention: Option<Retention>,
}
/// What the owner publishes, and so what is installed after a pass.
#[derive(Clone, Serialize)]
pub struct Details {
    content_sha256: String,
    #[serde(flatten)]
    loaded: Option<Loaded>,
}
/// How a new snapshot came here.
#[derive(Clone, Serialize)]
struct Loaded {
    receipt: ImportReceipt,
    downloaded_files: usize,
    reused_files: usize,
}
/// The tables of a manifest in a directory of their own.
struct Staged {
    directory: tempfile::TempDir,
    downloaded: usize,
    reused: usize,
}
impl Syncer {
    /// `hub` is absent for a registry owner. For that one the synchronization is a part of its own passes,
    /// which it reports itself.
    pub fn new(
        settings: Settings,
        hub: Option<Arc<PublicationHub>>,
    ) -> Result<Arc<Self>, AppError> {
        let Settings {
            policy,
            scope,
            directory: output,
            token,
            retention,
        } = settings;
        policy.validate()?;
        if retention.is_some_and(|r| !r.valid()) {
            return Err(AppError::Config("invalid Master retention"));
        }
        if !scope.region.master_supported()
            || scope.environment.is_empty()
            || scope.environment.len() > 256
            || !scope
                .environment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || output.as_os_str().is_empty()
        {
            return Err(AppError::Config("invalid Master sync scope or output"));
        }
        let progress = match &hub {
            Some(_) => Progress::of(Meter::new(scope.region, hub::Worker::Sync.name())),
            None => Progress::default(),
        };
        Ok(Arc::new(Self {
            owner: Owner::new(&policy, &token, scope.region)?,
            files: Sink::files(scope.region),
            scope,
            output,
            hub,
            progress: Mutex::new(progress),
            timeout: Duration::from_secs(policy.timeout_seconds),
            interval: Duration::from_secs(policy.interval_seconds),
            retention,
        }))
    }
    /// One bounded pass, with the answer of the command `master-sync`.
    pub async fn update_once(&self) -> Result<Value, Error> {
        let result = self.check().await;
        result
            .map(|done| json!(done))
            .map_err(|failure| failure.error)
    }
    pub(super) async fn resume(&self) -> Installed {
        let progress = self.progress.lock().await;
        progress
            .resume(self.output.clone(), self.scope.clone())
            .await
    }
    /// [`Self::update_once`] with the cause of a failure.
    pub async fn check(&self) -> Result<Installation<Details>, Failure<Error>> {
        let deadline = Instant::now() + self.timeout;
        let position = Position::default();
        let failure = |fault: Fault| Failure {
            cause: Cause {
                step: position.step(),
                code: fault.code(),
            },
            error: fault.into(),
        };
        // The pass that holds the lock keeps the status when this one waits in vain.
        let mut progress = tokio::time::timeout_at(deadline, self.progress.lock())
            .await
            .map_err(|_| failure(Error::Timeout.into()))?;
        progress.begin();
        self.report(&progress, json!({"status":"running"}));
        let mut result = tokio::time::timeout_at(deadline, self.update(deadline, &position))
            .await
            .unwrap_or(Err(Error::Timeout.into()))
            .map_err(failure);
        // Retention follows the settled result, outside the sync deadline. A concurrent pass waits
        // for it instead of finding the writer lock busy.
        if let Ok(done) = &mut result {
            done.prune(&self.output, self.retention).await;
        }
        let completed = Utc::now();
        let (document, outcome) = match &result {
            Ok(done) => (
                json!({"status":"ready","completed_at":completed,"result":done}),
                Outcome::success(done.changed()),
            ),
            Err(Failure { error, cause }) => (
                json!({"status":"failed","error":error.to_string()}),
                Outcome::Failure(*cause),
            ),
        };
        progress.settle(completed, outcome);
        self.report(&progress, document);
        if result.as_ref().is_ok_and(Installation::changed) {
            self.files.received();
            if let Some(hub) = &self.hub {
                hub.snapshot_installed();
            }
        }
        result
    }
    fn report(&self, progress: &Progress, mut document: Value) {
        if let Some(hub) = &self.hub {
            document["mode"] = json!("sync");
            hub.record_update(progress.report(document));
        }
    }
    async fn update(
        &self,
        deadline: Instant,
        position: &Position,
    ) -> Result<Installation<Details>, Fault> {
        let writer = WriterLock::acquire(&self.output)?;
        position.enter(Step::Manifest);
        let target = self.owner.manifest(&self.scope).await?;
        let output = self.output.clone();
        let scope = self.scope.clone();
        let target_hash = target.content_sha256.clone();
        let target_resource = target.resource_version.clone();
        let (writer, current, unchanged) = tokio::task::spawn_blocking(move || {
            let current = installed(&output, &scope);
            let unchanged = current.as_ref().is_some_and(|current| {
                // Asset-version provenance is outside content identity, so compare it too:
                // identical tables with newly recorded provenance reinstall from local reuse.
                current.content_sha256 == target_hash
                    && current.resource_version == target_resource
                    && intact(&output, current)
            });
            (writer, current, unchanged)
        })
        .await
        .map_err(|_| Fault::Internal)?;
        if unchanged {
            return Ok(Installation::unchanged(Details {
                content_sha256: target.content_sha256,
                loaded: None,
            }));
        }
        position.enter(Step::Download);
        let Staged {
            directory,
            downloaded,
            reused,
        } = self.stage(&target, current.as_ref()).await?;
        position.enter(Step::Decode);
        let pinned = target.clone();
        // The blocking worker owns staging and writer even if the awaiting future is cancelled.
        // It cannot switch CURRENT: only this caller publishes after the final owner check.
        let (writer, prepared) =
            tokio::task::spawn_blocking(move || (writer, prepare_registry(directory, &pinned)))
                .await
                .map_err(|_| Fault::Internal)?;
        let prepared = prepared?;
        position.enter(Step::Manifest);
        let latest = self.owner.manifest(&self.scope).await?;
        if latest.content_sha256 != target.content_sha256 {
            return Err(Error::Changed.into());
        }
        if Instant::now() >= deadline {
            return Err(Error::Timeout.into());
        }
        position.enter(Step::Publish);
        let receipt = prepared.publish(&self.output)?;
        drop(writer);
        Ok(Installation::updated(Details {
            content_sha256: target.content_sha256,
            loaded: Some(Loaded {
                receipt,
                downloaded_files: downloaded,
                reused_files: reused,
            }),
        }))
    }
    /// Copies the tables that `current` has as well and loads the others.
    async fn stage(
        &self,
        target: &PublishedManifest,
        current: Option<&PublishedManifest>,
    ) -> Result<Staged, Fault> {
        let directory = tempfile::Builder::new()
            .prefix(".master-sync-")
            .tempdir_in(&self.output)
            .map_err(MasterError::Io)?;
        let mut downloaded = 0usize;
        let mut reused = 0usize;
        for file in &target.files {
            let bytes = if let Some(bytes) = self.reuse(current, file).await? {
                reused += 1;
                bytes
            } else {
                downloaded += 1;
                self.owner.table(&target.snapshot, file).await?
            };
            if bytes.len() as u64 != file.size || digest(&bytes) != file.sha256 {
                return Err(Error::Integrity.into());
            }
            tokio::fs::write(directory.path().join(&file.name), bytes)
                .await
                .map_err(MasterError::Io)?;
        }
        Ok(Staged {
            directory,
            downloaded,
            reused,
        })
    }
    /// The content of `file`, if the installed snapshot has it unchanged.
    async fn reuse(
        &self,
        current: Option<&PublishedManifest>,
        file: &File,
    ) -> Result<Option<Vec<u8>>, Fault> {
        let Some(current) = current.filter(|current| current.files.contains(file)) else {
            return Ok(None);
        };
        let output = self.output.clone();
        let snapshot = current.snapshot.clone();
        let region = self.scope.region;
        let file = file.clone();
        tokio::task::spawn_blocking(move || {
            let name = file.name.trim_end_matches(".json");
            let document = table(&output, region, &snapshot, name, &file.sha256);
            document.ok().map(|document| document.bytes)
        })
        .await
        .map_err(|_| Fault::Internal)
    }
}
/// The manifest of the installed snapshot. One that cannot be read counts as none.
fn installed(output: &Path, scope: &Scope) -> Option<PublishedManifest> {
    let document = manifest(output, None, scope.clone()).ok()?;
    serde_json::from_slice(&document.bytes).ok()
}
/// Whether every table of the installed snapshot is still what its manifest says.
fn intact(output: &Path, current: &PublishedManifest) -> bool {
    current.files.iter().all(|file| {
        table_intact(
            output,
            current.scope.region,
            &current.snapshot,
            file.name.trim_end_matches(".json"),
            &file.sha256,
        )
    })
}
