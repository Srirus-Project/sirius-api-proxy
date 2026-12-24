//! The configuration of the whole service: one region, or several under one listener.
use super::{credentials, Config};
use serde::Deserialize;
use sirius_core::{
    problems::ConfigProblems,
    region::{is_deprecated_alias, note_deprecated_alias, Region},
};
use sirius_http::{access_log, compression, health::regions, listener::TlsConfig, metrics};
use std::{collections::BTreeMap, net::SocketAddr};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiConfig {
    #[serde(default)]
    pub logging: Option<sirius_telemetry::Config>,
    pub listen: SocketAddr,
    #[serde(default)]
    pub internal_listen: Option<SocketAddr>,
    #[serde(default)]
    pub tls: Option<TlsConfig>,
    #[serde(default)]
    pub access_log: Option<access_log::Config>,
    #[serde(default)]
    pub http_compression: Option<compression::Config>,
    #[serde(default)]
    pub metrics: Option<metrics::Config>,
    #[serde(default)]
    pub region_health: Option<regions::Config>,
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
    pub internal_listen: Option<SocketAddr>,
    pub tls: Option<&'a TlsConfig>,
    pub access_log: Option<&'a access_log::Config>,
    /// For the public API routes of every region.
    pub http_compression: Option<&'a compression::Config>,
    pub metrics: Option<&'a metrics::Config>,
    pub region_health: Option<regions::Config>,
    /// Whether the paths of a region name it.
    pub regional_paths: bool,
}

impl DeploymentConfig {
    pub fn single(&self) -> Result<Profile<'_>, &'static str> {
        match self {
            Self::Single(c) => Ok(Profile::alone(c)),
            Self::Multi(_) => Err("Master commands require a single-region configuration"),
        }
    }

    /// What a command checks before it does anything: whether Git can use the variables that the
    /// configuration names. All other parts read theirs when they are built.
    pub fn check_environment(&self) -> Result<(), ConfigProblems> {
        credentials::git_remotes(&self.regions())
    }

    pub(crate) fn process(&self) -> Process<'_> {
        match self {
            Self::Single(c) => Process {
                listen: c
                    .listen
                    .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 9999))),
                internal_listen: c.internal_listen,
                tls: c.tls.as_ref(),
                access_log: c.access_log.as_ref(),
                http_compression: c.http_compression.as_ref(),
                metrics: c.metrics.as_ref(),
                region_health: c.region_health,
                regional_paths: false,
            },
            Self::Multi(m) => Process {
                listen: m.listen,
                internal_listen: m.internal_listen,
                tls: m.tls.as_ref(),
                access_log: m.access_log.as_ref(),
                http_compression: m.http_compression.as_ref(),
                metrics: m.metrics.as_ref(),
                region_health: m.region_health,
                regional_paths: true,
            },
        }
    }
    /// Every region, in the order of their names.
    pub(crate) fn regions(&self) -> Vec<Profile<'_>> {
        match self {
            Self::Single(c) => vec![Profile::alone(c)],
            Self::Multi(m) => {
                let regions = m.paths();
                regions
                    .map(|(path, config)| Profile { path, config })
                    .collect()
            }
        }
    }
}
impl MultiConfig {
    /// Every region with the path of its settings.
    pub(super) fn paths(&self) -> impl Iterator<Item = (String, &Config)> {
        let regions = self.regions.values();
        regions.map(|c| (format!("regions.{}", c.region.name()), c))
    }
}

/// A region with the path of its settings in the document: empty, or such as `regions.hk`.
pub(crate) struct Profile<'a> {
    pub path: String,
    pub config: &'a Config,
}
impl<'a> Profile<'a> {
    /// The only region of a document.
    pub(crate) fn alone(config: &'a Config) -> Self {
        Self {
            path: String::new(),
            config,
        }
    }
    /// The path of one of its settings.
    pub(crate) fn setting(&self, key: &str) -> String {
        match self.path.as_str() {
            "" => key.into(),
            path => format!("{path}.{key}"),
        }
    }
}
