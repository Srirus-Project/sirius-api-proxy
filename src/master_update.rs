//! Formal-client manifest download flow. No ZIP candidates or automatic registration.
use crate::{
    error::AppError,
    master::{self, Manifest, MasterDecoder, MasterError},
    master_registry::{self, Retention},
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use sirius_core::{region::Region, secret::secret};
use sirius_master_pipeline::{
    hub::PublicationHub,
    target::{MasterTarget, MasterTargetSource, TargetError},
};
pub use sirius_net::download::Network;
use sirius_net::{authorization::CdnAuthorization, download::DownloadError};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("Master updater configuration is invalid")]
    Config,
    #[error("Master version or approved CDN credential is unavailable")]
    Target,
    /// The text, which the status document shows, is that of `Target`.
    #[error("Master version or approved CDN credential is unavailable")]
    Maintenance,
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
impl From<TargetError> for UpdateError {
    fn from(error: TargetError) -> Self {
        match error {
            TargetError::Maintenance => Self::Maintenance,
            TargetError::Unavailable => Self::Target,
        }
    }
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

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MasterUpdateConfig {
    #[serde(
        default = "Network::master",
        deserialize_with = "Network::deserialize_master"
    )]
    pub network: Network,
    /// `basic` (default) sends HTTP Basic with `username_env` and the credential referenced for
    /// the effective CDN root. `none` sends no Authorization header; it is accepted only for
    /// HK/EN/KR and only when `cdn_credential_env` has no reference for `default_cdn_root`.
    #[serde(default)]
    pub cdn_authorization: CdnAuthorization,
    /// Required for `basic`; must be absent for `none`.
    #[serde(default)]
    pub username_env: Option<String>,
    pub key_hex_env: String,
    pub iv_hex_env: String,
    pub interval_seconds: u64,
}
impl MasterUpdateConfig {
    /// `directory` is where the region installs its snapshots, `credential` says whether its
    /// default CDN root has one.
    pub fn validate(
        &self,
        region: Region,
        directory: Option<&Path>,
        credential: bool,
    ) -> Result<(), AppError> {
        self.network
            .validate()
            .map_err(|_| AppError::Config("invalid Master network configuration"))?;
        if directory.is_none_or(|p| p.as_os_str().is_empty())
            || !(60..=86400).contains(&self.interval_seconds)
            || [&self.key_hex_env, &self.iv_hex_env]
                .iter()
                .any(|s| s.is_empty())
        {
            return Err(AppError::Config("Master updater requires a directory, secret references and a 60..86400 second interval"));
        }
        match self.cdn_authorization {
            CdnAuthorization::Basic => {
                if self.username_env.as_ref().is_none_or(|s| s.is_empty()) || !credential {
                    return Err(AppError::Config(
                        "Master CDN Basic authorization requires a username and a credential reference for the default CDN",
                    ));
                }
            }
            CdnAuthorization::None => {
                // JP Master requires its credential; anonymous access is verified only for
                // Global. A configured credential for the same root would be ambiguous.
                if !region.family().allows_anonymous_cdn()
                    || self.username_env.is_some()
                    || credential
                {
                    return Err(AppError::Config(
                        "anonymous Master CDN access is only for HK/EN/KR without a credential for the default CDN",
                    ));
                }
            }
        }
        Ok(())
    }
    /// Reads the CDN user, if there is one, and the key and the IV of the Master files.
    pub(crate) fn secrets(&self) -> Result<Secrets, UpdateError> {
        let read = |name: &String| secret(name).map_err(|_| UpdateError::Config);
        let username = match self.cdn_authorization {
            CdnAuthorization::Basic => {
                let name = self.username_env.as_ref().ok_or(UpdateError::Config)?;
                Some(read(name)?)
            }
            CdnAuthorization::None => None,
        };
        Ok(Secrets {
            username,
            key: master::key_from_hex(&read(&self.key_hex_env)?)?,
            iv: master::key_from_hex(&read(&self.iv_hex_env)?)?,
        })
    }
}

/// Deliberately not Debug or Serialize.
pub struct Secrets {
    /// Only with `cdn_authorization: basic`. The password comes with every announcement.
    pub username: Option<String>,
    pub key: [u8; 32],
    pub iv: [u8; 32],
}
/// What a [`MasterUpdater`] is built from.
pub struct Settings {
    pub region: Region,
    /// Where the snapshots are installed.
    pub directory: PathBuf,
    pub policy: MasterUpdateConfig,
    pub secrets: Secrets,
    /// The configured root. An anonymous updater reads no other one.
    pub cdn_root: String,
    /// Whether the region has a credential for `cdn_root`.
    pub cdn_credential: bool,
    pub retention: Option<Retention>,
    pub user_agent: &'static str,
}

/// `master_update.cdn_authorization` of the region.
enum Access {
    Basic {
        username: String,
    },
    /// Only for the configured root and only without a credential for it. Another root that the
    /// game announces is never followed.
    Anonymous {
        root: String,
    },
}
pub struct MasterUpdater {
    source: Box<dyn MasterTargetSource>,
    hub: Arc<PublicationHub>,
    http: reqwest::Client,
    access: Access,
    decoder: Arc<MasterDecoder>,
    output: PathBuf,
    region: Region,
    interval: Duration,
    lock: Mutex<()>,
    deadline: Duration,
    network: Network,
    retention: Option<Retention>,
}
impl MasterUpdater {
    #[cfg(test)]
    pub(crate) fn test_timing(updater: &mut Arc<Self>, deadline: Duration, interval: Duration) {
        let updater = Arc::get_mut(updater).unwrap();
        updater.deadline = deadline;
        updater.interval = interval;
    }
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
        let access = match policy.cdn_authorization {
            CdnAuthorization::Basic => {
                let username = secrets.username.ok_or(UpdateError::Config)?;
                if username.contains(':') {
                    return Err(UpdateError::Config);
                }
                Access::Basic { username }
            }
            CdnAuthorization::None => Access::Anonymous { root: cdn_root },
        };
        let http = policy.network.client(user_agent)?;
        Ok(Arc::new(Self {
            source,
            hub,
            http,
            access,
            decoder: Arc::new(MasterDecoder::new(&secrets.key, secrets.iv)),
            output: directory,
            region,
            interval: Duration::from_secs(policy.interval_seconds),
            lock: Mutex::new(()),
            deadline: Duration::from_secs(policy.network.update_timeout_seconds),
            network: policy.network,
            retention,
        }))
    }
    /// What the game announces now, if this updater may read it from the CDN.
    async fn target(&self) -> Result<MasterTarget, UpdateError> {
        let target = self.source.current().await?;
        let approved = match &self.access {
            Access::Basic { .. } => target.password.is_some(),
            Access::Anonymous { root } => target.root == *root && target.password.is_none(),
        };
        if approved {
            Ok(target)
        } else {
            Err(UpdateError::Target)
        }
    }
    async fn download(
        &self,
        target: &MasterTarget,
        name: &str,
        limit: u64,
    ) -> Result<Vec<u8>, UpdateError> {
        let url = format!("{}/master/{}/{}", target.root, target.version, name);
        let basic = match (&self.access, &target.password) {
            (Access::Basic { username }, Some(password)) => {
                Some((username.as_str(), password.as_str()))
            }
            (Access::Anonymous { .. }, None) => None,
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
        self.hub
            .record_update(json!({"status":"running","started_at":started}));
        let mut result = tokio::time::timeout_at(deadline, self.update())
            .await
            .unwrap_or(Err(UpdateError::Timeout));
        // Retention follows the settled result, outside the update deadline: it can never
        // turn an installed update into a reported timeout, and it never changes the result.
        if let Ok(value) = &mut result {
            if let Some(pruned) = master_registry::retain(&self.output, self.retention).await {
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
        let _writer = master::WriterLock::acquire(&self.output)?;
        let target = self.target().await?;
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
        if self.target().await? != target {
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
