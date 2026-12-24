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
    problems::{collect, Problems},
    region::{Platform, Region},
};
use sirius_global_sdk::OriginPolicy;
use sirius_net::{authorization::CdnAuthorization, download::Network, proxy::proxy_uri};
use sirius_protocol::{ProtocolBundle, ProtocolError};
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
        Ok(collect(|problems| {
            self.check_accounts_and_calls(problems, origins);
            self.check_services(problems);
        })?)
    }
    /// The first half of [`Self::validate`]: whether the region is operational, and how it logs
    /// in and calls. A configuration checks its Master updater before the second half.
    pub fn check_accounts_and_calls(&self, problems: &mut Problems, origins: OriginPolicy) {
        accounts::check(problems, self, origins);
        problems.within("upstream", |problems| self.upstream.check(problems));
        problems.within("response_cache", |problems| {
            self.response_cache.check(problems);
        });
        problems.unless(
            self.region != Region::Cn,
            "region",
            "cn is reserved; no verified endpoint or protocol is available",
        );
    }
    /// The second half of [`Self::validate`]: the addresses and what is asked of them.
    pub fn check_services(&self, problems: &mut Problems) {
        let credential = self.cdn_credential_env.contains_key(&self.default_cdn_root);
        if let Some(snapshot) = &self.resource_snapshot {
            problems.within("resource_snapshot", |problems| {
                snapshot.check(problems, self.region.family(), credential);
            });
        }
        self.check_address(problems, "endpoint", &self.endpoint, https_root, ENDPOINT);
        self.check_address(
            problems,
            "default_cdn_root",
            &self.default_cdn_root,
            cdn_root,
            CDN_ROOT,
        );
        for root in self.cdn_credential_env.keys() {
            self.check_address(problems, "cdn_credential_env", root, cdn_root, CDN_ROOTS);
        }
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
        problems.unless(
            !self.environment.is_empty() && self.environment.bytes().all(plain),
            "environment",
            "must have letters, digits and hyphens only",
        );
        problems.unless(
            semver::Version::parse(&self.client_version).is_ok(),
            "client_version",
            "must be a version such as 1.2.3",
        );
        for (setting, name, other) in [
            (
                "player_id_env",
                &self.player_id_env,
                &self.player_credential_env,
            ),
            (
                "player_credential_env",
                &self.player_credential_env,
                &self.player_id_env,
            ),
        ] {
            problems.unless(
                name.is_some() || other.is_none(),
                setting,
                "is needed: the ID and the credential of the account belong together",
            );
        }
        // JP CDN access always needs its credential. Global credential references are optional:
        // no Global CDN credential is verified, and anonymous Master access is explicit in
        // `master_update`.
        problems.unless(
            self.region != Region::Jp || credential,
            "cdn_credential_env",
            "needs an entry for default_cdn_root",
        );
    }
    /// An address that is none at all has the wrong form; one of another region is refused too.
    fn check_address(
        &self,
        problems: &mut Problems,
        setting: &str,
        address: &str,
        well_formed: fn(&str) -> bool,
        form: &'static str,
    ) {
        problems.unless(well_formed(address), setting, form);
        if let Ok(url) = url::Url::parse(address) {
            let host = url.host_str().unwrap_or("");
            problems.unless(
                self.region.matches_known_service(host, url.path()),
                setting,
                "must not be a known service of another region",
            );
        }
    }
    /// Why the protocol bundle of this region cannot be used, once a client was refused for it.
    /// The client itself only tells that it was.
    pub fn protocol_fault(&self) -> Option<ProtocolError> {
        let family = self.region.family();
        let loaded = ProtocolBundle::load(&self.protocol_directory);
        loaded.and_then(|bundle| bundle.expect_family(family)).err()
    }
}
const ENDPOINT: &str = "must be an HTTPS origin";
const CDN_ROOT: &str = "must be a safe HTTPS base URL without a trailing slash";
const CDN_ROOTS: &str = "every key must be a safe HTTPS base URL without a trailing slash";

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
        Ok(collect(|problems| self.check(problems))?)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.range("connect_timeout_ms", self.connect_timeout_ms, 100..=300_000);
        for (setting, name) in [
            ("proxy_url_env", &self.proxy_url_env),
            ("proxy_authorization_env", &self.proxy_authorization_env),
        ] {
            if let Some(name) = name {
                problems.present(setting, name);
            }
        }
        problems.unless(
            self.proxy_url_env.is_some() || self.proxy_authorization_env.is_none(),
            "proxy_authorization_env",
            "needs proxy_url_env",
        );
        problems.range("timeout_ms", self.timeout_ms, 100..=300_000);
        problems.range(
            "max_response_bytes",
            self.max_response_bytes,
            1024..=128 * 1024 * 1024,
        );
        problems.range("max_inflight", self.max_inflight, 1..=4096);
        problems.range("anonymous_attempts", self.anonymous_attempts, 1..=5);
        problems.range("retry_delay_ms", self.retry_delay_ms, 1..=10_000);
        if let Some(calls) = self.anonymous_max_inflight {
            problems.range("anonymous_max_inflight", calls, 1..=64);
            problems.unless(
                calls <= self.max_inflight,
                "anonymous_max_inflight",
                "must not exceed max_inflight",
            );
        }
        self.check_keepalive(problems);
        problems.range(
            "version_max_age_seconds",
            self.version_max_age_seconds,
            60..=86_400,
        );
    }
    /// Reports variables of the proxy that the transport cannot use.
    pub fn check_environment(&self, problems: &mut Problems) {
        if let Some(name) = &self.proxy_url_env {
            let address = problems.secret("proxy_url_env", name);
            problems.holds(
                address.is_none_or(|address| proxy_uri(&address).is_ok()),
                "proxy_url_env",
                name,
                "must hold an HTTP or HTTPS origin without credentials",
            );
        }
        if let Some(name) = &self.proxy_authorization_env {
            let header = problems.secret("proxy_authorization_env", name);
            problems.holds(
                header.is_none_or(|header| header.len() <= 4096),
                "proxy_authorization_env",
                name,
                "must hold at most 4096 bytes",
            );
        }
    }
    fn check_keepalive(&self, problems: &mut Problems) {
        let interval = self.http2_keepalive_interval_ms;
        problems.unless(
            interval.is_none_or(|v| v == 0 || (1_000..=300_000).contains(&v)),
            "http2_keepalive_interval_ms",
            "must be 0 or 1000 to 300000",
        );
        if let Some(timeout) = self.http2_keepalive_timeout_ms {
            problems.range("http2_keepalive_timeout_ms", timeout, 1_000..=60_000);
            problems.unless(
                interval != Some(0),
                "http2_keepalive_timeout_ms",
                "must be absent when http2_keepalive_interval_ms is 0",
            );
        }
        let both_and_deadline = "together with http2_keepalive_timeout_ms must be less than \
                                 timeout_ms, or the deadline of a call comes first";
        problems.unless(
            !self.explicit_keepalive_misses_deadline(),
            "http2_keepalive_interval_ms",
            both_and_deadline,
        );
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
    fn check(&self, problems: &mut Problems, family: Family, credential: bool) {
        problems.unless(
            family.builds_snapshots_from_catalog(),
            "",
            "is only for HK/EN/KR; JP resource snapshots come from x-asset-version",
        );
        problems.within("network", |problems| self.network.check(problems));
        problems.range(
            "catalog_hash_ttl_seconds",
            self.catalog_hash_ttl_seconds,
            10..=300,
        );
        let (user, access) = match self.cdn_authorization {
            CdnAuthorization::Basic => (
                self.username_env.as_ref().is_some_and(|s| !s.is_empty()),
                credential,
            ),
            CdnAuthorization::None => (self.username_env.is_none(), !credential),
        };
        problems.unless(
            user,
            "username_env",
            "is needed for basic authorization and must be absent without one",
        );
        problems.unless(
            access,
            "cdn_authorization",
            "basic needs an entry of cdn_credential_env for the default CDN; none needs that there \
             is no such entry",
        );
    }
}
