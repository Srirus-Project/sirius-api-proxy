//! One pass of the update: ask, compare, load, verify, ask again, install.
use super::{download::Cdn, Settings, UpdateError};
use crate::{
    hub::PublicationHub,
    target::{MasterTarget, MasterTargetSource},
};
use chrono::Utc;
use serde_json::{json, Value};
use sirius_core::region::Region;
use sirius_master::{
    decoder::MasterDecoder,
    import::prepare_directory,
    retention::{retain, Retention},
    store::{current_table_intact, read_current_in, PreparedImport, WriterLock},
};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Mutex;

pub struct MasterUpdater {
    source: Box<dyn MasterTargetSource>,
    hub: Arc<PublicationHub>,
    cdn: Cdn,
    decoder: Arc<MasterDecoder>,
    output: PathBuf,
    region: Region,
    pub(super) interval: Duration,
    lock: Mutex<()>,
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
            lock: Mutex::new(()),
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
    /// One bounded pass. Errors never echo URLs, credentials or upstream response bodies.
    pub async fn update_once(&self) -> Result<Value, UpdateError> {
        let deadline = tokio::time::Instant::now() + self.deadline;
        let _lock = tokio::time::timeout_at(deadline, self.lock.lock())
            .await
            .map_err(|_| UpdateError::Timeout)?;
        let started = Utc::now();
        self.hub
            .record_update(json!({"status":"running","started_at":started}));
        let mut result = tokio::time::timeout_at(deadline, self.update())
            .await
            .unwrap_or(Err(UpdateError::Timeout));
        // Retention follows the settled result, outside the update deadline: it can never
        // turn an installed update into a reported timeout, and it never changes the result.
        if let Ok(value) = &mut result {
            if let Some(pruned) = retain(&self.output, self.retention).await {
                value["pruned_snapshots"] = json!(pruned);
            }
        }
        let status = match &result {
            Ok(value) => {
                json!({"status":"ready","started_at":started,"completed_at":Utc::now(),"result":value})
            }
            Err(error) => {
                json!({"status":"failed","started_at":started,"completed_at":Utc::now(),"error":error.to_string()})
            }
        };
        self.hub.record_update(status);
        result
    }
    async fn update(&self) -> Result<Value, UpdateError> {
        let _writer = WriterLock::acquire(&self.output)?;
        let target = self.target().await?;
        // Installed JSON is independently usable during maintenance/download failures.
        if let Some(current) = self.installed(&target).await? {
            return Ok(json!({"action":"unchanged","current":current}));
        }
        let encrypted = self.cdn.fetch(&target, &self.output).await?;
        let prepared = self.prepare(encrypted, &target).await?;
        if self.target().await? != target {
            return Err(UpdateError::Changed);
        }
        // No await between the final comparison and publication: cancellation cannot
        // abandon a publish task that later switches CURRENT behind the caller's back.
        let receipt = prepared.publish(&self.output)?;
        Ok(json!({"action":"updated","receipt":receipt}))
    }
    /// What the game announces now, if this updater may read it from the CDN.
    async fn target(&self) -> Result<MasterTarget, UpdateError> {
        let target = self.source.current().await?;
        if self.cdn.approves(&target) {
            Ok(target)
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
        .map_err(|_| UpdateError::Master)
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
        .map_err(|_| UpdateError::Master)??;
        Ok(prepared)
    }
}
