//! Which versions the requests state and when a Version call has to renew them. Rules only: every
//! event and every question says when it happens, and nothing here waits, sends or logs.
use crate::{
    codes::{CLIENT_UPDATE_REQUIRED, MASTER_VERSION_MISMATCH},
    kind::{MasterVersion, RpcKind},
};
use sirius_core::family::Family;
use std::time::Duration;
use tokio::time::Instant;

/// Wait between Master version refreshes that failed or did not change the version.
const RETRY: Duration = Duration::from_secs(30);

/// What a call needs before its RPC can carry usable version headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VersionNeed {
    Fresh,
    /// No version yet: an authenticated call cannot be sent without one.
    Required,
    /// Too old or reported stale; `wait` when stale, so callers do not repeat the stale header.
    Refresh {
        wait: bool,
    },
}
/// The versions that one request states. A header without a version is left out.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct VersionHeaders {
    pub(crate) master: Option<String>,
    pub(crate) resource: Option<String>,
}
/// Something about the versions that an answer has just made known.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Signal {
    /// The game no longer accepts the Master version that the requests state.
    StaleMaster,
    /// The game no longer accepts the version of the client.
    OutdatedClient,
}
/// What a Version call has achieved.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Renewal {
    Accepted,
    /// The game still announces the version that it called stale.
    StillStale,
}
/// The only owner of the two versions. A Version answer is their only source: they are taken over
/// together, and never from a refusal, which names a version too.
pub(crate) struct VersionState {
    family: Family,
    /// Age after which the versions are renewed.
    max_age: Duration,
    master: Option<String>,
    resource: Option<String>,
    fresh_until: Option<Instant>,
    /// The game answered `MASTER_VERSION_MISMATCH` to `master`.
    suspect: bool,
    /// No refresh before this instant (after a failed refresh, or one that did not change the
    /// version the game called stale).
    retry_at: Option<Instant>,
    /// `CLIENT_UPDATE_REQUIRED` was reported and no gRPC success has been seen since.
    client_outdated: bool,
}
impl VersionState {
    pub(crate) fn new(family: Family, max_age: Duration) -> Self {
        Self {
            family,
            max_age,
            master: None,
            resource: None,
            fresh_until: None,
            suspect: false,
            retry_at: None,
            client_outdated: false,
        }
    }
    pub(crate) fn master(&self) -> Option<&str> {
        self.master.as_deref()
    }
    pub(crate) fn resource(&self) -> Option<&str> {
        self.resource.as_deref()
    }
    /// Whether the game demands a newer client. Any call that succeeds ends that.
    pub(crate) fn client_outdated(&self) -> bool {
        self.client_outdated
    }
    /// Authenticated calls need the Master version (and, on Global, the resource version).
    /// Versions older than the maximum age, or reported stale by the game, are due for a refresh
    /// unless a failed refresh is still backing off. Version itself and PlayerLogin never wait
    /// for one.
    pub(crate) fn need(&self, kind: RpcKind, now: Instant) -> VersionNeed {
        if matches!(kind, RpcKind::Version | RpcKind::PlayerLogin) {
            return VersionNeed::Fresh;
        }
        let missing = self.master.is_none()
            || (self.family.requires_resource_version() && self.resource.is_none());
        if missing && kind == RpcKind::Authenticated {
            return VersionNeed::Required;
        }
        if self.master.is_none() || self.retry_at.is_some_and(|at| now < at) {
            return VersionNeed::Fresh;
        }
        if self.suspect {
            VersionNeed::Refresh { wait: true }
        } else if self.fresh_until.is_none_or(|at| now >= at) {
            VersionNeed::Refresh { wait: false }
        } else {
            VersionNeed::Fresh
        }
    }
    /// What a request of this kind states.
    pub(crate) fn headers(&self, kind: RpcKind) -> VersionHeaders {
        let rules = kind.headers(self.family);
        let master = match rules.master_version {
            MasterVersion::Always => true,
            MasterVersion::UnlessStale => !self.suspect,
            MasterVersion::Never => false,
        };
        VersionHeaders {
            master: self.master.clone().filter(|_| master),
            resource: self.resource.clone().filter(|_| rules.resource_version),
        }
    }
    /// An answer to a request that stated `sent` as its Master version. Returns what the caller
    /// has not been told yet.
    pub(crate) fn answered(
        &mut self,
        grpc_status: Option<u16>,
        code: Option<&str>,
        sent: Option<&str>,
    ) -> Option<Signal> {
        match code {
            // Only a mismatch for the version still in use: a late answer to a replaced header
            // says nothing about the current one.
            Some(MASTER_VERSION_MISMATCH)
                if !self.suspect && sent.is_some() && sent == self.master() =>
            {
                self.suspect = true;
                Some(Signal::StaleMaster)
            }
            Some(CLIENT_UPDATE_REQUIRED) if !self.client_outdated => {
                self.client_outdated = true;
                Some(Signal::OutdatedClient)
            }
            _ => {
                if grpc_status == Some(0) {
                    self.client_outdated = false;
                }
                None
            }
        }
    }
    /// A Version call succeeded.
    pub(crate) fn renewed(
        &mut self,
        master: String,
        resource: Option<String>,
        now: Instant,
    ) -> Renewal {
        let renewal = if self.suspect && self.master() == Some(&*master) {
            // Do not refresh on every mismatch.
            self.retry_at = Some(now + RETRY);
            Renewal::StillStale
        } else {
            self.retry_at = None;
            Renewal::Accepted
        };
        self.suspect = false;
        self.fresh_until = Some(now + self.max_age);
        self.master = Some(master);
        self.resource = resource;
        renewal
    }
    /// A refresh failed: the versions stay in use until it is tried again.
    pub(crate) fn refresh_failed(&mut self, now: Instant) {
        self.retry_at = Some(now + RETRY);
    }
    /// Another protocol bundle is active, so the versions have to be asked for with it. That the
    /// game wants another client stays known.
    pub(crate) fn forget(&mut self) {
        *self = Self {
            client_outdated: self.client_outdated,
            ..Self::new(self.family, self.max_age)
        };
    }
    /// (time until the versions are due for a refresh, suspect, retry window active).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn for_test(&self, now: Instant) -> (Option<Duration>, bool, bool) {
        let due = self.fresh_until.map(|at| at.saturating_duration_since(now));
        (due, self.suspect, self.retry_at.is_some_and(|at| at > now))
    }
    /// Moves every deadline `by` into the past.
    #[cfg(test)]
    pub(crate) fn age_for_test(&mut self, by: Duration) {
        let back = |at: Instant| at.checked_sub(by).expect("monotonic clock");
        self.fresh_until = self.fresh_until.map(back);
        self.retry_at = self.retry_at.map(back);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_AGE: Duration = Duration::from_secs(600);
    const ALL: [RpcKind; 4] = [
        RpcKind::Version,
        RpcKind::Anonymous,
        RpcKind::Authenticated,
        RpcKind::PlayerLogin,
    ];
    const REFRESH: VersionNeed = VersionNeed::Refresh { wait: false };
    const REPLACE: VersionNeed = VersionNeed::Refresh { wait: true };

    enum Event {
        /// Only time passes.
        Nothing,
        /// A Version answer names this version.
        Version(&'static str, Renewal),
        /// `MASTER_VERSION_MISMATCH` to a request that stated this version.
        Mismatch(Option<&'static str>, Option<Signal>),
        RefreshFailed,
        ProtocolReplaced,
    }
    use Event::{Mismatch, Nothing, ProtocolReplaced, RefreshFailed, Version};

    /// Second, event, what an authenticated call needs afterwards and the version that such a call
    /// and a Version call state.
    type Step = (
        u64,
        Event,
        VersionNeed,
        Option<&'static str>,
        Option<&'static str>,
    );

    fn play(name: &str, steps: Vec<Step>) {
        let start = Instant::now();
        let mut state = VersionState::new(Family::Jp, MAX_AGE);
        for (second, event, need, call, version_call) in steps {
            let now = start + Duration::from_secs(second);
            match event {
                Nothing => {}
                Version(version, renewal) => {
                    assert_eq!(state.renewed(version.into(), None, now), renewal);
                }
                Mismatch(sent, signal) => {
                    let answered = state.answered(Some(16), Some(MASTER_VERSION_MISMATCH), sent);
                    assert_eq!(answered, signal, "{name} {second}");
                }
                RefreshFailed => state.refresh_failed(now),
                ProtocolReplaced => state.forget(),
            }
            let context = format!("{name}, second {second}");
            assert_eq!(state.need(RpcKind::Authenticated, now), need, "{context}");
            let stated = |kind| state.headers(kind).master;
            assert_eq!(stated(RpcKind::Authenticated).as_deref(), call, "{context}");
            assert_eq!(
                stated(RpcKind::Version).as_deref(),
                version_call,
                "{context}"
            );
        }
    }

    #[test]
    fn versions_are_renewed_by_age_by_refusal_and_not_too_often() {
        use Renewal::{Accepted, StillStale};
        use VersionNeed::{Fresh, Required};
        let stale = || Some(Signal::StaleMaster);
        let (v1, v2) = (Some("v1"), Some("v2"));
        play(
            "age",
            vec![
                (0, Nothing, Required, None, None),
                (0, Version("v1", Accepted), Fresh, v1, v1),
                (599, Nothing, Fresh, v1, v1),
                (600, Nothing, REFRESH, v1, v1),
                (605, Version("v1", Accepted), Fresh, v1, v1),
                (1204, Nothing, Fresh, v1, v1),
                (1205, Nothing, REFRESH, v1, v1),
            ],
        );
        play(
            "called stale and replaced",
            vec![
                (0, Version("v1", Accepted), Fresh, v1, v1),
                (10, Mismatch(v1, stale()), REPLACE, v1, None),
                // Calls that were under way at the same time.
                (10, Mismatch(v1, None), REPLACE, v1, None),
                (11, Version("v2", Accepted), Fresh, v2, v2),
                (12, Mismatch(v1, None), Fresh, v2, v2),
                (12, Mismatch(None, None), Fresh, v2, v2),
                (13, Mismatch(v2, stale()), REPLACE, v2, None),
            ],
        );
        play(
            "called stale but announced again",
            vec![
                (0, Version("v1", Accepted), Fresh, v1, v1),
                (10, Mismatch(v1, stale()), REPLACE, v1, None),
                (11, Version("v1", StillStale), Fresh, v1, v1),
                (12, Mismatch(v1, stale()), Fresh, v1, None),
                (40, Nothing, Fresh, v1, None),
                (41, Nothing, REPLACE, v1, None),
                (42, Version("v2", Accepted), Fresh, v2, v2),
                (601, Nothing, Fresh, v2, v2),
            ],
        );
        play(
            "failed refreshes",
            vec![
                (0, Version("v1", Accepted), Fresh, v1, v1),
                (600, RefreshFailed, Fresh, v1, v1),
                (629, Nothing, Fresh, v1, v1),
                (630, Nothing, REFRESH, v1, v1),
                (631, Mismatch(v1, stale()), REPLACE, v1, None),
                (632, RefreshFailed, Fresh, v1, None),
                (662, Nothing, REPLACE, v1, None),
                (663, Version("v1", StillStale), Fresh, v1, v1),
                (693, Nothing, Fresh, v1, v1),
            ],
        );
        play(
            "another protocol",
            vec![
                (0, Version("v1", Accepted), Fresh, v1, v1),
                (10, Mismatch(v1, stale()), REPLACE, v1, None),
                (11, RefreshFailed, Fresh, v1, None),
                (12, ProtocolReplaced, Required, None, None),
                // An answer to the old protocol says nothing about the new one.
                (13, Mismatch(v1, None), Required, None, None),
                (14, Version("v1", Accepted), Fresh, v1, v1),
            ],
        );
    }

    #[test]
    fn each_kind_waits_only_for_the_versions_that_it_has_to_state() {
        use VersionNeed::{Fresh, Required};
        let now = Instant::now();
        for family in [Family::Jp, Family::Global] {
            let global = family == Family::Global;
            let without_resource = if global { Required } else { Fresh };
            let needs = |state: &VersionState, now| ALL.map(|kind| state.need(kind, now));
            let mut state = VersionState::new(family, MAX_AGE);
            assert_eq!(needs(&state, now), [Fresh, Fresh, Required, Fresh]);
            state.renewed("v1".into(), None, now);
            let expected = [Fresh, Fresh, without_resource, Fresh];
            assert_eq!(needs(&state, now), expected, "{family:?}");
            state.renewed("v1".into(), Some("r1".into()), now);
            assert_eq!(needs(&state, now), [Fresh; 4]);
            assert_eq!(
                needs(&state, now + MAX_AGE),
                [Fresh, REFRESH, REFRESH, Fresh]
            );
            state.answered(Some(16), Some(MASTER_VERSION_MISMATCH), Some("v1"));
            assert_eq!(needs(&state, now), [Fresh, REPLACE, REPLACE, Fresh]);
            // What the four kinds state about both versions, known and called stale.
            let stated = ALL.map(|kind| {
                let headers = state.headers(kind);
                (headers.master.is_some(), headers.resource.is_some())
            });
            let expected = [
                (false, false),
                (true, false),
                (true, global),
                (false, false),
            ];
            assert_eq!(stated, expected, "{family:?}");
        }
    }

    #[test]
    fn an_outdated_client_is_reported_once_until_a_call_succeeds() {
        let outdated = Some(CLIENT_UPDATE_REQUIRED);
        let mut state = VersionState::new(Family::Jp, MAX_AGE);
        let mut answered = |status, code| state.answered(Some(status), code, None);
        assert_eq!(answered(16, outdated), Some(Signal::OutdatedClient));
        assert_eq!(answered(16, outdated), None);
        // Neither another failure nor another protocol makes the client newer.
        assert_eq!(answered(14, None), None);
        assert_eq!(answered(16, outdated), None);
        state.forget();
        let mut answered = |status, code| state.answered(Some(status), code, None);
        assert_eq!(answered(16, outdated), None);
        assert!(state.client_outdated());
        let mut answered = |status, code| state.answered(Some(status), code, None);
        assert_eq!(answered(0, None), None);
        assert!(!state.client_outdated());
        let mut answered = |status, code| state.answered(Some(status), code, None);
        assert_eq!(answered(16, outdated), Some(Signal::OutdatedClient));
        // The versions have nothing to do with it.
        assert_eq!(state.headers(RpcKind::Anonymous), VersionHeaders::default());
    }
}
