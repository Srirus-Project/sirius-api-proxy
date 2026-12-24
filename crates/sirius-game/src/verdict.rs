//! What a login or a call means for its account, and what an account can do then.
use sirius_core::error::AppError;
use std::time::Instant;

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
/// What an account can do for the next call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccountState {
    Ready,
    /// It has no game session. The call logs in first.
    LoginNeeded,
    Suspended(Suspension),
}
