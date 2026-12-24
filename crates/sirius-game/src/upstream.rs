//! What the paths, the metrics and the log say about a request to another service.
use crate::kind::RpcKind;

/// The two paths of a region. Each has a health of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Upstream {
    Game,
    Sdk,
}
/// What is sent.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Request {
    Game(RpcKind),
    SdkLogin(SdkLogin),
}
impl Request {
    pub(crate) fn upstream(self) -> Upstream {
        match self {
            Self::Game(_) => Upstream::Game,
            Self::SdkLogin(_) => Upstream::Sdk,
        }
    }
}

/// How a request ended that was sent.
#[derive(Clone, Copy, Debug)]
pub(crate) enum End {
    Succeeded,
    /// With the stable code of an error.
    Failed(&'static str),
    /// Its caller went away before the deadline.
    Cancelled,
}
/// Why a `cache.login` is sent.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SdkLogin {
    /// A call needs a game session.
    Call,
    Keepalive,
}
/// A state change worth an operator log line; logged after the lock is released.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum Transition {
    #[default]
    None,
    Opened,
    ProbeFailed,
    Recovered,
}
/// What a new call meets, for the metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// It is sent.
    Closed,
    /// It is refused.
    Open,
    /// The interval is over: it is the probe, or refused as long as another one is.
    HalfOpen,
}
