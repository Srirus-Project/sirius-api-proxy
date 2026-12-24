//! Service assembly keeps each region's protocol, account and observations independent.
use crate::{
    adapters::{GameMasterTargets, GameSnapshots},
    api,
    client::GameClient,
    config::{
        credentials::{self, distinct, Inbound},
        process_sections, Config, VERSION,
    },
    error::AppError,
    master_admission::Gate,
    master_update::MasterUpdater,
    region_runtime::RegionRuntime,
    registry_service,
};
use axum::Router;
use serde::Deserialize;
use sirius_http::health;
use sirius_internal::paths;
use std::{collections::BTreeMap, net::SocketAddr, sync::Arc};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiConfig {
    #[serde(default)]
    pub logging: Option<crate::application_log::Config>,
    pub listen: SocketAddr,
    #[serde(default)]
    pub tls: Option<crate::server::TlsConfig>,
    #[serde(default)]
    pub access_log: Option<crate::access_log::Config>,
    #[serde(default)]
    pub http_compression: Option<crate::http_compression::Config>,
    #[serde(deserialize_with = "region_map")]
    pub regions: BTreeMap<String, Config>,
}

/// Region map keys are canonical names. The deprecated alias of `hk` is accepted as a key and
/// renamed to `hk`; a map containing both is rejected rather than merged.
fn region_map<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Config>, D::Error> {
    let mut regions = BTreeMap::<String, Config>::deserialize(deserializer)?;
    if let Some(alias) = regions
        .keys()
        .find(|key| crate::region::is_deprecated_alias(key))
        .cloned()
    {
        if regions.contains_key(crate::region::Region::Hk.name()) {
            return Err(serde::de::Error::custom(
                "configure the hk region once; its deprecated alias duplicates it",
            ));
        }
        crate::region::note_deprecated_alias();
        let config = regions.remove(&alias).expect("present");
        regions.insert(crate::region::Region::Hk.name().into(), config);
    }
    Ok(regions)
}

pub enum DeploymentConfig {
    Single(Box<Config>),
    Multi(Box<MultiConfig>),
}

pub struct Prepared {
    pub tls: Option<crate::server::LoadedTls>,
    pub listen: SocketAddr,
    pub router: Router,
    pub updaters: Vec<Arc<MasterUpdater>>,
    pub database_publishers: Vec<crate::master_database_worker::Worker>,
    pub git_publishers: Vec<crate::master_git_worker::Worker>,
    pub notifiers: Vec<crate::master_notify::Worker>,
    pub syncers: Vec<Arc<crate::master_sync::Syncer>>,
    pub asset_dispatchers: Vec<crate::asset_dispatch::Worker>,
    pub sdk_keepalives: Vec<crate::sdk_keepalive::Worker>,
}

impl DeploymentConfig {
    /// Judges the text alone. See [`Self::check_environment`].
    pub fn parse(text: &str) -> Result<Self, Box<dyn std::error::Error>> {
        // Select explicitly so a malformed multi-region file never falls back to JP.
        let value: yaml_serde::Value = yaml_serde::from_str(text)?;
        let config = if value.get("regions").is_some() {
            Self::Multi(yaml_serde::from_value(value)?)
        } else {
            Self::Single(yaml_serde::from_value(value)?)
        };
        config.validate()?;
        Ok(config)
    }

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
                process_sections(m.logging.as_ref(), m.tls.as_ref(), m.access_log.as_ref())?;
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
                    {
                        return Err(AppError::Config(
                            "listen, tls, logging, access_log and http_compression belong at the deployment root, not inside regions",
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
    fn regions(&self) -> Vec<&Config> {
        match self {
            Self::Single(c) => vec![c],
            Self::Multi(m) => m.regions.values().collect(),
        }
    }

    pub fn prepare(&self) -> Result<Prepared, Box<dyn std::error::Error>> {
        self.validate()?;
        self.check_environment()?;
        let tls = match self {
            Self::Single(c) => c.tls.as_ref(),
            Self::Multi(m) => m.tls.as_ref(),
        }
        .map(crate::server::TlsConfig::load)
        .transpose()?;
        let (listen, regional) = match self {
            Self::Single(c) => {
                let default = SocketAddr::from(([127, 0, 0, 1], 9999));
                (c.listen.unwrap_or(default), false)
            }
            Self::Multi(m) => (m.listen, true),
        };
        let configs = self.regions();
        let inbound = credentials::separate(&configs)?;
        let mut database_publishers = Vec::new();
        let mut git_publishers = Vec::new();
        let mut notifiers = Vec::new();
        let mut router = health::router("sirius-api-proxy", VERSION);
        // Deployment-wide, like access_log; only the public API routers are wrapped.
        let compression = match self {
            Self::Single(c) => c.http_compression.clone(),
            Self::Multi(m) => m.http_compression.clone(),
        };
        let mut updaters = Vec::new();
        let mut syncers = Vec::new();
        let mut asset_dispatchers = Vec::new();
        let mut sdk_keepalives = Vec::new();
        // One SDK session per Global identity for the whole deployment (validated: every
        // region names the same state directory).
        let sdk_sessions = crate::sdk_session::SdkSessions::open(
            configs
                .iter()
                .find_map(|c| c.global_login.as_ref())
                .and_then(|l| l.state_directory.as_deref()),
        )?;
        for (c, tokens) in configs.into_iter().zip(inbound) {
            let Inbound {
                public,
                internal,
                peer,
            } = tokens;
            let client = GameClient::with_sdk_sessions(c.game_settings(), sdk_sessions.clone())?;
            let region = RegionRuntime::new(c.runtime_settings()?, client.clone())?;
            let hub = region.hub();
            sdk_keepalives.extend(crate::sdk_keepalive::Worker::for_client(client.clone()));
            let dispatcher = if c.asset_dispatch.is_some() {
                let snapshots = Box::new(GameSnapshots(client.clone()));
                Some(crate::asset_dispatch::Worker::new(
                    c.dispatch_settings()?,
                    snapshots,
                )?)
            } else {
                None
            };
            if c.master_database.is_some() {
                database_publishers.push(crate::master_database_worker::Worker::new(
                    c.database_settings()?,
                    hub.clone(),
                )?);
            }
            if c.master_git.is_some() {
                git_publishers.push(crate::master_git_worker::Worker::new(
                    c.git_settings()?,
                    hub.clone(),
                )?);
            }
            if c.master_notify.is_some() {
                notifiers.push(crate::master_notify::Worker::new(
                    c.notify_settings()?,
                    hub.clone(),
                )?);
            }
            if c.master_sync.is_some() {
                syncers.push(crate::master_sync::Syncer::new(
                    c.sync_settings()?,
                    Some(hub.clone()),
                )?);
            }
            if c.master_update.is_some() {
                let targets = Box::new(GameMasterTargets(client.clone()));
                updaters.push(MasterUpdater::new(
                    c.update_settings()?,
                    targets,
                    hub.clone(),
                )?);
            }
            let api_prefix = paths::public(c.region, regional);
            let internal_prefix = paths::internal(c.region, regional);
            if let Some(worker) = dispatcher {
                router = router.merge(crate::asset_dispatch_admin::router(
                    worker.control(),
                    &format!("{internal_prefix}/asset-dispatch"),
                    internal.clone(),
                ));
                asset_dispatchers.push(worker);
            }
            if let Some(token) = peer {
                router = router.merge(crate::peer::router(
                    client,
                    &format!("{internal_prefix}/peer"),
                    token,
                ));
            }
            router = router.merge(api::router_at(
                region,
                public,
                internal,
                &api_prefix,
                &internal_prefix,
                compression.as_ref(),
            ));
        }
        let access = match self {
            Self::Single(c) => c.access_log.as_ref(),
            Self::Multi(m) => m.access_log.as_ref(),
        };
        if let Some(config) = access {
            router = crate::access_log::AccessLog::new(config.clone())?.wrap(router);
        }
        Ok(Prepared {
            tls,
            listen,
            router,
            updaters,
            syncers,
            notifiers,
            git_publishers,
            database_publishers,
            asset_dispatchers,
            sdk_keepalives,
        })
    }
}

/// The standalone registry instead of the regions, from its own configuration in the same steps:
/// the text, the secrets, their separation, and then the parts.
pub fn prepare_registry(
    config: &registry_service::Config,
) -> Result<registry_service::Prepared, AppError> {
    config.validate()?;
    let secrets = config.secrets()?;
    credentials::registry(config, &secrets)?;
    config.prepare(secrets, VERSION, Gate::tables())
}
