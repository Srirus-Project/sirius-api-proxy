//! One account: where its credential comes from, whether it may be used, and what the outcome of a
//! call does to it.
use super::{health::Health, Charge, PoolPolicy};
use crate::login::{GlobalAccount, LoginConfig};
use serde::Deserialize;
use serde_json::Value;
use sirius_core::{error::AppError, rpc::version_signal};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Credentials {
    pub(super) player_id: String,
    pub(super) credential: String,
}
pub(super) enum Source {
    Static(Credentials),
    Global(Box<GlobalAccount>),
}
pub(crate) struct Account {
    pub name: String,
    source: Source,
    pub lock: tokio::sync::Mutex<()>,
    active: AtomicUsize,
    health: Mutex<Health>,
}
/// Game headers for one authenticated call. Built per call; never stored or logged.
pub(crate) struct Auth {
    /// Configured account name (not a secret): the source of path-health attribution.
    pub account: String,
    pub player_id: String,
    pub credential: String,
    /// Global only: the SDK uid sent as `x-player-bid`.
    pub bid: Option<String>,
}
pub(crate) struct Lease {
    pub account: Arc<Account>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.account.active.fetch_sub(1, Ordering::Relaxed);
    }
}
impl Account {
    pub(super) fn new(name: String, source: Source) -> Self {
        Self {
            name,
            source,
            lock: tokio::sync::Mutex::new(()),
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
    pub fn available(&self) -> bool {
        let h = self.health();
        !h.disabled
            && h.cooldown_until()
                .is_none_or(|until| until <= Instant::now())
    }
    pub(crate) fn global(&self) -> Option<&GlobalAccount> {
        match &self.source {
            Source::Global(g) => Some(g),
            Source::Static(_) => None,
        }
    }
    /// Stable, non-rotating account scope for response cache keys: JP static identity, or the
    /// Global account name and SDK uid (never the rotating game credential).
    pub(crate) fn cache_scope(&self) -> Vec<u8> {
        match &self.source {
            // Unchanged JP scope, so existing JP cache keys stay valid.
            Source::Static(c) => serde_json::to_vec(&(&c.player_id, &c.credential)),
            Source::Global(g) => serde_json::to_vec(&("global", &self.name, &g.identity.sdk.uid)),
        }
        .expect("strings serialize")
    }
    /// Headers for a JP account, or for a Global account with an active session.
    pub(crate) fn auth(&self) -> Option<Auth> {
        match &self.source {
            Source::Static(c) => Some(Auth {
                account: self.name.clone(),
                player_id: c.player_id.clone(),
                credential: c.credential.clone(),
                bid: None,
            }),
            Source::Global(g) => {
                let state = g.state();
                state.session.as_ref().map(|s| Auth {
                    account: self.name.clone(),
                    player_id: s.player_id.clone(),
                    credential: s.credential.clone(),
                    bid: Some(g.identity.sdk.uid.clone()),
                })
            }
        }
    }
    pub(super) fn health(&self) -> MutexGuard<'_, Health> {
        self.health.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn is_disabled(&self) -> bool {
        self.health().disabled
    }
    pub(crate) fn disable(&self) {
        self.health().disabled = true;
    }
    pub(crate) fn cool_down(&self, until: Instant) {
        self.health().cool_down(until);
    }
    /// See [`Health::revoke_path_failures`].
    pub(crate) fn revoke_path_failures(&self, streak: u64, policy: &PoolPolicy) {
        self.health().revoke_path_failures(streak, policy);
    }
    /// Global: apply a login or call outcome signalled by `x-sirius-error-code` (preferred) or
    /// the gRPC status. `charge` decides who pays for a path-class fault.
    pub(crate) fn global_signal(
        &self,
        result: &Result<Value, AppError>,
        code: Option<&str>,
        policy: &PoolPolicy,
        login: &LoginConfig,
        charge: Charge,
    ) {
        let Some(g) = self.global() else {
            return;
        };
        let now = Instant::now();
        let error = match result {
            Ok(_) => {
                self.health().succeeded();
                let mut s = g.state();
                s.invalidations = 0;
                s.last_error_code = None;
                s.last_sdk_code = None;
                return;
            }
            Err(error) => error,
        };
        let status = match error {
            AppError::Grpc(status) | AppError::Maintenance(status) => Some(*status),
            _ => None,
        };
        let code = code.filter(|c| {
            c.len() <= 64
                && c.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        });
        if let Some(code) = code {
            let mut s = g.state();
            s.last_error_code = Some(code.to_owned());
            s.last_sdk_code = None;
        }
        let invalidate = |sdk_stale: bool| {
            if sdk_stale {
                let generation = g.state().sdk_generation;
                g.sdk.mark_stale(generation);
            }
            let mut s = g.state();
            s.session = None;
            s.invalidations = s.invalidations.saturating_add(1);
            s.invalidations
        };
        match code {
            Some(c) if c.starts_with("BAN_") => {
                g.state().session = None;
                self.disable();
            }
            Some(c) if c.starts_with("AEGIS_") => {
                self.cool_down(now + Duration::from_secs(login.aegis_cooldown_seconds));
            }
            Some("CONCURRENT_DEVICE") => {
                invalidate(false);
                let events = {
                    let mut s = g.state();
                    s.prune(now);
                    s.concurrent_device.push_back(now);
                    s.concurrent_device.len()
                };
                if events >= login.concurrent_device_limit as usize {
                    self.disable();
                } else {
                    self.cool_down(now + Duration::from_secs(policy.cooldown_seconds));
                }
            }
            Some(c) if c.starts_with("TOKEN_") || c.starts_with("PLAYER_NOT_") => {
                // A signal repeated right after a fresh login needs an operator.
                if invalidate(c.starts_with("TOKEN_")) >= 2 {
                    self.disable();
                }
            }
            Some("UNDER_MAINTENANCE") => {}
            // Stale proxy version headers: the session and the account are fine.
            Some(c) if version_signal(Some(c)) => {}
            _ => match (error, status) {
                (_, Some(16)) => {
                    if invalidate(true) >= 2 {
                        self.disable();
                    }
                }
                (_, Some(7)) => self.disable(),
                (AppError::Timeout | AppError::Transport | AppError::Protocol, _)
                | (_, Some(14)) => self.health().path_fault(policy, charge),
                (_, Some(8 | 13)) => self.health().transient(policy, None),
                _ => {}
            },
        }
    }
}
impl Lease {
    /// Applies a call outcome to the account. `charge` decides who pays for a path-class fault.
    pub(crate) fn report(
        &self,
        result: &Result<Value, AppError>,
        code: Option<&str>,
        policy: &PoolPolicy,
        login: Option<&LoginConfig>,
        charge: Charge,
    ) {
        if let (Some(login), Some(_)) = (login, self.account.global()) {
            self.account
                .global_signal(result, code, policy, login, charge);
            return;
        }
        if code == Some("UNDER_MAINTENANCE") || version_signal(code) {
            // Maintenance and stale version headers say nothing about this account, whatever
            // the gRPC status (also covers gRPC 14 + maintenance).
            return;
        }
        let mut h = self.account.health();
        match result {
            Ok(_) => h.succeeded(),
            Err(AppError::Grpc(7 | 16)) => {
                h.disabled = true;
                h.failures = h.failures.saturating_add(1);
            }
            Err(
                AppError::Timeout | AppError::Transport | AppError::Protocol | AppError::Grpc(14),
            ) => h.path_fault(policy, charge),
            Err(AppError::Grpc(8 | 13)) => h.transient(policy, None),
            _ => {}
        }
    }
}
