//! What a Global account remembers: its identity, its game session and its logins.
use super::LoginConfig;
use chrono::{DateTime, Utc};
use sirius_core::region::Region;
use sirius_global_sdk::{Identity, SdkSession, SdkSessions};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

const DAY: Duration = Duration::from_secs(86_400);

/// The in-memory game session of one Global account in one region.
pub(crate) struct Session {
    pub player_id: String,
    pub credential: String,
    pub is_new_user: bool,
    pub cp_server_name: String,
}

/// Login lifecycle of one Global account. Guarded by a std mutex that is never held across
/// an await; logins themselves are serialized by the account's session lock.
#[derive(Default)]
pub(crate) struct LoginState {
    pub session: Option<Arc<Session>>,
    /// Generation of the shared SDK session the last PlayerLogin used (see
    /// [`SdkSession::mark_stale`]).
    pub sdk_generation: u64,
    /// Login attempts (SDK + PlayerLogin) within the last 24 hours.
    pub attempts: VecDeque<Instant>,
    pub last_login_at: Option<DateTime<Utc>>,
    pub last_error_code: Option<String>,
    /// The SDK's numeric code when the last error was `SDK_REFUSED`.
    pub last_sdk_code: Option<i64>,
    /// Session invalidations since the last successful authenticated call.
    pub invalidations: u32,
    pub concurrent_device: VecDeque<Instant>,
}
impl LoginState {
    pub fn prune(&mut self, now: Instant) {
        while self
            .attempts
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= DAY)
        {
            self.attempts.pop_front();
        }
        while self
            .concurrent_device
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= DAY)
        {
            self.concurrent_device.pop_front();
        }
    }
    /// When the next login attempt is allowed, if not now.
    pub fn next_allowed(&mut self, now: Instant, config: &LoginConfig) -> Option<Instant> {
        self.prune(now);
        let interval = Duration::from_secs(config.login_min_interval_seconds);
        let by_interval = self
            .attempts
            .back()
            .map(|t| *t + interval)
            .filter(|t| *t > now);
        let by_cap = (self.attempts.len() >= config.max_logins_per_day as usize)
            .then(|| self.attempts.front().map(|t| *t + DAY))
            .flatten();
        by_interval.into_iter().chain(by_cap).max()
    }
}

/// One configured Global account: its identity, optional region pin, login state and the SDK
/// session it shares with the other regions' accounts of the same identity.
pub(crate) struct GlobalAccount {
    pub identity: Identity,
    pub expected_player_id: Option<String>,
    pub sdk: Arc<SdkSession>,
    state: Mutex<LoginState>,
}
impl GlobalAccount {
    pub fn new(identity: Identity, region: Region, sessions: &SdkSessions) -> Self {
        Self {
            expected_player_id: identity.players.get(region.name()).cloned(),
            sdk: sessions.session(&identity.sdk),
            identity,
            state: Mutex::new(LoginState::default()),
        }
    }
    pub fn state(&self) -> MutexGuard<'_, LoginState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}
