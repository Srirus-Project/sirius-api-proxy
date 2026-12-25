//! One configured Global account: its SDK identity, what is remembered about its logins and what
//! follows from both. The logins themselves are in [`crate::login`].
use super::logins::{LoginState, Session};
use crate::{
    codes::{version_signal, UNDER_MAINTENANCE},
    player::Auth,
    settings::{LoginConfig, PoolPolicy},
    verdict::Verdict,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sirius_core::{error::AppError, region::Region};
use sirius_global_sdk::{Identity, Refusal, SdkSession, SdkSessions};
use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// The Global part of an account's status. It carries no value of the identity or the session.
#[derive(Serialize)]
pub(crate) struct LoginStatus {
    /// `none`, `active` or `relogin_pending`. An account that must not be used is `cooling` or
    /// `disabled` instead.
    pub(crate) session_state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_login_at: Option<DateTime<Utc>>,
    logins_24h: usize,
    /// Last application or SDK error class (`[A-Z0-9_]`), never text.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error_code: Option<String>,
    /// The SDK's numeric code when `last_error_code` is `SDK_REFUSED`.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_sdk_code: Option<i64>,
    /// The identity's SDK session, shared by every region: `none`, `valid`, `stale`, `expired` or
    /// `refused`.
    sdk_session: &'static str,
    /// The identity's last successful `cache.login`. The SDK `access_key` lapses 30 days after it;
    /// `global_login.sdk_keepalive_seconds` revalidates before that.
    #[serde(skip_serializing_if = "Option::is_none")]
    sdk_validated_at: Option<DateTime<Utc>>,
}
pub(crate) struct GlobalAccount {
    identity: Identity,
    /// The player that the identity file names for this region.
    expected_player_id: Option<String>,
    config: LoginConfig,
    /// The SDK session it shares with the other regions' accounts of the same identity.
    sdk: Arc<SdkSession>,
    state: Mutex<LoginState>,
}
impl GlobalAccount {
    pub(crate) fn load(
        path: &Path,
        region: Region,
        config: LoginConfig,
        sessions: &SdkSessions,
    ) -> Result<Self, AppError> {
        let identity = Identity::load(path)?;
        Ok(Self {
            expected_player_id: identity.players.get(region.name()).cloned(),
            sdk: sessions.session(&identity.sdk),
            identity,
            config,
            state: Mutex::new(LoginState::default()),
        })
    }
    pub(crate) fn identity(&self) -> &Identity {
        &self.identity
    }
    pub(crate) fn sdk(&self) -> &SdkSession {
        &self.sdk
    }
    /// How long one request to the SDK may take.
    pub(crate) fn sdk_timeout(&self) -> Duration {
        Duration::from_millis(self.config.sdk_timeout_ms)
    }
    pub(crate) fn state(&self) -> MutexGuard<'_, LoginState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// The ID of the SDK user.
    pub(crate) fn uid(&self) -> &str {
        &self.identity.sdk.uid
    }
    /// The player of the current game session. `account` is the configured name.
    pub(crate) fn auth(&self, account: &str) -> Option<Auth> {
        let state = self.state();
        state.session().map(|session| self.player(account, session))
    }
    pub(crate) fn player(&self, account: &str, session: &Session) -> Auth {
        Auth {
            account: account.to_owned(),
            player_id: session.player_id.clone(),
            credential: session.credential.clone(),
            bid: Some(self.uid().to_owned()),
        }
    }
    /// Whether `player_id` is the player that the identity file names, if it names one.
    pub(crate) fn expects(&self, player_id: &str) -> Option<bool> {
        let expected = self.expected_player_id.as_ref();
        expected.map(|expected| expected == player_id)
    }
    /// When the next login may be attempted, if not now.
    pub(crate) fn next_login(&self, now: Instant) -> Option<Instant> {
        self.state().next_allowed(now, &self.config)
    }
    /// The refusal of the identity that is still in force.
    pub(crate) fn refusal(&self) -> Option<Refusal> {
        let retry = seconds(self.config.sdk_refusal_retry_seconds);
        self.sdk.refusal(Utc::now(), retry)
    }
    pub(crate) fn keepalive_due(&self) -> bool {
        let interval = seconds(self.config.sdk_keepalive_seconds);
        self.sdk.keepalive_due(Utc::now(), interval)
    }
    /// Applies a login or call outcome signalled by `x-sirius-error-code` (preferred) or the gRPC
    /// status to the logins, and returns what it means for the health of the account.
    pub(crate) fn judge(
        &self,
        error: Option<&AppError>,
        code: Option<&str>,
        policy: &PoolPolicy,
    ) -> Verdict {
        let now = Instant::now();
        let Some(error) = error else {
            self.state().confirmed();
            return Verdict::Healthy;
        };
        if let Some(code) = code {
            self.state().failed(code, None);
        }
        // A signal repeated right after a fresh login needs an operator.
        let invalidated = || match self.state().invalidated() {
            0 | 1 => Verdict::Neutral,
            _ => Verdict::Disable,
        };
        match code {
            Some(c) if c.starts_with("BAN_") => {
                self.state().end_session();
                Verdict::Disable
            }
            Some(c) if c.starts_with("AEGIS_") => {
                Verdict::CoolDown(now + Duration::from_secs(self.config.aegis_cooldown_seconds))
            }
            Some("CONCURRENT_DEVICE") => {
                let events = self.state().displaced(now);
                if events >= self.config.concurrent_device_limit as usize {
                    Verdict::Disable
                } else {
                    Verdict::CoolDown(now + Duration::from_secs(policy.cooldown_seconds))
                }
            }
            Some(c) if c.starts_with("TOKEN_") => {
                self.distrust_sdk_session();
                invalidated()
            }
            Some(c) if c.starts_with("PLAYER_NOT_") => invalidated(),
            // Stale proxy version headers: the session and the account are fine.
            Some(UNDER_MAINTENANCE) => Verdict::Neutral,
            Some(c) if version_signal(Some(c)) => Verdict::Neutral,
            _ => match error {
                AppError::Grpc(16) => {
                    self.distrust_sdk_session();
                    invalidated()
                }
                AppError::Grpc(7) => Verdict::Disable,
                error => Verdict::of(error),
            },
        }
    }
    /// The next login revalidates the identity first, unless another region already has.
    fn distrust_sdk_session(&self) {
        let generation = self.state().sdk_generation();
        self.sdk.mark_stale(generation);
    }
    pub(crate) fn status(&self, now: Instant) -> LoginStatus {
        let mut state = self.state();
        let logins_24h = state.logins_24h(now);
        let last_login_at = state.last_login_at();
        let (last_error_code, last_sdk_code) = state.last_error();
        LoginStatus {
            session_state: if state.session().is_some() {
                "active"
            } else if last_login_at.is_some() || logins_24h > 0 {
                "relogin_pending"
            } else {
                "none"
            },
            last_login_at,
            logins_24h,
            last_error_code,
            last_sdk_code,
            sdk_session: self.sdk.label(Utc::now()),
            sdk_validated_at: self.sdk.validated_at(),
        }
    }
    /// Takes over from the account of the same name what a reload must not undo. For the same SDK
    /// user that is the history of its logins, so that a reload cannot get around their limits.
    ///
    /// The game session follows if a login would only repeat it: nothing that a login sends or
    /// checks has changed, the account was not `disabled` and the SDK does not refuse the identity.
    /// The operator who reloads an account that the game or the SDK turned away gets a new login.
    pub(crate) fn inherit(&self, previous: &Self, disabled: bool) {
        if previous.uid() != self.uid() {
            return;
        }
        let keeps_session = !disabled && previous.refusal().is_none() && self.logs_in_as(previous);
        let (mut state, mut previous) = (self.state(), previous.state());
        state.inherit_history(&previous);
        if keeps_session {
            state.take_session(&mut previous);
        }
    }
    /// Whether both have the same SDK session, device and expected player. The SDK session stands
    /// for the user with its access key.
    fn logs_in_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.sdk, &other.sdk)
            && self.identity.device == other.identity.device
            && self.expected_player_id == other.expected_player_id
    }
}
/// The bounds of the configuration are far below what fits.
fn seconds(seconds: u64) -> chrono::Duration {
    chrono::Duration::seconds(seconds as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes::{CLIENT_UPDATE_REQUIRED, MASTER_VERSION_MISMATCH};
    use sirius_testkit::sdk::identity_file;
    use AppError::{Grpc, Protocol, Timeout, Transport};

    const POLICY: PoolPolicy = PoolPolicy {
        failure_threshold: 2,
        cooldown_seconds: 45,
    };

    /// What a table can name: the time of a cooldown becomes its rounded length.
    #[derive(Debug, PartialEq)]
    enum Judged {
        Neutral,
        PathFault,
        Transient,
        CoolDown(u64),
        Disable,
        Other,
    }
    use Judged::{CoolDown, Disable, Neutral, PathFault, Transient};

    struct Subject {
        _directory: tempfile::TempDir,
        account: GlobalAccount,
    }
    impl Subject {
        /// Logged in with an SDK session that is still valid.
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let path = identity_file(directory.path(), serde_json::json!({}));
            let sessions = SdkSessions::open(None).unwrap();
            let config = LoginConfig::default();
            let account = GlobalAccount::load(&path, Region::Hk, config, &sessions).unwrap();
            let subject = Self {
                _directory: directory,
                account,
            };
            subject.log_in();
            subject
        }
        fn log_in(&self) {
            let identity = self.account.identity.sdk.clone();
            let generation = self.account.sdk.validated(identity);
            let mut state = self.account.state();
            state.sdk_ready(generation);
            state.logged_in(Session {
                player_id: "player".into(),
                credential: "credential".into(),
                is_new_user: false,
                cp_server_name: String::new(),
            });
        }
        fn judge(&self, error: &AppError, code: Option<&str>) -> Judged {
            let before = Instant::now();
            match self.account.judge(Some(error), code, &POLICY) {
                Verdict::Neutral => Neutral,
                Verdict::PathFault => PathFault,
                Verdict::Transient => Transient,
                Verdict::CoolDown(until) => CoolDown((until - before).as_secs()),
                Verdict::Disable => Disable,
                Verdict::Healthy | Verdict::CredentialRefused => Judged::Other,
            }
        }
        fn logged_in(&self) -> bool {
            self.account.auth("name").is_some()
        }
        /// Whether the next login has to ask the SDK first.
        fn sdk_stale(&self) -> bool {
            self.account.sdk.label(Utc::now()) == "stale"
        }
        fn invalidations(&self) -> u32 {
            // Counting is the only way to read it.
            self.account.state().invalidated() - 1
        }
    }

    /// The code of the answer decides before its status does.
    #[test]
    fn a_failure_of_a_global_account_is_judged_by_its_code_and_then_by_its_status() {
        let known = [
            ("BAN_ACCOUNT", Disable, false, false, 0),
            ("AEGIS_QUEUE", CoolDown(900), true, false, 0),
            ("CONCURRENT_DEVICE", CoolDown(45), false, false, 1),
            ("TOKEN_EXPIRED", Neutral, false, true, 1),
            ("PLAYER_NOT_FOUND", Neutral, false, false, 1),
            (UNDER_MAINTENANCE, Neutral, true, false, 0),
            (MASTER_VERSION_MISMATCH, Neutral, true, false, 0),
            (CLIENT_UPDATE_REQUIRED, Neutral, true, false, 0),
        ];
        for (code, judged, logged_in, sdk_stale, invalidations) in known {
            for error in [Grpc(16), Grpc(7), Grpc(14), Grpc(2), Timeout] {
                let subject = Subject::new();
                let context = format!("{code} {error:?}");
                assert_eq!(subject.judge(&error, Some(code)), judged, "{context}");
                assert_eq!(subject.logged_in(), logged_in, "{context}");
                assert_eq!(subject.sdk_stale(), sdk_stale, "{context}");
                assert_eq!(subject.account.state().last_error().0.unwrap(), code);
                assert_eq!(subject.invalidations(), invalidations, "{context}");
            }
        }
        let by_status = [
            (Grpc(16), Neutral, false, true, 1),
            (Grpc(7), Disable, true, false, 0),
            (Grpc(14), PathFault, true, false, 0),
            (Timeout, PathFault, true, false, 0),
            (Transport, PathFault, true, false, 0),
            (Protocol, PathFault, true, false, 0),
            (Grpc(8), Transient, true, false, 0),
            (Grpc(13), Transient, true, false, 0),
            (Grpc(5), Neutral, true, false, 0),
            (AppError::NotFound, Neutral, true, false, 0),
        ];
        for (error, judged, logged_in, sdk_stale, invalidations) in by_status {
            for code in [None, Some("SOMETHING_NEW")] {
                let subject = Subject::new();
                let context = format!("{code:?} {error:?}");
                assert_eq!(subject.judge(&error, code), judged, "{context}");
                assert_eq!(subject.logged_in(), logged_in, "{context}");
                assert_eq!(subject.sdk_stale(), sdk_stale, "{context}");
                assert_eq!(subject.account.state().last_error().0.as_deref(), code);
                assert_eq!(subject.invalidations(), invalidations, "{context}");
            }
        }
    }

    #[test]
    fn an_invalid_session_disables_the_account_only_when_the_next_one_is_invalid_too() {
        for (error, code) in [
            (Grpc(16), Some("TOKEN_EXPIRED")),
            (Grpc(16), Some("PLAYER_NOT_FOUND")),
            (Grpc(16), None),
        ] {
            let subject = Subject::new();
            assert_eq!(subject.judge(&error, code), Neutral);
            // The login itself proves nothing; a call of the new session does.
            subject.log_in();
            assert_eq!(subject.judge(&error, code), Disable);
            subject.log_in();
            let verdict = subject.account.judge(None, None, &POLICY);
            assert_eq!(verdict, Verdict::Healthy);
            assert_eq!(subject.account.state().last_error(), (None, None));
            assert_eq!(subject.judge(&error, code), Neutral);
        }
        let subject = Subject::new();
        let displaced = || subject.judge(&Grpc(16), Some("CONCURRENT_DEVICE"));
        assert_eq!(displaced(), CoolDown(45));
        // Calls that succeed in between do not make the other device go away.
        subject.account.judge(None, None, &POLICY);
        assert_eq!(displaced(), CoolDown(45));
        subject.account.judge(None, None, &POLICY);
        assert_eq!(displaced(), Disable);
    }
}
