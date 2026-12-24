//! What an updater reads from the CDN of its region, and with which authorization.
use super::{MasterUpdateConfig, UpdateError};
use crate::{
    status::{Position, Step},
    target::MasterTarget,
};
use sirius_master::{error::MasterError, limits::MAX_MANIFEST, manifest::Manifest};
use sirius_net::{authorization::CdnAuthorization, download::Network};
use std::path::Path;

const MANIFEST: &str = "MasterManifest.json";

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

pub(super) struct Cdn {
    http: reqwest::Client,
    network: Network,
    access: Access,
}
impl Cdn {
    /// `username` belongs to HTTP Basic, `root` is the configured one.
    pub(super) fn new(
        policy: &MasterUpdateConfig,
        username: Option<String>,
        root: String,
        user_agent: &str,
    ) -> Result<Self, UpdateError> {
        let access = match policy.cdn_authorization {
            CdnAuthorization::Basic => {
                let username = username.ok_or(UpdateError::Config)?;
                if username.contains(':') {
                    return Err(UpdateError::Config);
                }
                Access::Basic { username }
            }
            CdnAuthorization::None => Access::Anonymous { root },
        };
        Ok(Self {
            http: policy.network.client(user_agent)?,
            network: policy.network.clone(),
            access,
        })
    }
    /// Whether this updater may read what the game announced.
    pub(super) fn approves(&self, target: &MasterTarget) -> bool {
        match &self.access {
            Access::Basic { .. } => target.password.is_some(),
            Access::Anonymous { root } => target.root == *root && target.password.is_none(),
        }
    }
    /// Loads the encrypted files of `target` into a new directory in `output`. It is removed with
    /// the returned value.
    pub(super) async fn fetch(
        &self,
        target: &MasterTarget,
        output: &Path,
        position: &Position,
    ) -> Result<tempfile::TempDir, UpdateError> {
        position.enter(Step::Manifest);
        let bytes = self.file(target, MANIFEST, MAX_MANIFEST).await?;
        let manifest = Manifest::parse(&bytes)?;
        if manifest.version != target.version {
            return Err(UpdateError::Changed);
        }
        position.enter(Step::Download);
        tokio::fs::create_dir_all(output)
            .await
            .map_err(MasterError::Io)?;
        let encrypted = tempfile::Builder::new()
            .prefix(".master-download-")
            .tempdir_in(output)
            .map_err(MasterError::Io)?;
        tokio::fs::write(encrypted.path().join(MANIFEST), bytes)
            .await
            .map_err(MasterError::Io)?;
        for entry in &manifest.files {
            let bytes = self.file(target, &entry.name, entry.size).await?;
            tokio::fs::write(encrypted.path().join(&entry.name), bytes)
                .await
                .map_err(MasterError::Io)?;
        }
        Ok(encrypted)
    }
    async fn file(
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
        Ok(self
            .network
            .download(&self.http, &url, basic, limit)
            .await?)
    }
}
