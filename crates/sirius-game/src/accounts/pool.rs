//! The accounts of a region: loading them, choosing one for a call and their status.
use super::{
    account::{Account, Credentials, Lease, Source},
    validate, AccountConfig, PoolPolicy,
};
use crate::{login::GlobalAccount, rpc::header_value, settings::GameSettings};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sirius_core::{error::AppError, files::read_private_file, secret::secret};
use sirius_global_sdk::{Identity, OriginPolicy, SdkSessions};
#[cfg(test)]
use std::time::Duration;
use std::{collections::HashSet, sync::Arc, time::Instant};

#[derive(Serialize)]
pub(crate) struct AccountStatus {
    name: String,
    active_calls: usize,
    consecutive_failures: u32,
    cooldown_remaining_seconds: u64,
    disabled: bool,
    /// Global only: `none`, `active`, `relogin_pending`, `cooling` or `disabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    session_state: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_login_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    logins_24h: Option<usize>,
    /// Global only: last application or SDK error class (`[A-Z0-9_]`), never text.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error_code: Option<String>,
    /// Global only: the SDK's numeric code when `last_error_code` is `SDK_REFUSED`.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_sdk_code: Option<i64>,
    /// Global only: the identity's SDK session, shared by every region: `none`, `valid`,
    /// `stale`, `expired` or `refused`.
    #[serde(skip_serializing_if = "Option::is_none")]
    sdk_session: Option<&'static str>,
    /// Global only: the identity's last successful `cache.login`. The SDK `access_key` lapses
    /// 30 days after it; `global_login.sdk_keepalive_seconds` revalidates before that.
    #[serde(skip_serializing_if = "Option::is_none")]
    sdk_validated_at: Option<DateTime<Utc>>,
}
pub(crate) struct Pool {
    entries: Vec<Arc<Account>>,
    next: usize,
    pub generation: u64,
}

impl Pool {
    /// Loads with memory-only SDK sessions of its own.
    #[cfg(test)]
    pub fn load(settings: &GameSettings, generation: u64) -> Result<Self, AppError> {
        Self::load_with(
            settings,
            generation,
            &*SdkSessions::open(None)?,
            OriginPolicy::Loopback,
        )
    }
    /// Loads with the deployment's shared SDK sessions.
    pub(crate) fn load_with(
        settings: &GameSettings,
        generation: u64,
        sessions: &SdkSessions,
        origins: OriginPolicy,
    ) -> Result<Self, AppError> {
        validate(settings, origins)?;
        let legacy;
        let entries = if settings.accounts.is_empty() {
            legacy = match (&settings.player_id_env, &settings.player_credential_env) {
                (Some(id), Some(key)) => vec![AccountConfig {
                    name: "default".into(),
                    player_id_env: Some(id.clone()),
                    credential_env: Some(key.clone()),
                    credentials_file: None,
                    global_identity_file: None,
                }],
                (None, None) => vec![],
                _ => return Err(AppError::Config("both account references required")),
            };
            &legacy
        } else {
            &settings.accounts
        };
        let mut ids = HashSet::new();
        let mut loaded = Vec::new();
        for c in entries {
            let source = if let Some(path) = &c.global_identity_file {
                let identity = Identity::load(path)?;
                // One SDK identity has exactly one player per server: aliases would log each
                // other out (CONCURRENT_DEVICE) and acquire independent locks.
                if !ids.insert(format!("global:{}", identity.sdk.uid)) {
                    return Err(AppError::Config("invalid or duplicate account identity"));
                }
                Source::Global(Box::new(GlobalAccount::new(
                    identity,
                    settings.region,
                    sessions,
                )))
            } else {
                let credentials = if let Some(path) = &c.credentials_file {
                    let bytes = read_private_file(
                        path,
                        16384,
                        "account credentials file unavailable",
                        "invalid account credentials file",
                        "account credentials file must be private to its owner",
                    )?;
                    serde_json::from_slice::<Credentials>(&bytes)
                        .map_err(|_| AppError::Config("invalid account credentials file"))?
                } else {
                    Credentials {
                        player_id: secret(
                            c.player_id_env
                                .as_deref()
                                .ok_or(AppError::AccountUnavailable)?,
                        )?,
                        credential: secret(
                            c.credential_env
                                .as_deref()
                                .ok_or(AppError::AccountUnavailable)?,
                        )?,
                    }
                };
                if [&credentials.player_id, &credentials.credential]
                    .iter()
                    .any(|v| !header_value(v))
                    || !ids.insert(format!("static:{}", credentials.player_id))
                {
                    return Err(AppError::Config("invalid or duplicate account identity"));
                }
                Source::Static(credentials)
            };
            loaded.push(Arc::new(Account::new(c.name.clone(), source)));
        }
        Ok(Self {
            entries: loaded,
            next: 0,
            generation,
        })
    }
    /// Keep Global login history (rate limits) across a reload for the same account name and
    /// SDK identity, so reloading cannot bypass the login interval or daily cap. Sessions,
    /// health and error state are not carried over.
    pub(crate) fn inherit_login_history(&self, previous: &Pool) {
        for account in &self.entries {
            let Some(new) = account.global() else {
                continue;
            };
            let Some(old) = previous
                .entries
                .iter()
                .find(|a| a.name == account.name)
                .and_then(|a| a.global())
                .filter(|old| old.identity.sdk.uid == new.identity.sdk.uid)
            else {
                continue;
            };
            let old = old.state();
            let mut state = new.state();
            state.attempts = old.attempts.clone();
            state.concurrent_device = old.concurrent_device.clone();
            state.last_login_at = old.last_login_at;
        }
    }
    /// Applies [`Account::revoke_path_failures`] to every account.
    pub(crate) fn revoke_path_failures(&self, streak: u64, policy: &PoolPolicy) {
        for account in &self.entries {
            account.revoke_path_failures(streak, policy);
        }
    }
    /// Every account of the pool, in configuration order.
    pub(crate) fn all(&self) -> Vec<Arc<Account>> {
        self.entries.clone()
    }
    pub(crate) fn find(&self, name: &str) -> Option<Arc<Account>> {
        self.entries.iter().find(|a| a.name == name).cloned()
    }
    /// The available account a public call would lease next: rotation from `next`, fewest
    /// active calls first.
    fn public_index(&self) -> Option<usize> {
        (0..self.entries.len())
            .map(|offset| (self.next + offset) % self.entries.len())
            .filter(|&i| self.entries[i].available())
            .min_by_key(|&i| self.entries[i].active_calls())
    }
    /// The account `select(None, false)` would lease right now, without leasing it: neither
    /// the rotation nor the active count moves.
    pub(crate) fn peek_public(&self) -> Option<Arc<Account>> {
        self.public_index().map(|i| self.entries[i].clone())
    }
    /// Every account in rotation order, whatever its health.
    pub(crate) fn rotation(&self) -> Vec<Arc<Account>> {
        (0..self.entries.len())
            .map(|offset| self.entries[(self.next + offset) % self.entries.len()].clone())
            .collect()
    }
    #[cfg(test)]
    pub(crate) fn cool_down_all_for_test(&self, duration: Duration) {
        for account in &self.entries {
            account.cool_down(Instant::now() + duration);
        }
    }
    pub fn select(&mut self, name: Option<&str>, private: bool) -> Result<Lease, AppError> {
        let index = if let Some(name) = name {
            self.entries
                .iter()
                .position(|a| a.name == name)
                .ok_or(AppError::NotFound)?
        } else if private {
            0
        } else {
            self.public_index().ok_or(AppError::AccountUnavailable)?
        };
        let account = self
            .entries
            .get(index)
            .filter(|a| a.available())
            .ok_or(AppError::AccountUnavailable)?
            .clone();
        self.next = (index + 1) % self.entries.len();
        Ok(account.lease())
    }
    pub fn status(&self) -> Vec<AccountStatus> {
        let now = Instant::now();
        self.entries
            .iter()
            .map(|a| {
                let h = a.health();
                let cooling = h.cooldown_until().is_some_and(|t| t > now);
                let mut status = AccountStatus {
                    name: a.name.clone(),
                    active_calls: a.active_calls(),
                    consecutive_failures: h.failures,
                    cooldown_remaining_seconds: h
                        .cooldown_until()
                        .map(|t| {
                            let remaining = t.saturating_duration_since(now);
                            remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
                        })
                        .unwrap_or(0),
                    disabled: h.disabled,
                    session_state: None,
                    last_login_at: None,
                    logins_24h: None,
                    last_error_code: None,
                    last_sdk_code: None,
                    sdk_session: None,
                    sdk_validated_at: None,
                };
                if let Some(g) = a.global() {
                    let mut s = g.state();
                    s.prune(now);
                    status.session_state = Some(if h.disabled {
                        "disabled"
                    } else if cooling {
                        "cooling"
                    } else if s.session.is_some() {
                        "active"
                    } else if s.last_login_at.is_some() || !s.attempts.is_empty() {
                        "relogin_pending"
                    } else {
                        "none"
                    });
                    status.last_login_at = s.last_login_at;
                    status.logins_24h = Some(s.attempts.len());
                    status.last_error_code = s.last_error_code.clone();
                    status.last_sdk_code = s.last_sdk_code;
                    status.sdk_session = Some(g.sdk.label(Utc::now()));
                    status.sdk_validated_at = g.sdk.validated_at();
                }
                status
            })
            .collect()
    }
}
