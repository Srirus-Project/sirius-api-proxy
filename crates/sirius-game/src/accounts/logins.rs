//! What a Global account remembers about its logins: the game session, the attempts that its limits
//! count, and the last failure.
use crate::settings::LoginConfig;
use chrono::{DateTime, Utc};
use std::{
    collections::VecDeque,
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
    session: Option<Session>,
    /// Generation of the shared SDK session the last PlayerLogin used (see
    /// [`sirius_global_sdk::SdkSession::mark_stale`]).
    sdk_generation: u64,
    /// Login attempts (SDK + PlayerLogin) within the last 24 hours.
    attempts: VecDeque<Instant>,
    last_login_at: Option<DateTime<Utc>>,
    last_error_code: Option<String>,
    /// The SDK's numeric code when the last error was `SDK_REFUSED`.
    last_sdk_code: Option<i64>,
    /// Session invalidations since the last successful authenticated call.
    invalidations: u32,
    concurrent_device: VecDeque<Instant>,
}
impl LoginState {
    pub(crate) fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }
    pub(super) fn sdk_generation(&self) -> u64 {
        self.sdk_generation
    }
    pub(super) fn last_login_at(&self) -> Option<DateTime<Utc>> {
        self.last_login_at
    }
    /// The application or SDK error class (`[A-Z0-9_]`), never text, and the SDK's own number.
    pub(super) fn last_error(&self) -> (Option<String>, Option<i64>) {
        (self.last_error_code.clone(), self.last_sdk_code)
    }
    pub(super) fn logins_24h(&mut self, now: Instant) -> usize {
        forget_old(&mut self.attempts, now);
        self.attempts.len()
    }
    /// When the next login attempt is allowed, if not now.
    pub(super) fn next_allowed(&mut self, now: Instant, config: &LoginConfig) -> Option<Instant> {
        let attempts = self.logins_24h(now);
        let interval = Duration::from_secs(config.login_min_interval_seconds);
        let by_interval = self
            .attempts
            .back()
            .map(|t| *t + interval)
            .filter(|t| *t > now);
        let by_cap = (attempts >= config.max_logins_per_day as usize)
            .then(|| self.attempts.front().map(|t| *t + DAY))
            .flatten();
        by_interval.into_iter().chain(by_cap).max()
    }

    /// A login begins at `now`: it counts, whatever becomes of it.
    pub(crate) fn attempted(&mut self, now: Instant) {
        self.attempts.push_back(now);
    }
    /// The PlayerLogin that follows uses the SDK session of this generation.
    pub(crate) fn sdk_ready(&mut self, generation: u64) {
        self.sdk_generation = generation;
    }
    pub(crate) fn logged_in(&mut self, session: Session) {
        self.session = Some(session);
        self.last_login_at = Some(Utc::now());
    }
    /// A call of the session succeeded.
    pub(super) fn confirmed(&mut self) {
        self.invalidations = 0;
        self.last_error_code = None;
        self.last_sdk_code = None;
    }
    pub(crate) fn failed(&mut self, code: &str, sdk_code: Option<i64>) {
        self.last_error_code = Some(code.to_owned());
        self.last_sdk_code = sdk_code;
    }
    /// The next call has to log in.
    pub(super) fn end_session(&mut self) {
        self.session = None;
    }
    /// The game no longer accepts the session. Returns how often that has happened since the last
    /// success.
    pub(super) fn invalidated(&mut self) -> u32 {
        self.end_session();
        self.invalidations = self.invalidations.saturating_add(1);
        self.invalidations
    }
    /// Another device uses the player. Returns how often that has happened within 24 hours.
    pub(super) fn displaced(&mut self, now: Instant) -> usize {
        self.invalidated();
        forget_old(&mut self.concurrent_device, now);
        self.concurrent_device.push_back(now);
        self.concurrent_device.len()
    }
    /// Moves the session here, with what the next signals about it are judged by. Without a session
    /// the next login still counts as the one after an invalid session.
    pub(super) fn take_session(&mut self, previous: &mut Self) {
        self.session = previous.session.take();
        self.sdk_generation = previous.sdk_generation;
        self.invalidations = previous.invalidations;
    }
    /// Takes over what the limits count, and nothing else.
    pub(super) fn inherit_history(&mut self, previous: &Self) {
        self.attempts = previous.attempts.clone();
        self.concurrent_device = previous.concurrent_device.clone();
        self.last_login_at = previous.last_login_at;
    }
}
fn forget_old(events: &mut VecDeque<Instant>, now: Instant) {
    while events
        .front()
        .is_some_and(|t| now.saturating_duration_since(*t) >= DAY)
    {
        events.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(interval: u64, per_day: u32) -> LoginConfig {
        LoginConfig {
            login_min_interval_seconds: interval,
            max_logins_per_day: per_day,
            ..LoginConfig::default()
        }
    }

    /// Seconds at which logins began, the time of the question and the time of the next login.
    #[test]
    fn the_interval_and_the_daily_cap_decide_when_the_next_login_may_begin() {
        let start = Instant::now();
        let at = |second| start + Duration::from_secs(second);
        type Row<'a> = (&'a str, LoginConfig, &'a [u64], u64, Option<u64>);
        let table: [Row<'_>; 9] = [
            ("nothing yet", limits(300, 3), &[], 0, None),
            ("within the interval", limits(300, 3), &[0], 299, Some(300)),
            ("after the interval", limits(300, 3), &[0], 300, None),
            (
                "counted from the last",
                limits(300, 3),
                &[0, 400],
                600,
                Some(700),
            ),
            ("at the cap", limits(300, 2), &[0, 400], 1_000, Some(86_400)),
            (
                "the later of both",
                limits(9_000, 2),
                &[0, 80_000],
                85_000,
                Some(89_000),
            ),
            (
                "the first is a day old",
                limits(300, 2),
                &[0, 400],
                86_400,
                None,
            ),
            ("no interval", limits(0, 2), &[7], 7, None),
            (
                "no interval, but a cap",
                limits(0, 1),
                &[7],
                7,
                Some(86_407),
            ),
        ];
        for (name, config, attempts, now, next) in table {
            let mut state = LoginState::default();
            for second in attempts {
                state.attempted(at(*second));
            }
            assert_eq!(state.next_allowed(at(now), &config), next.map(at), "{name}");
            // Asking is not attempting.
            assert_eq!(state.next_allowed(at(now), &config), next.map(at), "{name}");
            // A reload does not forget them, and a success does not either.
            let mut reloaded = LoginState::default();
            reloaded.inherit_history(&state);
            reloaded.confirmed();
            assert_eq!(
                reloaded.next_allowed(at(now), &config),
                next.map(at),
                "{name}"
            );
            assert_eq!(reloaded.logins_24h(at(now)), state.logins_24h(at(now)));
        }
    }

    #[test]
    fn a_reload_keeps_what_the_limits_count_and_forgets_the_session() {
        let start = Instant::now();
        let mut state = LoginState::default();
        state.attempted(start);
        state.logged_in(Session {
            player_id: "player".into(),
            credential: "credential".into(),
            is_new_user: true,
            cp_server_name: "server".into(),
        });
        state.failed("CONCURRENT_DEVICE", None);
        assert_eq!(state.displaced(start), 1);
        let mut reloaded = LoginState::default();
        reloaded.inherit_history(&state);
        assert!(reloaded.session().is_none());
        assert_eq!(reloaded.last_error(), (None, None));
        assert_eq!(reloaded.last_login_at(), state.last_login_at());
        assert_eq!(reloaded.logins_24h(start), 1);
        assert_eq!(reloaded.displaced(start + DAY - Duration::from_secs(1)), 2);
        assert_eq!(reloaded.displaced(start + DAY), 2);
        assert_eq!(reloaded.invalidated(), 3);
    }

    #[test]
    fn a_session_moves_with_what_its_signals_are_judged_by() {
        let mut state = LoginState::default();
        state.sdk_ready(4);
        state.invalidated();
        state.logged_in(Session {
            player_id: "player".into(),
            credential: "credential".into(),
            is_new_user: false,
            cp_server_name: String::new(),
        });
        state.failed("AEGIS_QUEUE", None);
        let mut reloaded = LoginState::default();
        reloaded.take_session(&mut state);
        assert!(state.session().is_none());
        assert_eq!(reloaded.session().unwrap().credential, "credential");
        assert_eq!(reloaded.sdk_generation(), 4);
        assert_eq!(reloaded.last_error(), (None, None));
        assert_eq!(reloaded.logins_24h(Instant::now()), 0);
        // Nothing has confirmed the session yet, so this is the second failure in a row.
        assert_eq!(reloaded.invalidated(), 2);
    }
}
