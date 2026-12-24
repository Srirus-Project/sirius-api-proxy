//! What the answers of the game have said so far. One lock guards all of it, so that the versions,
//! the CDN and the snapshot that a reader sees belong together.
//!
//! The state changes through the events below only. Each of them changes everything it concerns,
//! the staleness of the snapshot included, so no caller can forget a part or release the lock in
//! between.
use crate::{
    catalog::resource_version_component,
    codes::{header, UNDER_MAINTENANCE},
    unknown::Findings,
    version::{Renewal, Signal, VersionState},
};
use chrono::{DateTime, Utc};
use hyper::header::HeaderMap;
use sirius_core::family::Family;
use sirius_internal::{observation::Observation, snapshot::ResourceSnapshot};
use sirius_protocol::{Unknown, Unknowns};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::Instant;

/// The CDN as the answers announced it. What an answer leaves out is as before.
#[derive(Clone)]
pub(crate) struct Cdn {
    pub(crate) root: String,
    /// Whether the configured credential of `root` is the one that the game uses.
    pub(crate) credential_valid: bool,
}
/// An answer beside its message.
pub(crate) struct Report<'a> {
    /// The headers together with the trailers.
    pub(crate) metadata: &'a HeaderMap,
    pub(crate) grpc_status: Option<u16>,
    /// The `x-sirius-error-code`.
    pub(crate) code: Option<&'a str>,
    /// The `x-master-version` of the request.
    pub(crate) sent_version: Option<&'a str>,
}
/// The state right after one answer, before any other answer.
#[derive(Clone)]
pub(crate) struct Observed {
    pub(crate) cdn: Cdn,
    pub(crate) maintenance: bool,
}
/// The part of an [`Observation`] that every answer replaces. The versions are not here:
/// [`VersionState`] has them.
#[derive(Default)]
struct LastAnswer {
    observed_at: Option<DateTime<Utc>>,
    grpc_status: Option<u16>,
    application_code: Option<String>,
    server_time: Option<String>,
    maintenance: bool,
}
pub(crate) struct State {
    family: Family,
    version: VersionState,
    last: LastAnswer,
    /// See [`Self::succeeded`]. It outlives a protocol bundle.
    succeeded_at: Option<DateTime<Utc>>,
    cdn: Cdn,
    /// Whether an answer has named a root or a credential. Until then `cdn` is the configured default.
    cdn_named: bool,
    snapshot: Option<ResourceSnapshot>,
    snapshot_stale: bool,
    /// See [`Self::global_version`].
    global_version: Option<(String, DateTime<Utc>)>,
    /// Global only: last catalog `.hash` attempt as (root, resource version, hash or failure,
    /// attempted at). Failures are remembered too, so polling cannot multiply CDN requests.
    pub(crate) catalog_hash: Option<(String, String, Option<String>, Instant)>,
    findings: Findings,
}
impl State {
    /// Before the first answer.
    pub(crate) fn new(family: Family, version_max_age: Duration, cdn: Cdn) -> Self {
        Self {
            family,
            version: VersionState::new(family, version_max_age),
            last: LastAnswer::default(),
            succeeded_at: None,
            cdn,
            cdn_named: false,
            snapshot: None,
            snapshot_stale: true,
            global_version: None,
            catalog_hash: None,
            findings: Findings::default(),
        }
    }
    /// The last answer and the versions that the requests state.
    pub(crate) fn observation(&self) -> Observation {
        let last = &self.last;
        Observation {
            observed_at: last.observed_at,
            grpc_status: last.grpc_status,
            application_code: last.application_code.clone(),
            server_time: last.server_time.clone(),
            maintenance: last.maintenance,
            master_version: self.version.master().map(str::to_owned),
            resource_version: self.version.resource().map(str::to_owned),
        }
    }
    pub(crate) fn version(&self) -> &VersionState {
        &self.version
    }
    pub(crate) fn cdn(&self) -> &Cdn {
        &self.cdn
    }
    /// Whether the game has named a CDN or a credential for which none is configured.
    pub(crate) fn cdn_unapproved(&self) -> bool {
        self.cdn_named && !self.cdn.credential_valid
    }
    pub(crate) fn maintenance(&self) -> bool {
        self.last.maintenance
    }
    /// Whether the game answered the last call without an error, outside of maintenance.
    pub(crate) fn succeeding(&self) -> bool {
        !self.last.maintenance && self.last.grpc_status == Some(0)
    }
    /// When a call last succeeded.
    pub(crate) fn succeeded_at(&self) -> Option<DateTime<Utc>> {
        self.succeeded_at
    }
    pub(crate) fn snapshot(&self) -> Option<&ResourceSnapshot> {
        self.snapshot.as_ref()
    }
    /// Whether something has happened that the snapshot does not know.
    pub(crate) fn snapshot_stale(&self) -> bool {
        self.snapshot_stale
    }
    /// Global only: body `resourceVersion` of the last successful VERSION response and when it
    /// was observed. `unknown` or unsafe values are never recorded.
    pub(crate) fn global_version(&self) -> Option<&(String, DateTime<Utc>)> {
        self.global_version.as_ref()
    }

    /// What the answers contained and the active protocol bundle does not define.
    pub(crate) fn findings(&self) -> &Findings {
        &self.findings
    }

    /// An answer arrived, whatever it says. `cdn_secrets` are the configured credentials by root.
    pub(crate) fn answered(
        &mut self,
        report: &Report<'_>,
        cdn_secrets: &BTreeMap<String, String>,
        now: DateTime<Utc>,
    ) -> (Observed, Option<Signal>) {
        let Report {
            metadata,
            grpc_status,
            code,
            sent_version,
        } = *report;
        self.last = LastAnswer {
            observed_at: Some(now),
            grpc_status,
            application_code: code.map(str::to_owned),
            server_time: header(metadata, "x-server-time")
                .filter(|v| DateTime::parse_from_rfc3339(v).is_ok())
                .map(str::to_owned),
            maintenance: code == Some(UNDER_MAINTENANCE),
        };
        let signal = self.version.answered(grpc_status, code, sent_version);
        if grpc_status != Some(0) {
            self.snapshot_stale = true;
        }
        if let Some(root) = header(metadata, "x-sirius-env") {
            self.cdn_named = true;
            if root != self.cdn.root {
                self.snapshot_stale = true;
                self.cdn.credential_valid = false;
            }
            self.cdn.root = root.to_owned();
        }
        if let Some(credential) = header(metadata, "x-sirius-cred") {
            self.cdn_named = true;
            let configured = cdn_secrets.get(&self.cdn.root);
            self.cdn.credential_valid = configured.is_some_and(|c| c == credential);
            if !self.cdn.credential_valid {
                self.snapshot_stale = true;
            }
        }
        let observed = Observed {
            cdn: self.cdn.clone(),
            maintenance: self.last.maintenance,
        };
        (observed, signal)
    }
    /// The message of an answer was decoded and is what the call asked for, outside of maintenance.
    /// [`Self::answered`] cannot know that: the status says nothing about the message.
    pub(crate) fn succeeded(&mut self, now: DateTime<Utc>) {
        self.succeeded_at = Some(now);
    }
    /// A call ended without a usable answer.
    pub(crate) fn unanswered(&mut self, now: DateTime<Utc>) {
        self.snapshot_stale = true;
        self.last.grpc_status = None;
        self.last.observed_at = Some(now);
    }
    /// A Version call succeeded. `resource` is from its body: Global answers carry
    /// `x-asset-version: unknown`.
    pub(crate) fn version_renewed(
        &mut self,
        master: String,
        resource: Option<String>,
        now: Instant,
        observed_at: DateTime<Utc>,
    ) -> Renewal {
        if self.family.builds_snapshots_from_catalog() {
            self.global_version = resource
                .clone()
                .filter(|v| resource_version_component(v))
                .map(|v| (v, observed_at));
            self.snapshot_stale = true;
        }
        self.version.renewed(master, resource, now)
    }
    pub(crate) fn version_refresh_failed(&mut self, now: Instant) {
        self.version.refresh_failed(now);
    }
    /// Another protocol bundle is active. The game has not answered to it yet.
    pub(crate) fn protocol_replaced(&mut self) {
        self.last = LastAnswer::default();
        self.version.forget();
        self.global_version = None;
        self.snapshot_stale = true;
        self.findings = Findings::default();
    }
    /// An answer of `route` was decoded by a codec that does not tell what it leaves out. Returns
    /// whether it is to be looked through: see [`Findings::look_due`].
    pub(crate) fn look_due(&mut self, route: &str, now: Instant) -> bool {
        self.findings.look_due(route, now)
    }
    /// An answer contained what the protocol bundle does not define. Returns what is new.
    pub(crate) fn unknown_found(&mut self, found: Unknowns) -> Vec<Unknown> {
        self.findings.add(found)
    }
    /// The game announced another snapshot than the known one, or did so unreadably.
    pub(crate) fn snapshot_outdated(&mut self) {
        self.snapshot_stale = true;
    }
    pub(crate) fn snapshot_taken(&mut self, snapshot: ResourceSnapshot) {
        self.snapshot = Some(snapshot);
        self.snapshot_stale = false;
    }
    #[cfg(test)]
    pub(crate) fn version_for_test(&mut self) -> &mut VersionState {
        &mut self.version
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes::MASTER_VERSION_MISMATCH;
    use sirius_core::region::Region;

    const ROOT: &str = "https://cdn.example";

    fn state(family: Family) -> State {
        let cdn = Cdn {
            root: ROOT.into(),
            credential_valid: true,
        };
        State::new(family, Duration::from_secs(600), cdn)
    }
    fn snapshot() -> ResourceSnapshot {
        ResourceSnapshot {
            schema_version: 2,
            region: Region::Jp,
            environment: "release".into(),
            platform: "iOS",
            client_version: "1.0.3".into(),
            protocol_version: "1.0.3".into(),
            master_version: None,
            resource_version: "r1".into(),
            platform_hash: "hash".into(),
            effective_cdn_root: ROOT.into(),
            credential_ref: "CDN".into(),
            observed_at: Utc::now(),
            source: "remote",
            catalog_layout: None,
            catalog_url: None,
            bundle_base_url: None,
            cdn_authorization: None,
        }
    }
    /// An answer to a request that stated `v1`.
    fn answer(state: &mut State, status: u16, headers: &[(&'static str, &str)]) -> Observed {
        let headers = headers.iter();
        let metadata = headers
            .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()))
            .collect::<HeaderMap>();
        let report = Report {
            metadata: &metadata,
            grpc_status: Some(status),
            code: header(&metadata, "x-sirius-error-code"),
            sent_version: Some("v1"),
        };
        let secrets = BTreeMap::from([(ROOT.into(), "configured".into())]);
        state.answered(&report, &secrets, Utc::now()).0
    }

    /// The event itself marks the snapshot: no caller has a chance to do it later, or not at all.
    #[test]
    fn every_event_decides_about_the_snapshot_itself() {
        let renew = |state: &mut State| {
            state.version_renewed(
                "v1".into(),
                Some("1.0.4".into()),
                Instant::now(),
                Utc::now(),
            );
        };
        type Event = Box<dyn Fn(&mut State)>;
        let answered = |status, headers: &'static [(&'static str, &'static str)]| -> Event {
            Box::new(move |state| {
                answer(state, status, headers);
            })
        };
        let events: [(&str, Event, bool); 12] = [
            ("an answer", answered(0, &[]), false),
            (
                "a success",
                Box::new(|state| state.succeeded(Utc::now())),
                false,
            ),
            (
                "the known CDN",
                answered(
                    0,
                    &[("x-sirius-env", ROOT), ("x-sirius-cred", "configured")],
                ),
                false,
            ),
            (
                "another CDN",
                answered(0, &[("x-sirius-env", "https://other.example")]),
                true,
            ),
            (
                "another credential",
                answered(0, &[("x-sirius-cred", "rotated")]),
                true,
            ),
            ("a failure", answered(13, &[]), true),
            (
                "a stale Master version",
                answered(16, &[("x-sirius-error-code", MASTER_VERSION_MISMATCH)]),
                true,
            ),
            (
                "no answer",
                Box::new(|state| state.unanswered(Utc::now())),
                true,
            ),
            // The snapshot of JP comes with the same answer and is judged there.
            ("a Version answer", Box::new(renew), false),
            (
                "a failed refresh",
                Box::new(|state| state.version_refresh_failed(Instant::now())),
                false,
            ),
            (
                "another protocol",
                Box::new(|state| state.protocol_replaced()),
                true,
            ),
            (
                "another announced snapshot",
                Box::new(|state| state.snapshot_outdated()),
                true,
            ),
        ];
        for (name, event, stale) in events {
            let mut state = state(Family::Jp);
            assert!(state.snapshot_stale());
            state.snapshot_taken(snapshot());
            assert!(!state.snapshot_stale());
            event(&mut state);
            assert_eq!(state.snapshot_stale(), stale, "{name}");
            assert!(state.snapshot().is_some(), "{name}");
        }
        // A Global snapshot is built from the Version body, so each one asks for another.
        let mut state = state(Family::Global);
        state.snapshot_taken(snapshot());
        renew(&mut state);
        assert!(state.snapshot_stale());
        assert_eq!(state.global_version().unwrap().0, "1.0.4");
        state.version_renewed(
            "v1".into(),
            Some("unknown".into()),
            Instant::now(),
            Utc::now(),
        );
        assert!(state.global_version().is_none());
    }

    #[test]
    fn the_observation_shows_the_versions_that_the_requests_state() {
        let mut state = state(Family::Global);
        assert_eq!(state.observation().master_version, None);
        let maintenance = [
            ("x-sirius-error-code", UNDER_MAINTENANCE),
            ("x-server-time", "2026-12-24T00:00:00Z"),
        ];
        let observed = answer(&mut state, 0, &maintenance);
        assert!(observed.maintenance && !state.succeeding());
        state.version_renewed("v1".into(), Some("r1".into()), Instant::now(), Utc::now());
        let seen = state.observation();
        assert_eq!(seen.master_version.as_deref(), state.version().master());
        assert_eq!(seen.master_version.as_deref(), Some("v1"));
        assert_eq!(seen.resource_version.as_deref(), Some("r1"));
        assert_eq!(seen.application_code.as_deref(), Some(UNDER_MAINTENANCE));
        assert_eq!(seen.server_time.as_deref(), Some("2026-12-24T00:00:00Z"));
        // A call without an answer leaves everything but its own part.
        state.unanswered(Utc::now());
        let seen = state.observation();
        assert_eq!((seen.grpc_status, seen.maintenance), (None, true));
        assert_eq!(seen.master_version.as_deref(), Some("v1"));
        // The next answer replaces what the last one said, and not the versions.
        answer(&mut state, 0, &[("x-server-time", "yesterday")]);
        let seen = state.observation();
        assert!(state.succeeding() && seen.application_code.is_none());
        assert_eq!(seen.server_time, None);
        assert_eq!(seen.resource_version.as_deref(), Some("r1"));
        state.protocol_replaced();
        let seen = state.observation();
        assert!(seen.observed_at.is_none() && seen.master_version.is_none());
        assert_eq!((seen.grpc_status, seen.resource_version), (None, None));
    }

    #[test]
    fn the_last_success_outlives_everything_but_the_next_one() {
        let mut state = state(Family::Jp);
        // An answer without an error is not yet a success.
        answer(&mut state, 0, &[]);
        assert_eq!(state.succeeded_at(), None);
        let first = Utc::now();
        state.succeeded(first);
        answer(&mut state, 13, &[]);
        answer(&mut state, 0, &[("x-sirius-error-code", UNDER_MAINTENANCE)]);
        answer(&mut state, 0, &[]);
        state.unanswered(Utc::now());
        state.protocol_replaced();
        assert_eq!(state.succeeded_at(), Some(first));
        let second = first + Duration::from_secs(1);
        state.succeeded(second);
        assert_eq!(state.succeeded_at(), Some(second));
    }
}
