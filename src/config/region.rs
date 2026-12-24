//! The keys of one region and the settings that its components are built from.
use super::{credentials, USER_AGENT};
use crate::{
    asset_dispatch,
    error::AppError,
    game_settings::{GameSettings, ResourceSnapshotConfig, UpstreamConfig},
    master_database_worker, master_git_worker, master_notify, master_sync,
    master_update::{self, MasterUpdateConfig, UpdateError},
    node_routing, region_runtime,
};
use serde::Deserialize;
use sirius_core::{family::Family, scope::Scope};
use sirius_master_pipeline::hub::Workers;
use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub master_database: Option<crate::master_database_worker::Config>,
    #[serde(default)]
    pub master_git: Option<crate::master_git_worker::Config>,
    #[serde(default)]
    pub master_notify: Option<crate::master_notify::Config>,
    #[serde(default)]
    pub master_sync: Option<crate::master_sync::Config>,
    #[serde(default)]
    pub node_routing: Option<crate::node_routing::Config>,
    /// Independent read-only node credential; absent disables peer HTTP routes.
    #[serde(default)]
    pub peer_token_env: Option<String>,
    #[serde(default)]
    pub asset_dispatch: Option<crate::asset_dispatch::Config>,
    /// Optional per-client JWT credentials accepted on public API routes.
    #[serde(default)]
    pub client_auth: Option<crate::client_auth::Config>,
    #[serde(default)]
    pub logging: Option<crate::application_log::Config>,
    #[serde(default, deserialize_with = "crate::region::config_region")]
    pub region: crate::region::Region,
    #[serde(default)]
    pub platform: Option<crate::region::Platform>,
    #[serde(default = "default_protocol_directory")]
    pub protocol_directory: PathBuf,
    pub listen: Option<SocketAddr>,
    #[serde(default)]
    pub tls: Option<crate::server::TlsConfig>,
    #[serde(default)]
    pub access_log: Option<crate::access_log::Config>,
    /// Opt-in negotiated gzip/zstd for public API JSON; absent or `enabled: false` is identity.
    #[serde(default)]
    pub http_compression: Option<crate::http_compression::Config>,
    pub environment: String,
    pub endpoint: String,
    pub client_version: String,
    /// Serialize logical upstream calls for the configured account by default.
    #[serde(default = "default_session_lock")]
    pub session_lock: bool,
    #[serde(default)]
    pub upstream: UpstreamConfig,
    #[serde(default)]
    pub response_cache: crate::response_cache::Config,
    pub api_token_env: String,
    pub internal_token_env: String,
    #[serde(default)]
    pub accounts: Vec<crate::accounts::AccountConfig>,
    #[serde(default)]
    pub account_pool: crate::accounts::PoolPolicy,
    /// HK/EN/KR only: SDK and login policy for accounts with `global_identity_file`.
    #[serde(default)]
    pub global_login: Option<crate::global_account::LoginConfig>,
    pub player_id_env: Option<String>,
    pub player_credential_env: Option<String>,
    /// Optional immutable Master JSON snapshot store written by master-import.
    pub master_directory: Option<PathBuf>,
    pub master_update: Option<MasterUpdateConfig>,
    /// Optional retention of `master_directory` snapshots along the committed chain, applied
    /// by this process's writer (`master_update` or `master_sync`). Absent keeps everything.
    #[serde(default)]
    pub master_retention: Option<crate::master_registry::Retention>,
    /// Global (HK/EN/KR) resource snapshots built from the VERSION body `resourceVersion` and the
    /// base catalog `.hash` on the configured CDN root. JP snapshots come from `x-asset-version`.
    #[serde(default)]
    pub resource_snapshot: Option<ResourceSnapshotConfig>,
    pub default_cdn_root: String,
    /// Exact HTTPS roots mapped to environment variable references, never secrets.
    pub cdn_credential_env: BTreeMap<String, String>,
}

fn default_session_lock() -> bool {
    true
}

pub fn default_protocol_directory() -> PathBuf {
    "protocol/sirius/1.0.4".into()
}

pub fn default_global_protocol_directory() -> PathBuf {
    "protocol/global/1.0.3".into()
}

impl Config {
    pub fn platform(&self) -> crate::region::Platform {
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
        match self.region.family() {
            Family::Global if self.protocol_directory == default_protocol_directory() => {
                default_global_protocol_directory()
            }
            Family::Jp | Family::Global | Family::Cn => self.protocol_directory.clone(),
        }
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
    pub fn runtime_settings(&self) -> Result<region_runtime::Settings, AppError> {
        let routing = match &self.node_routing {
            Some(policy) => Some(node_routing::Settings {
                region: self.region,
                tokens: policy.tokens()?,
                policy: policy.clone(),
            }),
            None => None,
        };
        let client_auth = self
            .client_auth
            .clone()
            .map(|policy| region_runtime::ClientAuth {
                policy,
                protected: credentials::protected(&[self]),
            });
        Ok(region_runtime::Settings {
            scope: self.scope(),
            routing,
            client_auth,
            master_directory: self.master_directory.clone(),
            master_database: self.master_database.as_ref().map(|c| c.connection.clone()),
            workers: self.workers(),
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
    pub fn update_settings(&self) -> Result<master_update::Settings, UpdateError> {
        let policy = self.master_update.clone().ok_or(UpdateError::Config)?;
        Ok(master_update::Settings {
            region: self.region,
            directory: self.master_directory.clone().ok_or(UpdateError::Config)?,
            secrets: policy.secrets()?,
            policy,
            cdn_root: self.default_cdn_root.clone(),
            cdn_credential: self.has_cdn_credential(),
            retention: self.master_retention,
            user_agent: USER_AGENT,
        })
    }
    /// Fails without `master_sync`. Reads the token for the owner.
    pub fn sync_settings(&self) -> Result<master_sync::Settings, AppError> {
        let policy = section(&self.master_sync, "Master sync is not configured")?;
        Ok(master_sync::Settings {
            scope: self.scope(),
            directory: section(&self.master_directory, "Master sync output is required")?,
            token: policy.token()?,
            policy,
            retention: self.master_retention,
        })
    }
    /// Fails without `master_git`. Git reads its credentials itself.
    pub fn git_settings(&self) -> Result<master_git_worker::Settings, AppError> {
        Ok(master_git_worker::Settings {
            policy: section(&self.master_git, "Master Git is not configured")?,
            scope: self.scope(),
            directory: self.published_directory()?,
        })
    }
    /// Fails without `master_database`. The password is read for every connection.
    pub fn database_settings(&self) -> Result<master_database_worker::Settings, AppError> {
        Ok(master_database_worker::Settings {
            policy: section(&self.master_database, "Master database is not configured")?,
            scope: self.scope(),
            directory: self.published_directory()?,
        })
    }
    /// Fails without `master_notify`. Reads the tokens for the consumers.
    pub fn notify_settings(&self) -> Result<master_notify::Settings, AppError> {
        let policy = section(
            &self.master_notify,
            "Master notifications are not configured",
        )?;
        Ok(master_notify::Settings {
            scope: self.scope(),
            directory: self.published_directory()?,
            tokens: policy.tokens()?,
            policy,
        })
    }
    /// Fails without `asset_dispatch`. Reads the tokens for the updaters.
    pub fn dispatch_settings(&self) -> Result<asset_dispatch::Settings, AppError> {
        let policy = section(&self.asset_dispatch, "missing asset dispatch config")?;
        Ok(asset_dispatch::Settings {
            scope: self.scope(),
            tokens: policy.tokens()?,
            policy,
        })
    }
    /// Where the snapshots are that the Master workers publish.
    fn published_directory(&self) -> Result<PathBuf, AppError> {
        section(&self.master_directory, "Master directory is required")
    }
    /// Whether the configuration names a credential for its own CDN root.
    pub(super) fn has_cdn_credential(&self) -> bool {
        self.cdn_credential_env.contains_key(&self.default_cdn_root)
    }
}
/// A section that the caller cannot do without.
fn section<T: Clone>(value: &Option<T>, missing: &'static str) -> Result<T, AppError> {
    value.clone().ok_or(AppError::Config(missing))
}
