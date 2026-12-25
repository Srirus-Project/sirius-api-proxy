//! The accounts of a region: loading them, choosing one for a call and their status.
use super::{
    account::{Account, Lease},
    credentials::{unusable, Credentials},
    global::LoginStatus,
};
use crate::{
    settings::{AccountConfig, GameSettings, PoolPolicy},
    verdict::AccountState,
};
use serde::Serialize;
use sirius_core::error::AppError;
use sirius_global_sdk::{OriginPolicy, SdkSessions};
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
    /// Global only.
    #[serde(flatten)]
    login: Option<LoginStatus>,
}
pub(crate) struct Pool {
    entries: Vec<Arc<Account>>,
    next: usize,
    generation: u64,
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
        settings.validate_accounts(origins)?;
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
            let credentials = Credentials::load(c, settings, sessions)?;
            if !ids.insert(credentials.identity().to_owned()) {
                return Err(unusable());
            }
            loaded.push(Arc::new(Account::new(
                c.name.clone(),
                settings.region,
                credentials,
            )));
        }
        Ok(Self {
            entries: loaded,
            next: 0,
            generation,
        })
    }
    /// Takes over from the pool that this one replaces what a reload must not undo, for accounts
    /// of the same name: see [`GlobalAccount::inherit`](super::GlobalAccount::inherit).
    /// Health and errors begin anew. No call may use the previous pool any more.
    pub(super) fn inherit(&self, previous: &Pool) {
        for account in &self.entries {
            if let Some(old) = previous.find(&account.name) {
                account.inherit(&old);
            }
        }
    }
    /// Counts the pools of the region, this one included.
    pub(super) fn generation(&self) -> u64 {
        self.generation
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
    /// What each account can do now.
    pub(crate) fn states(&self) -> Vec<AccountState> {
        let now = Instant::now();
        self.entries.iter().map(|a| a.state(now)).collect()
    }
    pub fn status(&self) -> Vec<AccountStatus> {
        let now = Instant::now();
        self.entries
            .iter()
            .map(|a| {
                let h = a.health();
                let login = a.login_status(now).map(|mut login| {
                    if let Some(suspension) = h.suspension(now) {
                        login.session_state = suspension.name();
                    }
                    login
                });
                AccountStatus {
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
                    login,
                }
            })
            .collect()
    }
}
