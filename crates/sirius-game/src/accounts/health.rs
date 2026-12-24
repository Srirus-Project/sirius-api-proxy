//! Failures of one account and the cooldowns that follow from them.
use super::PoolPolicy;
use sirius_core::error::AppError;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Health {
    /// Consecutive transient failures.
    pub(super) failures: u32,
    /// The part of `failures` charged as path-class faults during path streak `path_streak`;
    /// withdrawn when that streak is attributed to the path (see [`crate::path_health`]).
    path_failures: u32,
    path_streak: u64,
    /// Cooldown from a signal: AEGIS_*, CONCURRENT_DEVICE, the login interval or daily cap.
    until: Option<Instant>,
    /// Cooldown from reaching `failure_threshold`.
    threshold_until: Option<Instant>,
    pub(super) disabled: bool,
}
/// Why no call uses an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Suspension {
    /// It ends by itself.
    Cooling,
    /// See [`Verdict::Disable`].
    Disabled,
}
impl Suspension {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Cooling => "cooling",
            Self::Disabled => "disabled",
        }
    }
}
impl Health {
    pub(super) fn suspension(&self, now: Instant) -> Option<Suspension> {
        if self.disabled {
            Some(Suspension::Disabled)
        } else if self.cooldown_until().is_some_and(|until| until > now) {
            Some(Suspension::Cooling)
        } else {
            None
        }
    }
    pub(super) fn cooldown_until(&self) -> Option<Instant> {
        self.until.max(self.threshold_until)
    }
    /// Cools down for a signal, never shorter than an earlier signal asked for.
    pub(super) fn cool_down(&mut self, until: Instant) {
        self.until = Some(self.until.map_or(until, |current| current.max(until)));
    }
    pub(super) fn apply(&mut self, verdict: Verdict, policy: &PoolPolicy, charge: Charge) {
        match verdict {
            Verdict::Healthy => {
                self.failures = 0;
                self.path_failures = 0;
                self.until = None;
                self.threshold_until = None;
            }
            Verdict::Neutral => {}
            Verdict::PathFault => {
                if let Charge::Account { streak } = charge {
                    self.transient(policy, streak);
                }
            }
            Verdict::Transient => self.transient(policy, None),
            Verdict::CoolDown(until) => self.cool_down(until),
            Verdict::Disable => self.disabled = true,
            Verdict::CredentialRefused => {
                self.disabled = true;
                self.failures = self.failures.saturating_add(1);
            }
        }
    }
    /// A transient failure; reaching the threshold cools the account down. `streak` marks a
    /// path-class fault charged during that path streak.
    fn transient(&mut self, policy: &PoolPolicy, streak: Option<u64>) {
        self.failures = self.failures.saturating_add(1);
        if let Some(streak) = streak {
            if self.path_streak != streak {
                self.path_streak = streak;
                self.path_failures = 0;
            }
            self.path_failures = self.path_failures.saturating_add(1);
        }
        if self.failures >= policy.failure_threshold {
            self.threshold_until =
                Some(Instant::now() + Duration::from_secs(policy.cooldown_seconds));
        }
    }
    /// Withdraws the path-class failures charged during path streak `streak`, which has turned
    /// out to be the path's fault. The threshold cooldown is lifted if the remaining failures
    /// are below the threshold; signal cooldowns and `disabled` are never touched.
    pub(super) fn revoke_path_failures(&mut self, streak: u64, policy: &PoolPolicy) {
        if self.path_streak != streak || self.path_failures == 0 {
            return;
        }
        self.failures = self.failures.saturating_sub(self.path_failures);
        self.path_failures = 0;
        if self.failures < policy.failure_threshold {
            self.threshold_until = None;
        }
    }
}
/// What the outcome of a login or a call says about the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The account works.
    Healthy,
    /// It is about something else.
    Neutral,
    /// A path-class fault (timeout, transport, protocol, bare gRPC 14), paid as [`Charge`] says.
    PathFault,
    /// A failure of the account that may pass by itself.
    Transient,
    /// A signal of the game to leave the account alone until then.
    CoolDown(Instant),
    /// Not to be used before an operator has looked at it.
    Disable,
    /// The game refused a credential that only an operator can replace.
    CredentialRefused,
}
impl Verdict {
    /// About errors that mean the same for every account.
    pub(crate) fn of(error: &AppError) -> Self {
        match error {
            AppError::Timeout | AppError::Transport | AppError::Protocol | AppError::Grpc(14) => {
                Self::PathFault
            }
            AppError::Grpc(8 | 13) => Self::Transient,
            _ => Self::Neutral,
        }
    }
}
/// Who pays for a path-class fault, decided by [`crate::path_health::PathHealth::charge`] when
/// the call is reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Charge {
    /// The account; `streak` is the path streak the fault belongs to, if one is in progress.
    Account { streak: Option<u64> },
    /// The shared path: the account is not charged.
    Path,
}
