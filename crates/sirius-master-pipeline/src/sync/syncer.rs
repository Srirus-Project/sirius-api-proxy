//! One pass of the synchronization: pin, compare, load, verify, ask again, install.
use super::{owner::Owner, Error, Settings};
use crate::hub::PublicationHub;
use serde_json::{json, Value};
use sirius_core::{digest::digest, error::AppError, scope::Scope};
use sirius_master::{
    import::prepare_registry,
    published::{manifest, table, table_intact, PublishedManifest},
    retention::{retain, Retention},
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
    gate: Mutex<()>,
    timeout: Duration,
    pub(super) interval: Duration,
    retention: Option<Retention>,
}
/// The tables of a manifest in a directory of their own.
struct Staged {
    directory: tempfile::TempDir,
    downloaded: usize,
    reused: usize,
}
impl Syncer {
    /// `hub` is absent for a registry owner, which reports its synchronization itself.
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
        Ok(Arc::new(Self {
            owner: Owner::new(&policy, &token, scope.region)?,
            scope,
            output,
            hub,
            gate: Mutex::new(()),
            timeout: Duration::from_secs(policy.timeout_seconds),
            interval: Duration::from_secs(policy.interval_seconds),
            retention,
        }))
    }
    pub async fn update_once(&self) -> Result<Value, Error> {
        let deadline = Instant::now() + self.timeout;
        let mut result = tokio::time::timeout_at(deadline, async {
            let _gate = self.gate.lock().await;
            if let Some(hub) = &self.hub {
                hub.record_update(json!({"mode":"sync","status":"running"}));
            }
            self.update(deadline).await
        })
        .await
        .unwrap_or(Err(Error::Timeout));
        // Retention follows the settled result, outside the sync deadline, under the gate
        // so a concurrent pass waits instead of finding the writer lock busy.
        if let Ok(value) = &mut result {
            let _gate = self.gate.lock().await;
            if let Some(pruned) = retain(&self.output, self.retention).await {
                value["pruned_snapshots"] = json!(pruned);
            }
        }
        if let Some(hub) = &self.hub {
            hub.record_update(match &result {
                Ok(value) => {
                    json!({"mode":"sync","status":"ready","completed_at":chrono::Utc::now(),"result":value})
                }
                Err(error) => json!({"mode":"sync","status":"failed","error":error.to_string()}),
            });
        }
        result
    }
    async fn update(&self, deadline: Instant) -> Result<Value, Error> {
        let writer = WriterLock::acquire(&self.output)?;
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
        .map_err(|_| Error::Storage)?;
        if unchanged {
            return Ok(json!({"action":"unchanged","content_sha256":target.content_sha256}));
        }
        let Staged {
            directory,
            downloaded,
            reused,
        } = self.stage(&target, current.as_ref()).await?;
        let pinned = target.clone();
        // The blocking worker owns staging and writer even if the awaiting future is cancelled.
        // It cannot switch CURRENT: only this caller publishes after the final owner check.
        let (writer, prepared) =
            tokio::task::spawn_blocking(move || (writer, prepare_registry(directory, &pinned)))
                .await
                .map_err(|_| Error::Storage)?;
        let prepared = prepared?;
        let latest = self.owner.manifest(&self.scope).await?;
        if latest.content_sha256 != target.content_sha256 {
            return Err(Error::Changed);
        }
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        let receipt = prepared.publish(&self.output)?;
        drop(writer);
        Ok(
            json!({"action":"updated","receipt":receipt,"content_sha256":target.content_sha256,"downloaded_files":downloaded,"reused_files":reused}),
        )
    }
    /// Copies the tables that `current` has as well and loads the others.
    async fn stage(
        &self,
        target: &PublishedManifest,
        current: Option<&PublishedManifest>,
    ) -> Result<Staged, Error> {
        let directory = tempfile::Builder::new()
            .prefix(".master-sync-")
            .tempdir_in(&self.output)
            .map_err(|_| Error::Storage)?;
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
                return Err(Error::Integrity);
            }
            tokio::fs::write(directory.path().join(&file.name), bytes)
                .await
                .map_err(|_| Error::Storage)?;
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
    ) -> Result<Option<Vec<u8>>, Error> {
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
        .map_err(|_| Error::Storage)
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
