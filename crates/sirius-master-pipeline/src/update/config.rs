//! The section `master_update` and what an updater is built from.
use super::UpdateError;
use serde::Deserialize;
use sirius_core::{error::AppError, region::Region, secret::secret};
use sirius_master::{decoder::key_from_hex, retention::Retention};
use sirius_net::{authorization::CdnAuthorization, download::Network};
use std::path::{Path, PathBuf};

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
    pub fn secrets(&self) -> Result<Secrets, UpdateError> {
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
            key: key_from_hex(&read(&self.key_hex_env)?)?,
            iv: key_from_hex(&read(&self.iv_hex_env)?)?,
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
/// What a [`MasterUpdater`](super::MasterUpdater) is built from.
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
