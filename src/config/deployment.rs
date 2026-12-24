//! The configuration of the whole service: one region, or several under one listener.
use super::{
    credentials::{self, distinct},
    validate::process_sections,
    Config,
};
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    region::{is_deprecated_alias, note_deprecated_alias, Region},
};
use sirius_http::{access_log, compression, listener::TlsConfig, metrics};
use std::{collections::BTreeMap, net::SocketAddr};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiConfig {
    #[serde(default)]
    pub logging: Option<sirius_telemetry::Config>,
    pub listen: SocketAddr,
    #[serde(default)]
    pub tls: Option<TlsConfig>,
    #[serde(default)]
    pub access_log: Option<access_log::Config>,
    #[serde(default)]
    pub http_compression: Option<compression::Config>,
    #[serde(default)]
    pub metrics: Option<metrics::Config>,
    #[serde(deserialize_with = "region_map")]
    pub regions: BTreeMap<String, Config>,
}

/// Region map keys are canonical names. The deprecated alias of `hk` is accepted as a key and
/// renamed to `hk`; a map containing both is rejected rather than merged.
fn region_map<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Config>, D::Error> {
    let mut regions = BTreeMap::<String, Config>::deserialize(deserializer)?;
    if let Some(alias) = regions.keys().find(|key| is_deprecated_alias(key)).cloned() {
        if regions.contains_key(Region::Hk.name()) {
            return Err(serde::de::Error::custom(
                "configure the hk region once; its deprecated alias duplicates it",
            ));
        }
        note_deprecated_alias();
        if let Some(config) = regions.remove(&alias) {
            regions.insert(Region::Hk.name().into(), config);
        }
    }
    Ok(regions)
}

pub enum DeploymentConfig {
    Single(Box<Config>),
    Multi(Box<MultiConfig>),
}

/// What a process has once, whatever the number of its regions.
pub(crate) struct Process<'a> {
    pub listen: SocketAddr,
    pub tls: Option<&'a TlsConfig>,
    pub access_log: Option<&'a access_log::Config>,
    /// For the public API routes of every region.
    pub http_compression: Option<&'a compression::Config>,
    pub metrics: Option<&'a metrics::Config>,
    /// Whether the paths of a region name it.
    pub regional_paths: bool,
}

impl DeploymentConfig {
    pub fn single(&self) -> Result<&Config, AppError> {
        match self {
            Self::Single(c) => Ok(c),
            Self::Multi(_) => Err(AppError::Config(
                "Master commands require a single-region configuration",
            )),
        }
    }

    pub fn validate(&self) -> Result<(), AppError> {
        match self {
            Self::Single(c) => c.validate(),
            Self::Multi(m) => {
                process_sections(
                    m.logging.as_ref(),
                    m.tls.as_ref(),
                    m.access_log.as_ref(),
                    m.metrics.as_ref(),
                )?;
                if m.regions.is_empty() || m.regions.len() > 4 {
                    return Err(AppError::Config(
                        "configure one to four operational regions",
                    ));
                }
                for (name, c) in &m.regions {
                    if name != c.region.name() {
                        return Err(AppError::Config(
                            "region map key must equal the explicit region identity",
                        ));
                    }
                    if c.listen.is_some()
                        || c.tls.is_some()
                        || c.access_log.is_some()
                        || c.logging.is_some()
                        || c.http_compression.is_some()
                        || c.metrics.is_some()
                    {
                        return Err(AppError::Config(
                            "listen, tls, logging, access_log, http_compression and metrics belong at the deployment root, not inside regions",
                        ));
                    }
                    c.validate()?;
                }
                // Each region owns its Master state: snapshot directories, Git state
                // directories and Git remotes are never shared between regions.
                let mut directories = Vec::new();
                let mut remotes = Vec::new();
                for c in m.regions.values() {
                    directories.extend(c.master_directory.iter());
                    if let Some(git) = &c.master_git {
                        directories.push(&git.state_directory);
                        remotes.extend(git.remote.as_ref().map(|r| r.url.trim_end_matches('/')));
                    }
                }
                if !distinct(&directories) || !distinct(&remotes) {
                    return Err(AppError::Config(
                        "Master directories, Git state directories and Git remotes must be distinct per region",
                    ));
                }
                // The regions share one SDK session per identity, so one state directory.
                let mut sdk_state = m
                    .regions
                    .values()
                    .filter_map(|c| c.global_login.as_ref())
                    .map(|l| &l.state_directory);
                if let Some(first) = sdk_state.next() {
                    if sdk_state.any(|d| d != first) {
                        return Err(AppError::Config(
                            "global_login.state_directory must be the same in every region",
                        ));
                    }
                }
                Ok(())
            }
        }
    }

    /// What a command checks before it does anything: whether Git can use the variables that the
    /// configuration names. All other parts read theirs when they are built.
    pub fn check_environment(&self) -> Result<(), AppError> {
        credentials::git_remotes(&self.regions())
    }

    pub(crate) fn process(&self) -> Process<'_> {
        match self {
            Self::Single(c) => Process {
                listen: c
                    .listen
                    .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 9999))),
                tls: c.tls.as_ref(),
                access_log: c.access_log.as_ref(),
                http_compression: c.http_compression.as_ref(),
                metrics: c.metrics.as_ref(),
                regional_paths: false,
            },
            Self::Multi(m) => Process {
                listen: m.listen,
                tls: m.tls.as_ref(),
                access_log: m.access_log.as_ref(),
                http_compression: m.http_compression.as_ref(),
                metrics: m.metrics.as_ref(),
                regional_paths: true,
            },
        }
    }
    /// Every region, in the order of their names.
    pub(crate) fn regions(&self) -> Vec<&Config> {
        match self {
            Self::Single(c) => vec![c],
            Self::Multi(m) => m.regions.values().collect(),
        }
    }
}
