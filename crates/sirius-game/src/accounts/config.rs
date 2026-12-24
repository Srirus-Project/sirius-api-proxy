//! The `accounts` and `account_pool` sections, and which accounts a region may have.
use crate::settings::GameSettings;
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, Problems},
};
use sirius_global_sdk::OriginPolicy;
use std::{collections::HashSet, path::PathBuf};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountConfig {
    pub name: String,
    pub player_id_env: Option<String>,
    pub credential_env: Option<String>,
    pub credentials_file: Option<PathBuf>,
    /// HK/EN/KR only: private SDK identity file (see docs/ACCOUNTS.md#global-accounts).
    #[serde(default)]
    pub global_identity_file: Option<PathBuf>,
}
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PoolPolicy {
    pub failure_threshold: u32,
    pub cooldown_seconds: u64,
}
impl Default for PoolPolicy {
    fn default() -> Self {
        Self {
            failure_threshold: 2,
            cooldown_seconds: 30,
        }
    }
}
impl AccountConfig {
    /// `global` says whether the region logs in through the SDK.
    fn check(&self, problems: &mut Problems, global: bool) {
        let given = |path: &Option<PathBuf>| path.is_some();
        let fixed = [
            self.player_id_env.is_some(),
            self.credential_env.is_some(),
            given(&self.credentials_file),
        ];
        if global {
            problems.unless(!fixed.contains(&true), "", GLOBAL_ONLY_SDK);
            problems.unless(
                self.global_identity_file.is_some(),
                "global_identity_file",
                "is needed by HK/EN/KR accounts",
            );
        } else {
            problems.unless(
                self.global_identity_file.is_none(),
                "global_identity_file",
                "is only for HK/EN/KR accounts",
            );
            problems.unless(
                matches!(fixed, [true, true, false] | [false, false, true]),
                "",
                "needs either player_id_env and credential_env, or credentials_file",
            );
        }
        for (setting, name) in [
            ("player_id_env", &self.player_id_env),
            ("credential_env", &self.credential_env),
        ] {
            if let Some(name) = name {
                problems.present(setting, name);
            }
        }
        for (setting, path) in [
            ("credentials_file", &self.credentials_file),
            ("global_identity_file", &self.global_identity_file),
        ] {
            let empty = path.as_ref().is_some_and(|p| p.as_os_str().is_empty());
            problems.unless(!empty, setting, "must not be empty");
        }
    }
}
const GLOBAL_ONLY_SDK: &str =
    "HK/EN/KR accounts log in through global_identity_file; static game credentials are JP only";

pub(crate) fn validate(settings: &GameSettings, origins: OriginPolicy) -> Result<(), AppError> {
    Ok(collect(|problems| check(problems, settings, origins))?)
}
/// `origins` limits `global_login.sdk_origin`; everything but the test constructors passes
/// [`OriginPolicy::Official`].
pub(crate) fn check(problems: &mut Problems, settings: &GameSettings, origins: OriginPolicy) {
    let accounts = &settings.accounts;
    problems.unless(
        accounts.len() <= 64,
        "accounts",
        "must have at most 64 entries",
    );
    problems.within("account_pool", |problems| {
        let pool = &settings.account_pool;
        problems.range("failure_threshold", pool.failure_threshold, 1..=100);
        problems.range("cooldown_seconds", pool.cooldown_seconds, 1..=3600);
    });
    let global = settings.region.family().logs_in_through_sdk();
    for (setting, name) in [
        ("player_id_env", &settings.player_id_env),
        ("player_credential_env", &settings.player_credential_env),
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
    if let Some(login) = &settings.global_login {
        problems.unless(global, "global_login", "is only for HK/EN/KR");
        problems.within("global_login", |problems| login.check(problems, origins));
    }
    if global && !accounts.is_empty() {
        problems.unless(
            settings.global_login.is_some(),
            "global_login",
            "is needed by HK/EN/KR accounts",
        );
        // PlayerLogin rotates the credential: logins and calls must be serialized per account.
        problems.unless(
            settings.session_lock,
            "session_lock",
            "must be true with HK/EN/KR accounts",
        );
    }
}
