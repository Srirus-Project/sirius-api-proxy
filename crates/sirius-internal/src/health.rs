//! What the regions of a service tell about themselves: the document of `GET /health/regions`, the
//! reasons why a region is degraded, and from when on a worker counts as failing. The API and the
//! registry fill it, and monitoring systems read it.
//!
//! Everything in it is a number, a time or a word from a closed set, so it can be shown to the public:
//! no name of an account, no player, no address and no version gets here.
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Serialize, Serializer};
use sirius_core::future::BoxFuture;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Why a region is degraded. The order here is the one of the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The game refuses the configured client version.
    ClientUpdateRequired,
    /// There are accounts, and none of them can be used now.
    NoAvailableAccount,
    GamePathOpen,
    SdkPathOpen,
    /// The game uses another credential for the CDN than the configured one.
    CdnCredentialUnapproved,
    MasterUpdateFailing,
    MasterSyncFailing,
    /// The snapshots do not get to a Git remote, to a database or to where a registry serves them.
    MasterPublicationFailing,
    AssetDispatchFailing,
}

/// The failures in a row from which on a worker counts as failing. One or two can be a restart of the
/// other side.
const PERSISTENT: u32 = 3;

/// How far a worker has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Passes {
    /// Since the last success.
    pub consecutive_failures: u32,
    #[serde(serialize_with = "time")]
    pub last_success_at: Option<DateTime<Utc>>,
}
fn time<S: Serializer>(at: &Option<DateTime<Utc>>, serializer: S) -> Result<S::Ok, S::Error> {
    let at = at.map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true));
    at.serialize(serializer)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Ok,
    Degraded,
    /// Nobody has asked the region for anything yet, and none of its workers has ended a pass.
    NotObserved,
}

/// What one region has found out about itself. It begins without any observation.
#[derive(Clone, Debug, Default)]
pub struct Region {
    observed: bool,
    maintenance: bool,
    reasons: BTreeSet<Reason>,
    last_success_at: Option<DateTime<Utc>>,
    workers: BTreeMap<&'static str, Passes>,
}
impl Region {
    /// The region has tried to do its work, however that went.
    pub fn observed(&mut self) {
        self.observed = true;
    }
    /// The game is under maintenance. This is shown and is no reason to be degraded.
    pub fn under_maintenance(&mut self) {
        self.maintenance = true;
    }
    pub fn degraded(&mut self, reason: Reason) {
        self.reasons.insert(reason);
    }
    /// The work that the region is there for was last done `at` this time.
    pub fn succeeded(&mut self, at: Option<DateTime<Utc>>) {
        self.last_success_at = at;
    }
    /// Adds the worker `name`. `reason` holds as soon as it keeps failing.
    pub fn worker(&mut self, name: &'static str, passes: Passes, reason: Reason) {
        if passes != Passes::default() {
            self.observed();
        }
        if passes.consecutive_failures >= PERSISTENT {
            self.degraded(reason);
        }
        self.workers.insert(name, passes);
    }
    fn state(&self) -> State {
        match (self.reasons.is_empty(), self.observed || self.maintenance) {
            (false, _) => State::Degraded,
            (true, true) => State::Ok,
            (true, false) => State::NotObserved,
        }
    }
}
/// Its own type, so that no part of a region is shown before somebody has decided that it may be.
#[derive(Serialize)]
struct Shown {
    state: State,
    reasons: BTreeSet<Reason>,
    maintenance: bool,
    #[serde(serialize_with = "time")]
    last_success_at: Option<DateTime<Utc>>,
    workers: BTreeMap<&'static str, Passes>,
}
impl From<Region> for Shown {
    fn from(region: Region) -> Self {
        Self {
            state: region.state(),
            reasons: region.reasons,
            maintenance: region.maintenance,
            last_success_at: region.last_success_at,
            workers: region.workers,
        }
    }
}
/// The whole answer. The regions have a `state` and not a `status`, so that a monitor that can only look
/// for a text finds `"status":"ok"` once or not at all.
#[derive(Serialize)]
pub struct Document {
    status: State,
    regions: BTreeMap<&'static str, Shown>,
}
impl Document {
    fn new(regions: BTreeMap<&'static str, Shown>) -> Self {
        let mut states = regions.values().map(|region| region.state);
        let status = match states.any(|state| state == State::Degraded) {
            true => State::Degraded,
            false => State::Ok,
        };
        Self { status, regions }
    }
}

/// Asks one region. It is asynchronous, because the parts that know the answer are behind locks.
pub type Probe = Arc<dyn Fn() -> BoxFuture<'static, Region> + Send + Sync>;

/// The regions of a service by their names.
#[derive(Clone)]
pub struct Probes(Arc<[(&'static str, Probe)]>);
impl FromIterator<(&'static str, Probe)> for Probes {
    fn from_iter<I: IntoIterator<Item = (&'static str, Probe)>>(probes: I) -> Self {
        Self(probes.into_iter().collect())
    }
}
impl Probes {
    /// Asks all of them.
    pub async fn document(self) -> Document {
        let mut regions = BTreeMap::new();
        for (name, probe) in &*self.0 {
            regions.insert(*name, Shown::from(probe().await));
        }
        Document::new(regions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const NOON: &str = "2026-12-25T12:00:00Z";
    fn noon() -> Option<DateTime<Utc>> {
        Some(NOON.parse().unwrap())
    }
    fn region(make: impl FnOnce(&mut Region)) -> Region {
        let mut region = Region::default();
        make(&mut region);
        region
    }
    async fn document(regions: Vec<(&'static str, Region)>) -> Value {
        let probes = regions.into_iter().map(|(name, region)| {
            let probe: Probe = Arc::new(move || {
                let region = region.clone();
                Box::pin(async move { region })
            });
            (name, probe)
        });
        let document = Probes::from_iter(probes).document().await;
        serde_json::to_value(document).unwrap()
    }

    #[tokio::test]
    async fn every_word_of_the_answer_is_fixed() {
        let idle = Region::default();
        let paused = region(|r| r.under_maintenance());
        let serving = region(|r| {
            r.observed();
            r.succeeded(noon());
            let passes = Passes {
                consecutive_failures: PERSISTENT - 1,
                last_success_at: noon(),
            };
            r.worker("master_update", passes, Reason::MasterUpdateFailing);
        });
        let broken = region(|r| {
            r.under_maintenance();
            for reason in [
                Reason::AssetDispatchFailing,
                Reason::MasterPublicationFailing,
                Reason::MasterSyncFailing,
                Reason::CdnCredentialUnapproved,
                Reason::SdkPathOpen,
                Reason::GamePathOpen,
                Reason::NoAvailableAccount,
                Reason::ClientUpdateRequired,
            ] {
                r.degraded(reason);
            }
            let passes = Passes {
                consecutive_failures: PERSISTENT,
                last_success_at: None,
            };
            r.worker("master_update", passes, Reason::MasterUpdateFailing);
        });
        let quiet = json!({"state":"not_observed","reasons":[],"maintenance":false,
            "last_success_at":null,"workers":{}});
        let regions = [("a", idle.clone()), ("b", paused), ("c", serving)];
        assert_eq!(
            document(regions.into()).await,
            json!({"status":"ok","regions":{
                "a":quiet,
                "b":{"state":"ok","reasons":[],"maintenance":true,"last_success_at":null,"workers":{}},
                "c":{"state":"ok","reasons":[],"maintenance":false,"last_success_at":NOON,"workers":{
                    "master_update":{"consecutive_failures":2,"last_success_at":NOON}
                }},
            }})
        );
        assert_eq!(
            document(vec![("a", idle), ("b", broken)]).await,
            json!({"status":"degraded","regions":{
                "a":quiet,
                "b":{
                    "state":"degraded",
                    "reasons":[
                        "client_update_required",
                        "no_available_account",
                        "game_path_open",
                        "sdk_path_open",
                        "cdn_credential_unapproved",
                        "master_update_failing",
                        "master_sync_failing",
                        "master_publication_failing",
                        "asset_dispatch_failing",
                    ],
                    "maintenance":true,
                    "last_success_at":null,
                    "workers":{"master_update":{"consecutive_failures":3,"last_success_at":null}},
                },
            }})
        );
    }

    /// As `docs/HEALTH.md` tells the operators.
    #[tokio::test]
    async fn a_monitor_can_look_for_one_text() {
        let answer = |region| async { document(vec![("a", region)]).await.to_string() };
        const TEXT: &str = r#""status":"ok""#;
        let working = region(Region::observed);
        assert_eq!(answer(working).await.matches(TEXT).count(), 1);
        let broken = region(|r| r.degraded(Reason::GamePathOpen));
        assert_eq!(answer(broken).await.matches(TEXT).count(), 0);
    }

    #[test]
    fn one_failure_is_an_observation_and_no_reason() {
        let after = |consecutive_failures| {
            let passes = Passes {
                consecutive_failures,
                last_success_at: None,
            };
            region(|r| r.worker("master_sync", passes, Reason::MasterSyncFailing)).state()
        };
        let states = [0, 1, 2, 3, 4].map(after);
        let expected = [
            State::NotObserved,
            State::Ok,
            State::Ok,
            State::Degraded,
            State::Degraded,
        ];
        assert_eq!(states, expected);
    }
}
