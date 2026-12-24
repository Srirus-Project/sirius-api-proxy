//! The section `master_update` and what an updater is built from.
use crate::section::needs_directory;
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, gather, ConfigProblems, Problems},
    region::Region,
};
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
        Ok(collect(|problems| {
            self.check(problems, region, directory, credential)
        })?)
    }
    pub fn check(
        &self,
        problems: &mut Problems,
        region: Region,
        directory: Option<&Path>,
        credential: bool,
    ) {
        problems.within("network", |problems| self.network.check(problems));
        needs_directory(problems, directory);
        problems.range("interval_seconds", self.interval_seconds, 60..=86_400);
        problems.present("key_hex_env", &self.key_hex_env);
        problems.present("iv_hex_env", &self.iv_hex_env);
        match self.cdn_authorization {
            CdnAuthorization::Basic => {
                problems.unless(
                    self.username_env.as_ref().is_some_and(|s| !s.is_empty()),
                    "username_env",
                    "is needed for basic authorization",
                );
                problems.unless(
                    credential,
                    "cdn_authorization",
                    "basic needs an entry of cdn_credential_env for the default CDN",
                );
            }
            CdnAuthorization::None => {
                // JP Master requires its credential; anonymous access is verified only for
                // Global. A configured credential for the same root would be ambiguous.
                problems.unless(
                    region.family().allows_anonymous_cdn(),
                    "cdn_authorization",
                    "none is only for HK/EN/KR",
                );
                problems.unless(
                    self.username_env.is_none(),
                    "username_env",
                    "must be absent with cdn_authorization none",
                );
                problems.unless(
                    !credential,
                    "cdn_authorization",
                    "none needs a default CDN without an entry of cdn_credential_env",
                );
            }
        }
    }
    /// Reads the CDN user, if there is one, and the key and the IV of the Master files. Also names
    /// what is wrong with the variables of the proxy.
    pub fn secrets(&self) -> Result<Secrets, ConfigProblems> {
        gather(|problems| {
            let username = match self.cdn_authorization {
                CdnAuthorization::Basic => {
                    let name = self.username_env.as_deref().unwrap_or_default();
                    let user = problems.secret("username_env", name);
                    problems.holds(
                        user.as_ref().is_none_or(|user| !user.contains(':')),
                        "username_env",
                        name,
                        "must hold a user name without a colon",
                    );
                    user
                }
                CdnAuthorization::None => None,
            };
            problems.within("network", |problems| {
                self.network.check_environment(problems);
            });
            let mut key = |setting: &str, name: &str| {
                let key = key_from_hex(&problems.secret(setting, name)?).ok();
                problems.holds(
                    key.is_some(),
                    setting,
                    name,
                    "must hold 64 hexadecimal digits",
                );
                key
            };
            let key_and_iv = (
                key("key_hex_env", &self.key_hex_env),
                key("iv_hex_env", &self.iv_hex_env),
            );
            Some(Secrets {
                username,
                key: key_and_iv.0?,
                iv: key_and_iv.1?,
            })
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
