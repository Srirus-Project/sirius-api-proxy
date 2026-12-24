//! Formal-client manifest download flow. No ZIP candidates or automatic registration.
use crate::{
    client::GameClient,
    config::{Config, USER_AGENT},
    master::{self, Manifest, MasterDecoder, MasterError},
};
use chrono::Utc;
use serde_json::{json, Value};
use sirius_core::secret::secret;
pub use sirius_net::download::Network;
use sirius_net::{authorization::CdnAuthorization, download::DownloadError};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Mutex;

// Deliberately not Debug or Serialize: this holds a CDN password.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MasterTarget {
    pub version: String,
    /// Asset version from the same VERSION response as `version`, when the game reported one.
    pub resource_version: Option<String>,
    pub root: String,
    /// `None` only for an explicitly anonymous (Global) Master CDN: no Authorization header.
    pub password: Option<String>,
}
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("Master updater configuration is invalid")]
    Config,
    #[error("Master version or approved CDN credential is unavailable")]
    Target,
    #[error("Master CDN request failed")]
    Download,
    #[error("Master CDN returned HTTP {0}")]
    Http(u16),
    #[error("Master update exceeded its deadline")]
    Timeout,
    #[error("Master version or CDN changed during update")]
    Changed,
    #[error("Master validation or storage failed")]
    Master,
}
impl From<MasterError> for UpdateError {
    fn from(_: MasterError) -> Self {
        Self::Master
    }
}
impl From<DownloadError> for UpdateError {
    fn from(error: DownloadError) -> Self {
        match error {
            DownloadError::Policy => Self::Config,
            DownloadError::Interrupted => Self::Download,
            DownloadError::Http(status) => Self::Http(status),
            DownloadError::TooLarge => Self::Master,
        }
    }
}

pub struct MasterUpdater {
    game: Arc<GameClient>,
    http: reqwest::Client,
    /// `None` for anonymous CDN access (`cdn_authorization: none`).
    username: Option<String>,
    decoder: Arc<MasterDecoder>,
    output: PathBuf,
    region: crate::region::Region,
    interval: Duration,
    lock: Mutex<()>,
    deadline: Duration,
    network: Network,
    retention: Option<crate::master_registry::Retention>,
}
impl MasterUpdater {
    #[cfg(test)]
    pub(crate) fn test_timing(updater: &mut Arc<Self>, deadline: Duration, interval: Duration) {
        let updater = Arc::get_mut(updater).unwrap();
        updater.deadline = deadline;
        updater.interval = interval;
    }
    pub fn new(config: &Config, game: Arc<GameClient>) -> Result<Arc<Self>, UpdateError> {
        let update = config.master_update.as_ref().ok_or(UpdateError::Config)?;
        let output = config.master_directory.clone().ok_or(UpdateError::Config)?;
        let username = match update.cdn_authorization {
            CdnAuthorization::Basic => {
                let name = update.username_env.as_ref().ok_or(UpdateError::Config)?;
                let username = secret(name).map_err(|_| UpdateError::Config)?;
                if username.contains(':') {
                    return Err(UpdateError::Config);
                }
                Some(username)
            }
            CdnAuthorization::None => {
                if update.username_env.is_some()
                    || !config.region.master_supported()
                    || !config.region.family().allows_anonymous_cdn()
                {
                    return Err(UpdateError::Config);
                }
                None
            }
        };
        let key =
            master::key_from_hex(&secret(&update.key_hex_env).map_err(|_| UpdateError::Config)?)?;
        let iv =
            master::key_from_hex(&secret(&update.iv_hex_env).map_err(|_| UpdateError::Config)?)?;
        let http = update.network.client(USER_AGENT)?;
        Ok(Arc::new(Self {
            game,
            http,
            username,
            decoder: Arc::new(MasterDecoder::new(&key, iv)),
            output,
            region: config.region,
            interval: Duration::from_secs(update.interval_seconds),
            lock: Mutex::new(()),
            deadline: Duration::from_secs(update.network.update_timeout_seconds),
            network: update.network.clone(),
            retention: config.master_retention,
        }))
    }
    async fn download(
        &self,
        target: &MasterTarget,
        name: &str,
        limit: u64,
    ) -> Result<Vec<u8>, UpdateError> {
        let url = format!("{}/master/{}/{}", target.root, target.version, name);
        let basic = match (&self.username, &target.password) {
            (Some(username), Some(password)) => Some((username.as_str(), password.as_str())),
            (None, None) => None,
            // Never mix an authenticated target with an anonymous updater or vice versa.
            _ => return Err(UpdateError::Target),
        };
        let network = &self.network;
        Ok(network.download(&self.http, &url, basic, limit).await?)
    }
    /// One bounded pass. Errors never echo URLs, credentials or upstream response bodies.
    pub async fn update_once(&self) -> Result<Value, UpdateError> {
        let deadline = tokio::time::Instant::now() + self.deadline;
        let _lock = tokio::time::timeout_at(deadline, self.lock.lock())
            .await
            .map_err(|_| UpdateError::Timeout)?;
        let started = Utc::now();
        self.game
            .record_master_update(json!({"status":"running","started_at":started}))
            .await;
        let mut result = tokio::time::timeout_at(deadline, self.update())
            .await
            .unwrap_or(Err(UpdateError::Timeout));
        // Retention follows the settled result, outside the update deadline: it can never
        // turn an installed update into a reported timeout, and it never changes the result.
        if let Ok(value) = &mut result {
            if let Some(pruned) = crate::master_registry::retain(&self.output, self.retention).await
            {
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
        self.game.record_master_update(status).await;
        result
    }
    async fn update(&self) -> Result<Value, UpdateError> {
        let _writer = master::WriterLock::acquire(&self.output)?;
        let target = self
            .game
            .refresh_master_target()
            .await
            .map_err(|_| UpdateError::Target)?;
        // Installed JSON is independently usable during maintenance/download failures.
        let output = self.output.clone();
        let version = target.version.clone();
        let resource_version = target.resource_version.clone();
        let region = self.region;
        let current = tokio::task::spawn_blocking(move || -> Option<Value> {
            let current = master::read_current_in(&output, None, region).ok()?;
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
                if !master::current_table_intact(&output, table.as_str()?, region, &version) {
                    return None;
                }
            }
            Some(status)
        })
        .await
        .map_err(|_| UpdateError::Master)?;
        if let Some(current) = current {
            return Ok(json!({"action":"unchanged","current":current}));
        }
        let bytes = self
            .download(&target, "MasterManifest.json", master::MAX_MANIFEST)
            .await?;
        let manifest = Manifest::parse(&bytes)?;
        if manifest.version != target.version {
            return Err(UpdateError::Changed);
        }
        tokio::fs::create_dir_all(&self.output)
            .await
            .map_err(|_| UpdateError::Master)?;
        let encrypted = tempfile::Builder::new()
            .prefix(".master-download-")
            .tempdir_in(&self.output)
            .map_err(|_| UpdateError::Master)?;
        tokio::fs::write(encrypted.path().join("MasterManifest.json"), bytes)
            .await
            .map_err(|_| UpdateError::Master)?;
        for entry in &manifest.files {
            let bytes = self.download(&target, &entry.name, entry.size).await?;
            tokio::fs::write(encrypted.path().join(&entry.name), bytes)
                .await
                .map_err(|_| UpdateError::Master)?;
        }
        let decoder = self.decoder.clone();
        let output = self.output.clone();
        let resource_version = target.resource_version.clone();
        let region = self.region;
        let prepared = tokio::task::spawn_blocking(move || {
            // Keep encrypted tempdir owned by this task even if the caller times out.
            master::prepare_directory(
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
        let latest = self
            .game
            .refresh_master_target()
            .await
            .map_err(|_| UpdateError::Target)?;
        if latest != target {
            return Err(UpdateError::Changed);
        }
        // No await between the final comparison and publication: cancellation cannot
        // abandon a publish task that later switches CURRENT behind the caller's back.
        let receipt = prepared.publish(&self.output)?;
        Ok(json!({"action":"updated","receipt":receipt}))
    }
    pub async fn run(self: Arc<Self>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                result = self.update_once() => {
                    match result {
                        Ok(_) => tracing::info!("Master update check completed"),
                        Err(error) => tracing::warn!(error_code=%error,"Master update failed; keeping installed snapshot"),
                    }
                }
            }
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep(self.interval) => {},
            }
        }
    }
}
