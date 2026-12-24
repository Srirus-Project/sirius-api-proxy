//! What the game access of a region writes for the metrics of the process. `docs/METRICS.md` explains
//! them.
//!
//! The names and the labels are here. A label is the name of the region or a value from a fixed set. The
//! functions therefore take types, so that nothing else can become one: no account, no player and
//! nothing that the game answers. Without a recorder all of this does nothing.
use crate::{
    accounts::{AccountState, Suspension},
    login::SdkLogin,
    path::{End, Request, Upstream},
    path_health::{Phase, Transition},
    rpc::{RpcKind, UNDER_MAINTENANCE},
};
use metrics::{
    counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram, Counter,
    Gauge, Histogram,
};
use sirius_core::{
    region::Region,
    rpc::{CLIENT_UPDATE_REQUIRED, MASTER_VERSION_MISMATCH},
};
use std::{
    future::Future,
    time::{Duration, Instant},
};

/// How long the game, the SDK and other calls let a call wait, with the upper bounds of the buckets in
/// seconds. The recorder needs them before the first call.
pub const REQUEST_DURATION: (&str, &[f64]) = ("sirius_game_request_duration_seconds", SECONDS);
pub const LOGIN_DURATION: (&str, &[f64]) = ("sirius_sdk_login_duration_seconds", SECONDS);
pub const LOCK_WAIT: (&str, &[f64]) = ("sirius_game_lock_wait_seconds", SECONDS);
/// From a lock that is free to the time that a call may take.
const SECONDS: &[f64] = &[
    0.001, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];
const REQUESTS: &str = "sirius_game_requests_total";
const ERROR_CODES: &str = "sirius_game_error_codes_total";
const LOGINS: &str = "sirius_sdk_logins_total";
const LOCK_WAITERS: &str = "sirius_game_lock_waiters";
const ACCOUNTS: &str = "sirius_game_accounts";
const SUSPENSIONS: &str = "sirius_game_account_suspensions_total";
const PATH_STATE: &str = "sirius_upstream_path_state";
const PATH_TRANSITIONS: &str = "sirius_upstream_path_transitions_total";

fn describe() {
    describe_counter!(
        REQUESTS,
        "Requests that the game was sent, by their result."
    );
    describe_histogram!(REQUEST_DURATION.0, "How long the game takes to answer.");
    describe_counter!(ERROR_CODES, "Error codes in the answers of the game.");
    describe_counter!(LOGINS, "Logins of SDK identities by their result.");
    describe_histogram!(LOGIN_DURATION.0, "How long the SDK takes to answer.");
    describe_histogram!(LOCK_WAIT.0, "How long calls wait for other calls.");
    describe_gauge!(LOCK_WAITERS, "Calls that wait for other calls.");
    describe_gauge!(ACCOUNTS, "Accounts by what they can do for the next call.");
    describe_counter!(SUSPENSIONS, "Accounts that were taken out of use.");
    describe_gauge!(
        PATH_STATE,
        "Whether calls get to the game or the SDK: 0 yes, 1 no, 2 the next one is a probe."
    );
    describe_counter!(PATH_TRANSITIONS, "Changes of the state of a path.");
}

/// A region begins. The counters of what is rare are there with 0 from now on, because one that appears
/// with its first event shows no increase.
pub(crate) fn begin(region: Region, upstreams: impl Iterator<Item = Upstream>) {
    describe();
    for suspension in [Suspension::Cooling, Suspension::Disabled] {
        suspensions(region, suspension).increment(0);
    }
    for upstream in upstreams {
        for transition in ["opened", "probe_failed", "recovered"] {
            transitions(region, upstream, transition).increment(0);
        }
    }
}

/// A request that was sent has ended.
pub(crate) fn requested(region: Region, request: Request, end: End, time: Duration) {
    let region = region.name();
    let result = match end {
        End::Succeeded => "ok",
        End::Failed(code) => code,
        End::Cancelled => "cancelled",
    };
    // How long somebody waited who then went away says nothing about the other side.
    let timed = !matches!(end, End::Cancelled);
    match request {
        Request::Game(kind) => {
            let kind = kind_label(kind);
            counter!(
                REQUESTS,
                "region" => region, "kind" => kind, "result" => result
            )
            .increment(1);
            if timed {
                histogram!(REQUEST_DURATION.0, "region" => region, "kind" => kind).record(time);
            }
        }
        Request::SdkLogin(purpose) => {
            let purpose = match purpose {
                SdkLogin::Call => "call",
                SdkLogin::Keepalive => "keepalive",
            };
            counter!(
                LOGINS,
                "region" => region, "purpose" => purpose, "result" => result
            )
            .increment(1);
            if timed {
                histogram!(LOGIN_DURATION.0, "region" => region).record(time);
            }
        }
    }
}
fn kind_label(kind: RpcKind) -> &'static str {
    match kind {
        RpcKind::Version => "version",
        RpcKind::Anonymous => "anonymous",
        RpcKind::Authenticated => "authenticated",
        RpcKind::PlayerLogin => "player_login",
    }
}

/// An answer of the game had this `x-sirius-error-code`.
pub(crate) fn answered_with(region: Region, kind: RpcKind, code: &str) {
    counter!(
        ERROR_CODES,
        "region" => region.name(), "kind" => kind_label(kind), "code" => known_code(code)
    )
    .increment(1);
}
/// The codes and families of codes that change what this service does. Which others there are is up to
/// the game.
fn known_code(code: &str) -> &'static str {
    match code {
        UNDER_MAINTENANCE => UNDER_MAINTENANCE,
        MASTER_VERSION_MISMATCH => MASTER_VERSION_MISMATCH,
        CLIENT_UPDATE_REQUIRED => CLIENT_UPDATE_REQUIRED,
        "CONCURRENT_DEVICE" => "CONCURRENT_DEVICE",
        _ if code.starts_with("AEGIS_") => "AEGIS",
        _ if code.starts_with("BAN_") => "BAN",
        _ if code.starts_with("TOKEN_") => "TOKEN",
        _ if code.starts_with("PLAYER_NOT_") => "PLAYER_NOT",
        _ => "other",
    }
}

/// What a call can wait for because of other calls.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Lock {
    /// One of `upstream.max_inflight` calls.
    Admission,
    /// Another call that fetches what this one could take from the response cache.
    CacheFill,
    /// The other calls of the account.
    Account,
    /// One of `upstream.anonymous_max_inflight` calls without an account.
    AnonymousSlot,
    /// Another `cache.login` of the same SDK identity.
    SdkLogin,
}
/// Takes a lock. The caller counts as a waiter until it has the lock or gives up, and the time counts in
/// both cases: who gives up has waited the longest.
pub(crate) async fn waiting<T>(region: Region, lock: Lock, taking: impl Future<Output = T>) -> T {
    let _wait = Wait::begin(region, lock);
    taking.await
}
struct Wait {
    waiters: Gauge,
    time: Histogram,
    began: Instant,
}
impl Wait {
    fn begin(region: Region, lock: Lock) -> Self {
        let region = region.name();
        let lock = match lock {
            Lock::Admission => "admission",
            Lock::CacheFill => "cache_fill",
            Lock::Account => "account",
            Lock::AnonymousSlot => "anonymous_slot",
            Lock::SdkLogin => "sdk_login",
        };
        let waiters = gauge!(LOCK_WAITERS, "region" => region, "lock" => lock);
        waiters.increment(1);
        Self {
            waiters,
            time: histogram!(LOCK_WAIT.0, "region" => region, "lock" => lock),
            began: Instant::now(),
        }
    }
}
impl Drop for Wait {
    fn drop(&mut self) {
        self.waiters.decrement(1);
        self.time.record(self.began.elapsed());
    }
}

/// How many accounts are in each state now.
pub(crate) fn accounts(region: Region, accounts: &[AccountState]) {
    for state in [
        AccountState::Ready,
        AccountState::LoginNeeded,
        AccountState::Suspended(Suspension::Cooling),
        AccountState::Suspended(Suspension::Disabled),
    ] {
        let label = match state {
            AccountState::Ready => "ready",
            AccountState::LoginNeeded => "login_needed",
            AccountState::Suspended(suspension) => suspension.name(),
        };
        let count = accounts.iter().filter(|account| **account == state).count();
        gauge!(ACCOUNTS, "region" => region.name(), "state" => label).set(count as f64);
    }
}
pub(crate) fn suspended(region: Region, suspension: Suspension) {
    suspensions(region, suspension).increment(1);
}
fn suspensions(region: Region, suspension: Suspension) -> Counter {
    counter!(
        SUSPENSIONS,
        "region" => region.name(), "state" => suspension.name()
    )
}

/// What a call meets on this path now.
pub(crate) fn path(region: Region, upstream: Upstream, phase: Phase) {
    let state = match phase {
        Phase::Closed => 0,
        Phase::Open => 1,
        Phase::HalfOpen => 2,
    };
    gauge!(
        PATH_STATE,
        "region" => region.name(), "path" => path_label(upstream)
    )
    .set(state);
}
pub(crate) fn path_changed(region: Region, upstream: Upstream, transition: &Transition) {
    let transition = match transition {
        Transition::None => return,
        Transition::Opened => "opened",
        Transition::ProbeFailed => "probe_failed",
        Transition::Recovered => "recovered",
    };
    transitions(region, upstream, transition).increment(1);
}
fn transitions(region: Region, upstream: Upstream, transition: &'static str) -> Counter {
    counter!(
        PATH_TRANSITIONS,
        "region" => region.name(), "path" => path_label(upstream), "transition" => transition
    )
}
fn path_label(upstream: Upstream) -> &'static str {
    match upstream {
        Upstream::Game => "game",
        Upstream::Sdk => "sdk",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The game can invent a code at any time, and what a code says must not become a label.
    #[test]
    fn a_code_of_the_game_becomes_one_of_a_fixed_set() {
        let written = sirius_testkit::metrics::Metrics::collect();
        for code in [
            "UNDER_MAINTENANCE",
            "MASTER_VERSION_MISMATCH",
            "CLIENT_UPDATE_REQUIRED",
            "CONCURRENT_DEVICE",
            "AEGIS_BLOCKED",
            "AEGIS_CHALLENGE",
            "BAN_ACCOUNT",
            "TOKEN_EXPIRED",
            "PLAYER_NOT_FOUND",
            "PLAYER_1234567890",
            "SOMETHING_NEW",
            "",
        ] {
            answered_with(Region::Jp, RpcKind::Authenticated, code);
        }
        let expected = [
            ("AEGIS", 2),
            ("BAN", 1),
            ("CLIENT_UPDATE_REQUIRED", 1),
            ("CONCURRENT_DEVICE", 1),
            ("MASTER_VERSION_MISMATCH", 1),
            ("PLAYER_NOT", 1),
            ("TOKEN", 1),
            ("UNDER_MAINTENANCE", 1),
            ("other", 3),
        ]
        .map(|(code, count)| {
            format!(
                "sirius_game_error_codes_total{{region=\"jp\",kind=\"authenticated\",code=\"{code}\"}} \
                 {count}"
            )
        });
        assert_eq!(written.samples("sirius_"), expected);
    }
}
