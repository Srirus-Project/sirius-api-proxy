//! The keys of one region and the settings that its components are built from.
use super::{credentials, USER_AGENT};
use serde::{de::Error, Deserialize, Deserializer};
use sirius_core::{
    error::AppError,
    problems::{ConfigProblem, ConfigProblems},
    region::{config_region, Platform, Region},
    scope::Scope,
};
use sirius_game::{
    AccountConfig, GameSettings, LoginConfig, PoolPolicy, ResourceSnapshotConfig, UpstreamConfig,
};
use sirius_http::{access_log, compression, health::regions, listener::TlsConfig, metrics};
use sirius_internal::capability::Capability;
use sirius_master::retention::Retention;
use sirius_master_pipeline::{
    database_stage, git_stage,
    hub::Workers,
    notify, sync,
    update::{self, MasterUpdateConfig},
};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub master_database: Option<database_stage::Config>,
    #[serde(default)]
    pub master_git: Option<git_stage::Config>,
    #[serde(default)]
    pub master_notify: Option<notify::Config>,
    #[serde(default)]
    pub master_sync: Option<sync::Config>,
    #[serde(default)]
    pub node_routing: Option<sirius_routing::Config>,
    /// Independent read-only node credential; absent disables peer HTTP routes.
    #[serde(default)]
    pub peer_token_env: Option<String>,
    #[serde(default)]
    pub asset_dispatch: Option<sirius_dispatch::config::Config>,
    /// Optional per-client JWT credentials accepted on public API routes.
    #[serde(default)]
    pub client_auth: Option<sirius_client_auth::Config>,
    #[serde(default)]
    pub logging: Option<sirius_telemetry::Config>,
    #[serde(default, deserialize_with = "config_region")]
    pub region: Region,
    #[serde(default)]
    pub platform: Option<Platform>,
    /// Absent stands for the default bundle of the region.
    #[serde(default, deserialize_with = "named")]
    pub protocol_directory: Option<PathBuf>,
    pub listen: Option<SocketAddr>,
    /// An address of their own for the internal routes; absent they are at `listen`, too.
    #[serde(default)]
    pub internal_listen: Option<SocketAddr>,
    #[serde(default)]
    pub tls: Option<TlsConfig>,
    #[serde(default)]
    pub access_log: Option<access_log::Config>,
    /// Opt-in negotiated gzip/zstd for public API JSON; absent or `enabled: false` is identity.
    #[serde(default)]
    pub http_compression: Option<compression::Config>,
    /// Opens `GET /metrics` for the whole process; absent there is no such route.
    #[serde(default)]
    pub metrics: Option<metrics::Config>,
    /// Opens `GET /health/regions` for the whole process; absent there is no such route.
    #[serde(default)]
    pub region_health: Option<regions::Config>,
    pub environment: String,
    pub endpoint: String,
    pub client_version: String,
    /// Serialize logical upstream calls for the configured account by default.
    #[serde(default = "default_session_lock")]
    pub session_lock: bool,
    #[serde(default)]
    pub upstream: UpstreamConfig,
    #[serde(default, deserialize_with = "response_cache")]
    pub response_cache: sirius_cache::Config,
    pub api_token_env: String,
    pub internal_token_env: String,
    /// Internal tokens that open one route each. None is needed, because the one above opens all.
    #[serde(default)]
    pub internal_token_envs: InternalTokenEnvs,
    #[serde(default)]
    pub accounts: Vec<AccountConfig>,
    #[serde(default)]
    pub account_pool: PoolPolicy,
    /// HK/EN/KR only: SDK and login policy for accounts with `global_identity_file`.
    #[serde(default)]
    pub global_login: Option<LoginConfig>,
    pub player_id_env: Option<String>,
    pub player_credential_env: Option<String>,
    /// Optional immutable Master JSON snapshot store written by master-import.
    pub master_directory: Option<PathBuf>,
    pub master_update: Option<MasterUpdateConfig>,
    /// Optional retention of `master_directory` snapshots along the committed chain, applied
    /// by this process's writer (`master_update` or `master_sync`). Absent keeps everything.
    #[serde(default)]
    pub master_retention: Option<Retention>,
    /// Global (HK/EN/KR) resource snapshots built from the VERSION body `resourceVersion` and the
    /// base catalog `.hash` on the configured CDN root. JP snapshots come from `x-asset-version`.
    #[serde(default)]
    pub resource_snapshot: Option<ResourceSnapshotConfig>,
    pub default_cdn_root: String,
    /// Exact HTTPS roots mapped to environment variable references, never secrets.
    pub cdn_credential_env: BTreeMap<String, String>,
}

/// The variables of the tokens for one [`Capability`] each.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InternalTokenEnvs {
    pub resource_read: Option<String>,
    pub master_notify: Option<String>,
}
impl InternalTokenEnvs {
    /// Those that the document names.
    pub(crate) fn named(&self) -> impl Iterator<Item = (Capability, &String)> {
        let named = Capability::ALL.map(|capability| {
            let variable = match capability {
                Capability::ResourceRead => &self.resource_read,
                Capability::MasterNotify => &self.master_notify,
            };
            Some((capability, variable.as_ref()?))
        });
        named.into_iter().flatten()
    }
}

fn default_session_lock() -> bool {
    true
}

/// A setting that may be left out, but not be empty.
fn named<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<PathBuf>, D::Error> {
    PathBuf::deserialize(deserializer).map(Some)
}

/// What is wrong inside a section with variants is reported without its place, so this names at least
/// the section.
fn response_cache<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<sirius_cache::Config, D::Error> {
    let cache = sirius_cache::Config::deserialize(deserializer);
    cache.map_err(|error| D::Error::custom(format_args!("response_cache: {error}")))
}

impl Config {
    pub fn platform(&self) -> Platform {
        self.platform.unwrap_or(self.region.default_platform())
    }
    /// What the Master data of this region belongs to.
    pub fn scope(&self) -> Scope {
        Scope {
            region: self.region,
            environment: self.environment.clone(),
            platform: self.platform(),
        }
    }
    pub fn protocol_path(&self) -> PathBuf {
        let named = self.protocol_directory.as_deref();
        let directory = named.unwrap_or(Path::new(sirius_game::DEFAULT_PROTOCOL_DIRECTORY));
        sirius_game::protocol_directory(self.region, directory)
    }
    /// Whether the region uses another bundle than the one that its configuration names.
    pub fn protocol_is_replaced(&self) -> bool {
        let named = self.protocol_directory.as_ref();
        named.is_some_and(|named| *named != self.protocol_path())
    }
    /// The game itself. Its client reads the credentials, now and with every reload.
    pub fn game_settings(&self) -> GameSettings {
        GameSettings {
            region: self.region,
            platform: self.platform(),
            protocol_directory: self.protocol_path(),
            environment: self.environment.clone(),
            endpoint: self.endpoint.clone(),
            client_version: self.client_version.clone(),
            session_lock: self.session_lock,
            upstream: self.upstream.clone(),
            response_cache: self.response_cache.clone(),
            accounts: self.accounts.clone(),
            account_pool: self.account_pool.clone(),
            global_login: self.global_login.clone(),
            player_id_env: self.player_id_env.clone(),
            player_credential_env: self.player_credential_env.clone(),
            resource_snapshot: self.resource_snapshot.clone(),
            default_cdn_root: self.default_cdn_root.clone(),
            cdn_credential_env: self.cdn_credential_env.clone(),
            user_agent: USER_AGENT,
        }
    }
    /// What the routes work with. Reads the tokens for the other nodes, and with `client_auth`
    /// also the credentials that its own must differ from.
    pub fn api_settings(&self) -> Result<sirius_api::Settings, AppError> {
        let routing = match &self.node_routing {
            Some(policy) => Some(sirius_routing::Settings {
                region: self.region,
                tokens: under("node_routing", policy.tokens())?,
                policy: policy.clone(),
            }),
            None => None,
        };
        let client_auth = self
            .client_auth
            .clone()
            .map(|policy| sirius_api::ClientAuth {
                policy,
                protected: credentials::protected(self),
            });
        Ok(sirius_api::Settings {
            scope: self.scope(),
            routing,
            client_auth,
            master_directory: self.master_directory.clone(),
            master_database: self.master_database.as_ref().map(|c| c.connection.clone()),
        })
    }
    /// The Master workers that the region has.
    pub fn workers(&self) -> Workers {
        Workers {
            update: self.master_update.is_some(),
            sync: self.master_sync.is_some(),
            git: self.master_git.is_some(),
            database: self.master_database.is_some(),
        }
    }
    /// Fails without `master_update`. Reads the CDN user, the key and the IV.
    pub fn update_settings(&self) -> Result<update::Settings, AppError> {
        let policy = section(&self.master_update, "master_update")?;
        Ok(update::Settings {
            region: self.region,
            directory: self.published_directory()?,
            secrets: under("master_update", policy.secrets())?,
            policy,
            cdn_root: self.default_cdn_root.clone(),
            cdn_credential: self.has_cdn_credential(),
            retention: self.master_retention,
            user_agent: USER_AGENT,
        })
    }
    /// Fails without `master_sync`. Reads the token for the owner.
    pub fn sync_settings(&self) -> Result<sync::Settings, AppError> {
        let policy = section(&self.master_sync, "master_sync")?;
        Ok(sync::Settings {
            scope: self.scope(),
            directory: self.published_directory()?,
            token: under("master_sync", policy.token())?,
            policy,
            retention: self.master_retention,
        })
    }
    /// Fails without `master_git`. Git reads its credentials itself.
    pub fn git_settings(&self) -> Result<git_stage::Settings, AppError> {
        Ok(git_stage::Settings {
            policy: section(&self.master_git, "master_git")?,
            scope: self.scope(),
            directory: self.published_directory()?,
        })
    }
    /// Fails without `master_database`. The password is read for every connection.
    pub fn database_settings(&self) -> Result<database_stage::Settings, AppError> {
        Ok(database_stage::Settings {
            policy: section(&self.master_database, "master_database")?,
            scope: self.scope(),
            directory: self.published_directory()?,
        })
    }
    /// Fails without `master_notify`. Reads the tokens for the consumers.
    pub fn notify_settings(&self) -> Result<notify::Settings, AppError> {
        let policy = section(&self.master_notify, "master_notify")?;
        Ok(notify::Settings {
            scope: self.scope(),
            directory: self.published_directory()?,
            tokens: under("master_notify", policy.tokens())?,
            policy,
        })
    }
    /// Fails without `asset_dispatch`. Reads the tokens for the updaters.
    pub fn dispatch_settings(&self) -> Result<sirius_dispatch::config::Settings, AppError> {
        let policy = section(&self.asset_dispatch, "asset_dispatch")?;
        Ok(sirius_dispatch::config::Settings {
            scope: self.scope(),
            tokens: under("asset_dispatch", policy.tokens())?,
            policy,
        })
    }
    /// Where the snapshots are that the Master workers publish.
    fn published_directory(&self) -> Result<PathBuf, AppError> {
        section(&self.master_directory, "master_directory")
    }
    /// Whether the configuration names a credential for its own CDN root.
    pub(super) fn has_cdn_credential(&self) -> bool {
        self.cdn_credential_env.contains_key(&self.default_cdn_root)
    }
}
/// The setting `key`, which the caller cannot do without.
fn section<T: Clone>(value: &Option<T>, key: &str) -> Result<T, AppError> {
    let missing = || ConfigProblem::new(key, "is missing").into();
    value.clone().ok_or_else(missing)
}
/// What the section `key` answered.
fn under<T>(key: &str, answer: Result<T, impl Into<ConfigProblems>>) -> Result<T, AppError> {
    answer.map_err(|problems| problems.into().under(key).into())
}
