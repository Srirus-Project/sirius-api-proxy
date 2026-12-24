//! The `accounts` and `account_pool` sections, and which accounts a region may have.
use crate::settings::GameSettings;
use serde::Deserialize;
use sirius_core::error::AppError;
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
/// `origins` limits `global_login.sdk_origin`; everything but the test constructors passes
/// [`OriginPolicy::Official`].
pub(crate) fn validate(settings: &GameSettings, origins: OriginPolicy) -> Result<(), AppError> {
    if settings.accounts.len() > 64
        || !(1..=100).contains(&settings.account_pool.failure_threshold)
        || !(1..=3600).contains(&settings.account_pool.cooldown_seconds)
    {
        return Err(AppError::Config("invalid account pool bounds"));
    }
    if !settings.accounts.is_empty()
        && (settings.player_id_env.is_some() || settings.player_credential_env.is_some())
    {
        return Err(AppError::Config(
            "accounts and legacy account references are mutually exclusive",
        ));
    }
    let global = settings.region.family().logs_in_through_sdk();
    if global && (settings.player_id_env.is_some() || settings.player_credential_env.is_some()) {
        return Err(AppError::Config(
            "HK/EN/KR accounts require global_identity_file; static game credentials are JP only",
        ));
    }
    let mut names = HashSet::new();
    for c in &settings.accounts {
        if c.name.is_empty()
            || c.name.len() > 64
            || !c
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || !names.insert(&c.name)
        {
            return Err(AppError::Config(
                "account names must be unique safe identifiers",
            ));
        }
        match (
            &c.player_id_env,
            &c.credential_env,
            &c.credentials_file,
            &c.global_identity_file,
        ) {
            (Some(id), Some(key), None, None) if !id.is_empty() && !key.is_empty() && !global => {}
            (None, None, Some(path), None) if !path.as_os_str().is_empty() && !global => {}
            (None, None, None, Some(path)) if !path.as_os_str().is_empty() && global => {}
            (None, None, None, Some(_)) if !global => {
                return Err(AppError::Config(
                    "global_identity_file is only for HK/EN/KR accounts",
                ))
            }
            (_, _, _, None) if global => {
                return Err(AppError::Config(
                    "HK/EN/KR accounts require global_identity_file; static game credentials are JP only",
                ))
            }
            _ => {
                return Err(AppError::Config(
                    "each account requires paired environment references or one credentials file",
                ))
            }
        }
    }
    if let Some(login) = &settings.global_login {
        if !global {
            return Err(AppError::Config("global_login is only for HK/EN/KR"));
        }
        login.validate(origins)?;
    }
    if global && !settings.accounts.is_empty() {
        if settings.global_login.is_none() {
            return Err(AppError::Config(
                "HK/EN/KR accounts require a global_login section",
            ));
        }
        // PlayerLogin rotates the credential: logins and calls must be serialized per account.
        if !settings.session_lock {
            return Err(AppError::Config(
                "HK/EN/KR accounts require session_lock: true",
            ));
        }
    }
    Ok(())
}
