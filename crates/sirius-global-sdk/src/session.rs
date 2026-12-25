//! The session of one SDK identity: what the last `cache.login` answered and until when it may be
//! used.
use crate::{
    id_token::expiring,
    identity::SdkAccount,
    session_file::{Refusal, SessionFile},
};
use chrono::{DateTime, Utc};
use sirius_core::{error::AppError, file_lock::Exclusive};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex, MutexGuard,
};

#[derive(Default)]
struct State {
    /// The identity as revalidated by the last successful `cache.login`.
    account: Option<SdkAccount>,
    validated_at: Option<DateTime<Utc>>,
    /// Incremented whenever `account` changes; a `TOKEN_*` signal only marks the generation
    /// whose `id_token` the failed session used.
    generation: u64,
    /// Set by `TOKEN_*` signals: the next login revalidates first.
    stale: bool,
    refusal: Option<Refusal>,
}
impl State {
    fn reusable(&self, now: DateTime<Utc>) -> Option<(SdkAccount, u64)> {
        if self.stale || self.refusal.is_some() {
            return None;
        }
        self.account
            .as_ref()
            .filter(|a| !expiring(&a.id_token, now))
            .map(|a| (a.clone(), self.generation))
    }
}

/// One SDK identity's session, shared by the accounts of every region that use it.
pub struct SdkSession {
    file: Option<SessionFile>,
    /// See [`Self::turn`].
    login: tokio::sync::Mutex<()>,
    /// `cache.login` requests completed (whatever the outcome) in this process.
    attempts: AtomicU64,
    /// Successful `cache.login` requests in this process.
    revalidations: AtomicU64,
    state: Mutex<State>,
}
impl SdkSession {
    /// Starts with what `file` holds.
    pub(crate) fn new(file: Option<SessionFile>) -> Self {
        let session = Self {
            file,
            login: tokio::sync::Mutex::new(()),
            attempts: AtomicU64::new(0),
            revalidations: AtomicU64::new(0),
            state: Mutex::new(State::default()),
        };
        session.merge(&mut session.state());
        session
    }
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// The revalidated identity and its generation, if it may be sent without another
    /// `cache.login`.
    pub fn reusable(&self, now: DateTime<Utc>) -> Option<(SdkAccount, u64)> {
        self.state().reusable(now)
    }
    /// The identity to revalidate from: the last revalidated one, if any.
    pub fn base(&self) -> Option<SdkAccount> {
        self.state().account.clone()
    }
    /// The refusal still in force, `retry` after it was received.
    pub fn refusal(&self, now: DateTime<Utc>, retry: chrono::Duration) -> Option<Refusal> {
        self.state().refusal.filter(|r| now < r.at + retry)
    }
    pub fn attempts(&self) -> u64 {
        self.attempts.load(Ordering::Relaxed)
    }
    pub fn completed(&self) {
        self.attempts.fetch_add(1, Ordering::Relaxed);
    }
    /// When the last successful `cache.login` of the identity happened, if any.
    pub fn validated_at(&self) -> Option<DateTime<Utc>> {
        self.state().validated_at
    }
    /// Whether a background `cache.login` should keep the identity alive: it was revalidated
    /// before (in this process or, with a state directory, before a restart, whether or not
    /// its id_token is still reusable), at least `interval` ago, and is not refused. An
    /// identity this deployment never revalidated is left alone.
    pub fn keepalive_due(&self, now: DateTime<Utc>, interval: chrono::Duration) -> bool {
        let s = self.state();
        s.refusal.is_none() && s.validated_at.is_some_and(|at| now - at >= interval)
    }
    pub fn revalidations(&self) -> u64 {
        self.revalidations.load(Ordering::Relaxed)
    }
    /// `refused`, `valid`, `stale`, `expired` or `none` (account status).
    pub fn label(&self, now: DateTime<Utc>) -> &'static str {
        let s = self.state();
        match (&s.refusal, &s.account) {
            (Some(_), _) => "refused",
            (None, None) => "none",
            (None, Some(_)) if s.stale => "stale",
            (None, Some(a)) if expiring(&a.id_token, now) => "expired",
            (None, Some(_)) => "valid",
        }
    }
    /// A `TOKEN_*` signal for a session logged in with `generation`: the next login of any
    /// region revalidates first, and the persisted `id_token` is dropped. A signal about an
    /// older generation (another region has revalidated since) changes nothing.
    pub fn mark_stale(&self, generation: u64) {
        let mut s = self.state();
        if s.generation != generation || s.stale {
            return;
        }
        s.stale = true;
        if s.account.is_some() {
            self.persist(&mut s);
        }
    }
    /// Records a successful `cache.login`; returns the new generation.
    pub fn validated(&self, account: SdkAccount) -> u64 {
        self.revalidations.fetch_add(1, Ordering::Relaxed);
        let mut s = self.state();
        s.account = Some(account);
        s.validated_at = Some(Utc::now());
        s.generation += 1;
        s.stale = false;
        s.refusal = None;
        self.persist(&mut s);
        s.generation
    }
    pub fn refused(&self, code: i64) {
        let mut s = self.state();
        s.account = None;
        s.generation += 1;
        s.stale = false;
        s.refusal = Some(Refusal {
            code,
            at: Utc::now(),
        });
        self.persist(&mut s);
    }
    /// Serializes `cache.login` of this identity across regions; a waiter reuses the result.
    pub async fn turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.login.lock().await
    }
    /// Cross-process exclusion for one `cache.login` (with a state directory), waiting until
    /// `deadline`. Once held, the state is refreshed from the file, so a result another
    /// process wrote is reused instead of repeated.
    pub async fn exclusive(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<Option<Exclusive>, AppError> {
        let Some(file) = &self.file else {
            return Ok(None);
        };
        let held = file.lock(deadline).await?;
        if held.is_some() {
            self.merge(&mut self.state());
        }
        Ok(held)
    }
    /// Adopts a newer refusal or a newer valid session that another process wrote.
    fn merge(&self, s: &mut State) {
        let Some(disk) = self.file.as_ref().and_then(SessionFile::read) else {
            return;
        };
        let newer = |at: DateTime<Utc>| {
            s.validated_at.is_none_or(|v| at > v) && s.refusal.is_none_or(|r| at > r.at)
        };
        if let Some(refusal) = disk.refusal.filter(|r| newer(r.at)) {
            s.account = None;
            s.generation += 1;
            s.stale = false;
            s.refusal = Some(refusal);
        } else if let Some(at) = disk.validated_at.filter(|at| newer(*at)) {
            // The time of the last successful cache.login is adopted even when its id_token
            // can no longer be reused: SDK keepalive is measured from it.
            s.validated_at = Some(at);
            if let Some(account) = disk.account {
                s.account = Some(account);
                s.generation += 1;
                s.stale = false;
                s.refusal = None;
            }
        }
    }
    /// Written under the state lock, so updates of this process land in order. A newer
    /// refusal written by another process is kept rather than overwritten.
    fn persist(&self, s: &mut State) {
        let Some(file) = &self.file else {
            return;
        };
        self.merge(s);
        let account = s.account.as_ref().filter(|_| !s.stale);
        file.write(account, s.validated_at, s.refusal);
    }
}
