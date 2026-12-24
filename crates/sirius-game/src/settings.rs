//! What the client of one game region is built from.
use crate::{
    accounts::{self, AccountConfig, PoolPolicy},
    login::LoginConfig,
};
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    family::Family,
    names::{cdn_root, https_root},
    region::{Platform, Region},
};
use sirius_global_sdk::OriginPolicy;
use sirius_net::{authorization::CdnAuthorization, download::Network};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

/// The bundle of a configuration that names none. It is the one of JP.
pub const DEFAULT_PROTOCOL_DIRECTORY: &str = "protocol/sirius/1.0.4";
const DEFAULT_GLOBAL_PROTOCOL_DIRECTORY: &str = "protocol/global/1.0.3";

/// The bundle for a region whose configuration names `configured`. The default is of no use to a
/// Global region, which gets the bundle of its own family instead.
pub fn protocol_directory(region: Region, configured: &Path) -> PathBuf {
    match region.family() {
        Family::Global if configured == Path::new(DEFAULT_PROTOCOL_DIRECTORY) => {
            DEFAULT_GLOBAL_PROTOCOL_DIRECTORY.into()
        }
        Family::Jp | Family::Global | Family::Cn => configured.into(),
    }
}

/// The part of a region that concerns the game, under the names of its configuration keys.
/// Credentials are names of variables or files: the client reads them again with every reload.
#[derive(Clone)]
pub struct GameSettings {
    pub region: Region,
    pub platform: Platform,
    pub protocol_directory: PathBuf,
    pub environment: String,
    pub endpoint: String,
    pub client_version: String,
    pub session_lock: bool,
    pub upstream: UpstreamConfig,
    pub response_cache: sirius_cache::Config,
    pub accounts: Vec<AccountConfig>,
    pub account_pool: PoolPolicy,
    /// HK/EN/KR only.
    pub global_login: Option<LoginConfig>,
    pub player_id_env: Option<String>,
    pub player_credential_env: Option<String>,
    pub resource_snapshot: Option<ResourceSnapshotConfig>,
    pub default_cdn_root: String,
    /// CDN roots with the name of the variable that holds the credential.
    pub cdn_credential_env: BTreeMap<String, String>,
    /// How this program names itself to the game and to the CDN.
    pub user_agent: &'static str,
}
impl GameSettings {
    /// Reads neither the environment nor a file. `origins` limits `global_login.sdk_origin`.
    pub fn validate(&self, origins: OriginPolicy) -> Result<(), AppError> {
        self.validate_accounts_and_calls(origins)?;
        self.validate_services()
    }
    /// The first half of [`Self::validate`]: whether the region is operational, and how it logs
    /// in and calls. A configuration checks its Master updater before the second half.
    pub fn validate_accounts_and_calls(&self, origins: OriginPolicy) -> Result<(), AppError> {
        accounts::validate(self, origins)?;
        self.upstream.validate()?;
        self.response_cache.validate()?;
        if self.region == Region::Cn {
            return Err(AppError::Config(
                "cn is reserved; no verified endpoint or protocol is available",
            ));
        }
        Ok(())
    }
    /// The second half of [`Self::validate`]: the addresses and what is asked of them.
    pub fn validate_services(&self) -> Result<(), AppError> {
        let credential = self.cdn_credential_env.contains_key(&self.default_cdn_root);
        if let Some(snapshot) = &self.resource_snapshot {
            snapshot.validate(self.region.family(), credential)?;
        }
        for value in std::iter::once(&self.endpoint)
            .chain(std::iter::once(&self.default_cdn_root))
            .chain(self.cdn_credential_env.keys())
        {
            if let Ok(url) = url::Url::parse(value) {
                if !self
                    .region
                    .matches_known_service(url.host_str().unwrap_or(""), url.path())
                {
                    return Err(AppError::Config(
                        "known service URL does not belong to configured region",
                    ));
                }
            }
        }
        if !https_root(&self.endpoint)
            || !cdn_root(&self.default_cdn_root)
            || self.cdn_credential_env.keys().any(|k| !cdn_root(k))
        {
            return Err(AppError::Config(
                "API endpoint must be an HTTPS origin and CDN roots must be safe HTTPS base URLs without a trailing slash",
            ));
        }
        if self.environment.is_empty()
            || !self
                .environment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(AppError::Config("invalid environment name"));
        }
        semver::Version::parse(&self.client_version)
            .map_err(|_| AppError::Config("invalid client version"))?;
        if self.player_id_env.is_some() != self.player_credential_env.is_some() {
            return Err(AppError::Config(
                "both account environment references are required",
            ));
        }
        // JP CDN access always needs its credential. Global credential references are optional:
        // no Global CDN credential is verified, and anonymous Master access is explicit in
        // `master_update`.
        if self.region == Region::Jp && !credential {
            return Err(AppError::Config(
                "default CDN must have a credential reference",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpstreamConfig {
    pub connect_timeout_ms: u64,
    pub proxy_url_env: Option<String>,
    pub proxy_authorization_env: Option<String>,
    pub timeout_ms: u64,
    pub max_response_bytes: usize,
    pub max_inflight: usize,
    /// Total attempts for verified anonymous read RPCs; authenticated reads never replay.
    pub anonymous_attempts: usize,
    pub retry_delay_ms: u64,
    /// Anonymous calls in flight at once while `session_lock` is true; omitted means
    /// min(4, `max_inflight`). 1 restores the 1.2.x serialization of anonymous calls.
    pub anonymous_max_inflight: Option<usize>,
    /// Also share one execution among identical concurrent ranking reads (one account's result).
    pub coalesce_public_reads: bool,
    /// HTTP/2 PING interval while a call is open on a silent connection; omitted means
    /// min(10000, `timeout_ms` / 2) and 0 disables keepalive (see `http2_keepalive`).
    pub http2_keepalive_interval_ms: Option<u64>,
    /// Wait for a PING acknowledgement before closing the connection; omitted means
    /// min(5000, `timeout_ms` / 4).
    pub http2_keepalive_timeout_ms: Option<u64>,
    /// Age after which `x-master-version` is refreshed by a Version call before the next RPC.
    pub version_max_age_seconds: u64,
}
impl Default for UpstreamConfig {
    fn default() -> Self {
        Self {
            connect_timeout_ms: 10_000,
            proxy_url_env: None,
            proxy_authorization_env: None,
            timeout_ms: 20_000,
            max_response_bytes: 8 * 1024 * 1024,
            max_inflight: 64,
            anonymous_attempts: 1,
            retry_delay_ms: 250,
            anonymous_max_inflight: None,
            coalesce_public_reads: false,
            http2_keepalive_interval_ms: None,
            http2_keepalive_timeout_ms: None,
            version_max_age_seconds: 600,
        }
    }
}
impl UpstreamConfig {
    pub fn validate(&self) -> Result<(), AppError> {
        if !(100..=300_000).contains(&self.connect_timeout_ms)
            || (self.proxy_authorization_env.is_some() && self.proxy_url_env.is_none())
            || self.proxy_url_env.as_ref().is_some_and(|v| v.is_empty())
            || self
                .proxy_authorization_env
                .as_ref()
                .is_some_and(|v| v.is_empty())
            || !(100..=300_000).contains(&self.timeout_ms)
            || !(1024..=128 * 1024 * 1024).contains(&self.max_response_bytes)
            || !(1..=4096).contains(&self.max_inflight)
            || !(1..=5).contains(&self.anonymous_attempts)
            || !(1..=10_000).contains(&self.retry_delay_ms)
            || self
                .anonymous_max_inflight
                .is_some_and(|n| !(1..=64).contains(&n) || n > self.max_inflight)
            || (self.http2_keepalive_timeout_ms.is_some()
                && self.http2_keepalive_interval_ms == Some(0))
            || self
                .http2_keepalive_interval_ms
                .is_some_and(|v| v != 0 && !(1_000..=300_000).contains(&v))
            || self
                .http2_keepalive_timeout_ms
                .is_some_and(|v| !(1_000..=60_000).contains(&v))
            || self.explicit_keepalive_misses_deadline()
            || !(60..=86_400).contains(&self.version_max_age_seconds)
        {
            return Err(AppError::Config(
                "upstream request policy exceeds supported bounds",
            ));
        }
        Ok(())
    }
    /// HTTP/2 keepalive (PING interval, acknowledgement timeout) for the game connection pool.
    /// Derived values sum to at most 3/4 of `timeout_ms`, so a dead connection fails a call
    /// before its deadline; they stay off below a 1 s acknowledgement (`timeout_ms` < 4000)
    /// unless a key is set, which keeps 1.2.x tight-deadline configurations unchanged.
    pub(crate) fn http2_keepalive(&self) -> Option<(Duration, Duration)> {
        if self.http2_keepalive_interval_ms == Some(0) {
            return None;
        }
        let interval = self
            .http2_keepalive_interval_ms
            .unwrap_or((self.timeout_ms / 2).min(10_000));
        let ack = self
            .http2_keepalive_timeout_ms
            .unwrap_or((self.timeout_ms / 4).min(5_000));
        let explicit =
            self.http2_keepalive_interval_ms.is_some() || self.http2_keepalive_timeout_ms.is_some();
        if !explicit && ack < 1_000 {
            return None;
        }
        Some((Duration::from_millis(interval), Duration::from_millis(ack)))
    }
    /// Explicit keepalive values must detect a dead connection before the logical deadline.
    fn explicit_keepalive_misses_deadline(&self) -> bool {
        let explicit =
            self.http2_keepalive_interval_ms.is_some() || self.http2_keepalive_timeout_ms.is_some();
        explicit
            && self.http2_keepalive().is_some_and(|(interval, ack)| {
                (interval + ack).as_millis() >= u128::from(self.timeout_ms)
            })
    }
    /// Anonymous call slots used while `session_lock` is true.
    pub(crate) fn anonymous_slots(&self) -> usize {
        self.anonymous_max_inflight
            .unwrap_or(4)
            .min(self.max_inflight)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceSnapshotConfig {
    /// `none` (anonymous) or `basic`, validated like `master_update.cdn_authorization`.
    #[serde(default)]
    pub cdn_authorization: CdnAuthorization,
    /// Required for `basic`; must be absent for `none`.
    #[serde(default)]
    pub username_env: Option<String>,
    /// Reuse a fetched catalog `.hash` for the same root and resource version for this long.
    #[serde(default = "default_catalog_hash_ttl")]
    pub catalog_hash_ttl_seconds: u64,
    /// Connect/request timeouts, attempts and optional proxy for the `.hash` request.
    #[serde(default)]
    pub network: Network,
}
fn default_catalog_hash_ttl() -> u64 {
    60
}
impl ResourceSnapshotConfig {
    /// `credential` says whether the default CDN root has one.
    fn validate(&self, family: Family, credential: bool) -> Result<(), AppError> {
        if !family.builds_snapshots_from_catalog() {
            return Err(AppError::Config(
                "resource_snapshot is only for HK/EN/KR; JP resource snapshots come from x-asset-version",
            ));
        }
        self.network
            .validate()
            .map_err(|_| AppError::Config("invalid resource snapshot network configuration"))?;
        if !(10..=300).contains(&self.catalog_hash_ttl_seconds) {
            return Err(AppError::Config(
                "resource_snapshot.catalog_hash_ttl_seconds must be 10..300",
            ));
        }
        let valid = match self.cdn_authorization {
            CdnAuthorization::Basic => {
                self.username_env.as_ref().is_some_and(|s| !s.is_empty()) && credential
            }
            CdnAuthorization::None => self.username_env.is_none() && !credential,
        };
        if !valid {
            return Err(AppError::Config(
                "resource CDN authorization: basic needs username_env and a credential for the default CDN; none needs neither",
            ));
        }
        Ok(())
    }
}
