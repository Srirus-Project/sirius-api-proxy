//! One pass of the update: ask, compare, load, verify, ask again, install.
use super::{backoff::Backoff, download::Cdn, Settings, UpdateError};
use crate::{
    hub::{self, PublicationHub},
    installation::Installation,
    metrics::{Installed, Meter, Sink},
    status::{Cause, Failure, Outcome, Position, Progress, Step},
    target::{MasterTarget, MasterTargetSource},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use sirius_core::region::Region;
use sirius_master::{
    decoder::MasterDecoder,
    import::prepare_directory,
    retention::Retention,
    snapshot::ImportReceipt,
    store::{current_table_intact, read_current_in, PreparedImport, WriterLock},
};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

/// The snapshot that is installed after a pass.
#[derive(Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Details {
    /// It is new.
    Receipt(ImportReceipt),
    /// It was there already, and this is what its status says.
    Current(Value),
}

pub struct MasterUpdater {
    source: Box<dyn MasterTargetSource>,
    hub: Arc<PublicationHub>,
    cdn: Cdn,
    decoder: Arc<MasterDecoder>,
    output: PathBuf,
    region: Region,
    pub(super) interval: Duration,
    /// Held during a pass, so there is never more than one.
    progress: Mutex<Progress>,
    files: Sink,
    deadline: Duration,
    retention: Option<Retention>,
}
impl MasterUpdater {
    pub fn new(
        settings: Settings,
        source: Box<dyn MasterTargetSource>,
        hub: Arc<PublicationHub>,
    ) -> Result<Arc<Self>, UpdateError> {
        let Settings {
            region,
            directory,
            policy,
            secrets,
            cdn_root,
            cdn_credential,
            retention,
            user_agent,
        } = settings;
        policy
            .validate(region, Some(&directory), cdn_credential)
            .map_err(|_| UpdateError::Config)?;
        Ok(Arc::new(Self {
            source,
            hub,
            cdn: Cdn::new(&policy, secrets.username, cdn_root, user_agent)?,
            decoder: Arc::new(MasterDecoder::new(&secrets.key, secrets.iv)),
            output: directory,
            region,
            interval: Duration::from_secs(policy.interval_seconds),
            progress: Mutex::new(Progress::of(Meter::new(region, hub::Worker::Update.name()))),
            files: Sink::files(region),
            deadline: Duration::from_secs(policy.network.update_timeout_seconds),
            retention,
        }))
    }
    /// Shorter times than a configuration allows. Nobody else may hold the updater yet.
    #[cfg(any(test, feature = "test-support"))]
    pub fn test_timing(updater: &mut Arc<Self>, deadline: Duration, interval: Duration) {
        let updater = Arc::get_mut(updater).unwrap();
        updater.deadline = deadline;
        updater.interval = interval;
    }
    /// One bounded pass, with the answer of the command `master-update`. Errors never echo URLs, credentials or upstream response bodies.
    pub async fn update_once(&self) -> Result<Value, UpdateError> {
        // One pass has nothing to wait for.
        let mut backoff = Backoff::new(self.interval);
        let result = self.check(&mut backoff, Instant::now()).await;
        result
            .map(|done| json!(done))
            .map_err(|failure| failure.error)
    }
    pub(super) async fn resume(&self) -> Installed {
        let progress = self.progress.lock().await;
        let scope = self.hub.scope().clone();
        progress.resume(self.output.clone(), scope).await
    }
    /// When the maintenance began that the passes have found and that has not ended since.
    pub(super) async fn maintenance_since(&self) -> Option<DateTime<Utc>> {
        self.progress.lock().await.maintenance_since()
    }
    /// [`Self::update_once`] in a row of passes, with the cause of a failure. `now` is the clock of
    /// `backoff`.
    pub(crate) async fn check(
        &self,
        backoff: &mut Backoff,
        now: Instant,
    ) -> Result<Installation<Details>, Failure<UpdateError>> {
        let deadline = tokio::time::Instant::now() + self.deadline;
        let position = Position::default();
        let failure = |error: UpdateError| {
            let (step, code) = (position.step(), error.code());
            Failure {
                error,
                cause: Cause { step, code },
            }
        };
        // The pass that holds the lock keeps the status when this one waits in vain.
        let mut progress = tokio::time::timeout_at(deadline, self.progress.lock())
            .await
            .map_err(|_| failure(UpdateError::Timeout))?;
        progress.begin();
        let started = Utc::now();
        let running = json!({"status":"running","started_at":started});
        self.hub.record_update(progress.report(running));
        let update = self.update(&mut progress, &position, backoff, now);
        let mut result = tokio::time::timeout_at(deadline, update)
            .await
            .unwrap_or(Err(UpdateError::Timeout))
            .map_err(failure);
        // Retention follows the settled result, outside the update deadline: it can never
        // turn an installed update into a reported timeout, and it never changes the result.
        if let Ok(done) = &mut result {
            done.prune(&self.output, self.retention).await;
        }
        let completed = Utc::now();
        let mut document = json!({"started_at":started,"completed_at":completed});
        let (status, outcome) = match &result {
            Ok(done) => {
                document["result"] = json!(done);
                ("ready", Outcome::success(done.changed()))
            }
            Err(Failure { error, cause }) => {
                document["error"] = json!(error.to_string());
                match error {
                    UpdateError::Maintenance => ("maintenance", Outcome::Maintenance),
                    UpdateError::Held => ("failed", Outcome::Held),
                    _ => ("failed", Outcome::Failure(*cause)),
                }
            }
        };
        document["status"] = json!(status);
        if let Some(wait) = backoff.wait(now) {
            document["retry_at"] = json!(started + wait);
        }
        progress.settle(completed, outcome);
        self.hub.record_update(progress.report(document));
        if result.as_ref().is_ok_and(Installation::changed) {
            self.files.received();
            self.hub.snapshot_installed();
        }
        result
    }
    async fn update(
        &self,
        progress: &mut Progress,
        position: &Position,
        backoff: &mut Backoff,
        now: Instant,
    ) -> Result<Installation<Details>, UpdateError> {
        let _writer = WriterLock::acquire(&self.output)?;
        position.enter(Step::Version);
        let announced = self.source.current().await?;
        progress.maintenance_ended();
        let target = self.approved(announced)?;
        // Installed JSON is independently usable during maintenance/download failures.
        if let Some(current) = self.installed(&target).await? {
            backoff.forget();
            return Ok(Installation::unchanged(Details::Current(current)));
        }
        if backoff.holds(&target, now) {
            return Err(UpdateError::Held);
        }
        let result = self.install(&target, position).await;
        match &result {
            Ok(_) => backoff.forget(),
            Err(error) if error.blames_version() => backoff.failed(target, now),
            Err(_) => {}
        }
        Ok(Installation::updated(Details::Receipt(result?)))
    }
    async fn install(
        &self,
        target: &MasterTarget,
        position: &Position,
    ) -> Result<ImportReceipt, UpdateError> {
        let encrypted = self.cdn.fetch(target, &self.output, position).await?;
        position.enter(Step::Decode);
        let prepared = self.prepare(encrypted, target).await?;
        position.enter(Step::Version);
        if self.approved(self.source.current().await?)? != *target {
            return Err(UpdateError::Changed);
        }
        position.enter(Step::Publish);
        // No await between the final comparison and publication: cancellation cannot
        // abandon a publish task that later switches CURRENT behind the caller's back.
        Ok(prepared.publish(&self.output)?)
    }
    /// What the game has announced, if this updater may read it from the CDN.
    fn approved(&self, announced: MasterTarget) -> Result<MasterTarget, UpdateError> {
        if self.cdn.approves(&announced) {
            Ok(announced)
        } else {
            Err(UpdateError::Target)
        }
    }
    /// The status of the installed snapshot, if it is `target` and complete.
    async fn installed(&self, target: &MasterTarget) -> Result<Option<Value>, UpdateError> {
        let output = self.output.clone();
        let version = target.version.clone();
        let resource_version = target.resource_version.clone();
        let region = self.region;
        tokio::task::spawn_blocking(move || -> Option<Value> {
            let current = read_current_in(&output, None, region).ok()?;
            if current.version != version {
                return None;
            }
            let status: Value = serde_json::from_slice(&current.bytes).ok()?;
            // A snapshot installed without asset-version provenance is reinstalled once the
            // game reports one with the same master version. A recorded value is kept: it is
            // the provenance of this Master installation, not a live asset-version mirror.
            if resource_version.is_some() && status.get("resource_version").is_none() {
                return None;
            }
            // A missing/truncated table triggers a full repair instead of an unchanged result.
            // Indexed tables are checked by length and SHA-256; legacy ones are parsed again.
            for table in status["tables"].as_array()? {
                if !current_table_intact(&output, table.as_str()?, region, &version) {
                    return None;
                }
            }
            Some(status)
        })
        .await
        .map_err(|_| UpdateError::Internal)
    }
    /// Decodes and verifies the loaded files. Nothing is installed yet.
    async fn prepare(
        &self,
        encrypted: tempfile::TempDir,
        target: &MasterTarget,
    ) -> Result<PreparedImport, UpdateError> {
        let decoder = self.decoder.clone();
        let output = self.output.clone();
        let resource_version = target.resource_version.clone();
        let region = self.region;
        let prepared = tokio::task::spawn_blocking(move || {
            // Keep encrypted tempdir owned by this task even if the caller times out.
            prepare_directory(
                encrypted.path(),
                &output,
                &decoder,
                "remote",
                resource_version,
                region,
            )
        })
        .await
        .map_err(|_| UpdateError::Internal)??;
        Ok(prepared)
    }
}
