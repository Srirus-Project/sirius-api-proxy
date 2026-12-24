//! What the client of one game region is built from.
mod accounts;
mod login;
mod resource_snapshot;
mod upstream;

pub use accounts::{AccountConfig, PoolPolicy};
pub use login::LoginConfig;
pub use resource_snapshot::ResourceSnapshotConfig;
pub use upstream::UpstreamConfig;

use accounts::GLOBAL_ONLY_SDK;
use sirius_core::{
    error::AppError,
    family::Family,
    names::cdn_root,
    problems::{collect, Problems},
    region::{Platform, Region},
};
use sirius_global_sdk::OriginPolicy;
use sirius_protocol::{ProtocolBundle, ProtocolError};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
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
        self.check_accounts(problems, origins);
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
    /// The accounts alone, for a reload of them.
    pub(crate) fn validate_accounts(&self, origins: OriginPolicy) -> Result<(), AppError> {
        Ok(collect(|problems| self.check_accounts(problems, origins))?)
    }
    /// Which accounts the region may have. `origins` limits `global_login.sdk_origin`; everything
    /// but the test constructors passes [`OriginPolicy::Official`].
    fn check_accounts(&self, problems: &mut Problems, origins: OriginPolicy) {
        let accounts = &self.accounts;
        problems.unless(
            accounts.len() <= 64,
            "accounts",
            "must have at most 64 entries",
        );
        problems.within("account_pool", |problems| self.account_pool.check(problems));
        let global = self.region.family().logs_in_through_sdk();
        for (setting, name) in [
            ("player_id_env", &self.player_id_env),
            ("player_credential_env", &self.player_credential_env),
        ] {
            if name.is_some() {
                problems.unless(accounts.is_empty(), setting, "must be absent with accounts");
                problems.unless(!global, setting, GLOBAL_ONLY_SDK);
            }
        }
        let mut names = HashSet::new();
        problems.each("accounts", accounts, |problems, account| {
            problems.identifier("name", &account.name);
            problems.unless(names.insert(&account.name), "name", "must be unique");
            account.check(problems, global);
        });
        if let Some(login) = &self.global_login {
            problems.unless(global, "global_login", "is only for HK/EN/KR");
            problems.within("global_login", |problems| login.check(problems, origins));
        }
        if global && !accounts.is_empty() {
            problems.unless(
                self.global_login.is_some(),
                "global_login",
                "is needed by HK/EN/KR accounts",
            );
            // PlayerLogin rotates the credential: logins and calls must be serialized per account.
            problems.unless(
                self.session_lock,
                "session_lock",
                "must be true with HK/EN/KR accounts",
            );
        }
    }
    /// The `global_login` section, for a region with Global accounts.
    pub(crate) fn required_login(&self) -> Result<&LoginConfig, AppError> {
        self.global_login.as_ref().ok_or(AppError::Config(
            "HK/EN/KR accounts require a global_login section",
        ))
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

/// An HTTPS origin: no path, query, fragment or user information and no trailing slash.
fn https_root(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && u.path() == "/"
            && !value.ends_with('/')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_endpoint_is_an_https_origin_without_a_trailing_slash() {
        for origin in ["https://api.example", "https://api.example:8443"] {
            assert!(https_root(origin), "{origin}");
        }
        for bad in [
            "",
            "api.example",
            "http://api.example",
            "https://api.example/",
            "https://api.example/prod/en_fixture",
            "https://user@api.example",
            "https://user:password@api.example",
            "https://api.example?token=x",
            "https://api.example#x",
        ] {
            assert!(!https_root(bad), "{bad}");
        }
    }
}
