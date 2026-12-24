//! One account: whether it may be used, who uses it, and what the outcome of a call does to it.
use super::{
    credentials::{Auth, Credentials},
    health::{Health, Suspension, Verdict},
    Charge, PoolPolicy,
};
use crate::{
    login::{GlobalAccount, LoginStatus},
    metrics,
};
use sirius_core::{error::AppError, region::Region};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Instant,
};

/// What an account can do for the next call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccountState {
    Ready,
    /// It has no game session. The call logs in first.
    LoginNeeded,
    Suspended(Suspension),
}
pub(crate) struct Account {
    pub name: String,
    region: Region,
    credentials: Credentials,
    /// See [`SessionGuard`].
    session: tokio::sync::Mutex<()>,
    active: AtomicUsize,
    health: Mutex<Health>,
}
pub(crate) struct Lease {
    pub account: Arc<Account>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.account.active.fetch_sub(1, Ordering::Relaxed);
    }
}
/// Proof that the session lock of the account is held. Only [`Account::lock_session`] makes one, so
/// what asks for it cannot run beside another call of the account. A PlayerLogin does: a second one
/// at the same time would replace the credential that the first has just obtained.
pub(crate) struct SessionGuard<'a> {
    account: &'a Account,
    _held: tokio::sync::MutexGuard<'a, ()>,
}
impl<'a> SessionGuard<'a> {
    pub(crate) fn account(&self) -> &'a Account {
        self.account
    }
}
impl Account {
    pub(super) fn new(name: String, region: Region, credentials: Credentials) -> Self {
        Self {
            name,
            region,
            credentials,
            session: tokio::sync::Mutex::new(()),
            active: AtomicUsize::new(0),
            health: Mutex::new(Health::default()),
        }
    }
    /// Counts one more active call, until the lease is dropped.
    pub(super) fn lease(self: Arc<Self>) -> Lease {
        self.active.fetch_add(1, Ordering::Relaxed);
        Lease { account: self }
    }
    pub(super) fn active_calls(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }
    pub(crate) async fn lock_session(&self) -> SessionGuard<'_> {
        SessionGuard {
            account: self,
            _held: self.session.lock().await,
        }
    }
    pub fn available(&self) -> bool {
        self.health().suspension(Instant::now()).is_none()
    }
    pub(super) fn state(&self, now: Instant) -> AccountState {
        match self.health().suspension(now) {
            Some(suspension) => AccountState::Suspended(suspension),
            None if self.auth().is_some() => AccountState::Ready,
            None => AccountState::LoginNeeded,
        }
    }
    /// The identity of an account that logs in. Only [`crate::login`] can do something with it.
    pub(crate) fn global(&self) -> Option<&GlobalAccount> {
        self.credentials.global()
    }
    /// The player to call as, unless the account has to log in first.
    pub(crate) fn auth(&self) -> Option<Auth> {
        self.credentials.auth(&self.name)
    }
    /// Stable, non-rotating account scope for response cache keys: JP static identity, or the
    /// Global account name and SDK uid (never the rotating game credential).
    pub(crate) fn cache_scope(&self) -> Result<Vec<u8>, AppError> {
        self.credentials.cache_scope(&self.name)
    }
    pub(super) fn login_status(&self, now: Instant) -> Option<LoginStatus> {
        self.credentials.login_status(now)
    }
    /// See [`super::Pool::inherit`].
    pub(super) fn inherit(&self, previous: &Self) {
        let disabled = previous.is_disabled();
        self.credentials.inherit(&previous.credentials, disabled);
    }
    pub(super) fn health(&self) -> MutexGuard<'_, Health> {
        self.health.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn is_disabled(&self) -> bool {
        self.health().disabled
    }
    pub(crate) fn disable(&self) {
        self.change(|health| health.disabled = true);
    }
    pub(crate) fn cool_down(&self, until: Instant) {
        self.change(|health| health.cool_down(until));
    }
    /// See [`Health::revoke_path_failures`].
    pub(crate) fn revoke_path_failures(&self, streak: u64, policy: &PoolPolicy) {
        self.change(|health| health.revoke_path_failures(streak, policy));
    }
    /// Applies the outcome of a login or a call: its error, if it failed, and the
    /// `x-sirius-error-code` of the answer. `charge` decides who pays for a path-class fault.
    pub(crate) fn report(
        &self,
        error: Option<&AppError>,
        code: Option<&str>,
        policy: &PoolPolicy,
        charge: Charge,
    ) {
        let verdict: Verdict = self.credentials.judge(error, code, policy);
        self.change(|health| health.apply(verdict, policy, charge));
    }
    /// Every change of the health, so that the metrics count each suspension once.
    fn change(&self, change: impl FnOnce(&mut Health)) {
        let now = Instant::now();
        let (before, after) = {
            let mut health = self.health();
            let before = health.suspension(now);
            change(&mut health);
            (before, health.suspension(now))
        };
        if let Some(suspension) = after.filter(|_| after != before) {
            metrics::suspended(self.region, suspension);
        }
    }
}
