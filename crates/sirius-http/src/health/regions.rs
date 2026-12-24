//! `GET /health/regions`: whether every region can do its work.
//!
//! It is for a monitoring system and not for a load balancer. The answer is always 200, because a
//! region that waits for a new client version is no reason to restart the process. Everything in it is
//! a number, a time or a word from a closed set, so it can be shown to the public: no name of an
//! account, no player, no address and no version gets here.
use crate::{
    bearer::{self, Tokens},
    endpoints::Routes,
};
use axum::{
    http::{header::CACHE_CONTROL, HeaderValue},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize, Serializer};
use sirius_core::future::BoxFuture;
use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
    sync::Arc,
};

/// The section `region_health` of a service. Without it there is no route.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub access: Access,
}
/// Who may ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Public,
    /// Whoever has an internal token of the service.
    Internal,
}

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
struct Document {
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

impl Config {
    /// Adds the route for the regions in `probes` to those of a service. `internal` are the tokens that
    /// open it where not everybody may ask.
    pub fn open(self, routes: &mut Routes, probes: Vec<(&'static str, Probe)>, internal: Tokens) {
        let (group, tokens) = match self.access {
            Access::Public => (&mut routes.everywhere, None),
            Access::Internal => (&mut routes.internal, Some(internal)),
        };
        *group = mem::take(group).merge(router(probes, tokens));
    }
}
/// The route for the regions in `probes`. Without `tokens` everybody may ask.
pub fn router(probes: Vec<(&'static str, Probe)>, tokens: Option<Tokens>) -> Router {
    let probes: Arc<[_]> = probes.into();
    let answer = move || async move {
        let mut regions = BTreeMap::new();
        for (name, probe) in &*probes {
            regions.insert(*name, Shown::from(probe().await));
        }
        let headers = [(CACHE_CONTROL, HeaderValue::from_static("no-store"))];
        (headers, Json(Document::new(regions))).into_response()
    };
    let routes = Router::new().route("/health/regions", get(answer));
    match tokens {
        Some(tokens) => bearer::protect(routes, tokens),
        None => routes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use sirius_testkit::http::{get_json, negotiated};

    const NOON: &str = "2026-12-25T12:00:00Z";
    fn noon() -> Option<DateTime<Utc>> {
        Some(NOON.parse().unwrap())
    }
    fn probe(region: Region) -> Probe {
        Arc::new(move || {
            let region = region.clone();
            Box::pin(async move { region })
        })
    }
    fn region(make: impl FnOnce(&mut Region)) -> Region {
        let mut region = Region::default();
        make(&mut region);
        region
    }
    async fn document(regions: Vec<(&'static str, Region)>) -> Value {
        let probes = regions.into_iter().map(|(name, r)| (name, probe(r)));
        let app = router(probes.collect(), None);
        let (status, document) = get_json(&app, "/health/regions", "").await;
        assert_eq!(status, 200);
        document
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
        let answer = |region| async {
            let app = router(vec![("a", probe(region))], None);
            let (status, headers, body) = negotiated(&app, "GET", "/health/regions", &[]).await;
            assert_eq!(status, 200);
            assert_eq!(headers["cache-control"], "no-store");
            String::from_utf8(body).unwrap()
        };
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

    #[tokio::test]
    async fn tokens_close_the_route() {
        let probes = || vec![("a", probe(Region::default()))];
        let tokens = Tokens::from_iter(["one".to_owned(), "two".to_owned()]);
        let app = router(probes(), Some(tokens));
        for (token, expected) in [("one", 200), ("two", 200), ("three", 401), ("", 401)] {
            let (status, _) = get_json(&app, "/health/regions", token).await;
            assert_eq!(status, expected, "{token}");
        }
    }

    #[test]
    fn the_section_names_who_may_ask() {
        let access = |text| yaml_serde::from_str::<Config>(text).map(|c| c.access).ok();
        assert_eq!(access("access: public"), Some(Access::Public));
        assert_eq!(access("access: internal"), Some(Access::Internal));
        for refused in ["{}", "access: everybody", "access: public\npublic: true"] {
            assert_eq!(access(refused), None, "{refused}");
        }
    }
}
