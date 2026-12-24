//! The `response_cache` section: a backend, its limits and the lifetimes of entries.
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, Problems},
    rpc,
};
use std::{collections::BTreeMap, ops::RangeInclusive};

const LONGEST_MS: u64 = 300_000;
const ENTRY_BYTES: RangeInclusive<usize> = 256..=8 * 1024 * 1024;

/// The calls whose answers may be kept, under their names in the configuration.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Announcements,
    Announcement,
    EventRankings,
    SongRankings,
    ChallengeRankings,
}
impl Route {
    pub(crate) fn from_rpc(route: &str) -> Option<Self> {
        match route {
            rpc::ANNOUNCEMENTS => Some(Self::Announcements),
            rpc::ANNOUNCEMENT => Some(Self::Announcement),
            rpc::EVENT_RANKING => Some(Self::EventRankings),
            rpc::MUSIC_RANKING => Some(Self::SongRankings),
            rpc::CHALLENGE_RANKING => Some(Self::ChallengeRankings),
            _ => None,
        }
    }
}

#[derive(Clone, Deserialize, Default)]
#[serde(tag = "backend", rename_all = "snake_case", deny_unknown_fields)]
pub enum Config {
    #[default]
    Disabled,
    Memory {
        ttl_ms: u64,
        #[serde(default)]
        stale_while_revalidate_ms: u64,
        #[serde(default)]
        route_ttl_ms: BTreeMap<Route, u64>,
        max_entries: usize,
        max_bytes: usize,
        max_entry_bytes: usize,
    },
    Redis {
        url_env: String,
        namespace: String,
        ttl_ms: u64,
        #[serde(default)]
        stale_while_revalidate_ms: u64,
        #[serde(default)]
        route_ttl_ms: BTreeMap<Route, u64>,
        max_entry_bytes: usize,
        operation_timeout_ms: u64,
    },
}
impl Config {
    pub fn validate(&self) -> Result<(), AppError> {
        Ok(collect(|problems| self.check(problems))?)
    }
    pub fn check(&self, problems: &mut Problems) {
        let lifetimes = |problems: &mut Problems, ttl, stale, routes: &BTreeMap<Route, u64>| {
            problems.range("ttl_ms", ttl, 1..=LONGEST_MS);
            problems.range("stale_while_revalidate_ms", stale, 0..=LONGEST_MS);
            problems.unless(
                routes.values().all(|ttl| *ttl <= LONGEST_MS),
                "route_ttl_ms",
                "every lifetime must be 0 to 300000",
            );
        };
        match self {
            Self::Disabled => {}
            Self::Memory {
                ttl_ms,
                stale_while_revalidate_ms,
                route_ttl_ms,
                max_entries,
                max_bytes,
                max_entry_bytes,
            } => {
                lifetimes(problems, *ttl_ms, *stale_while_revalidate_ms, route_ttl_ms);
                problems.range("max_entries", *max_entries, 1..=100_000);
                problems.range("max_bytes", *max_bytes, 1024..=1024 * 1024 * 1024);
                problems.range("max_entry_bytes", *max_entry_bytes, ENTRY_BYTES);
                problems.unless(
                    max_entry_bytes <= max_bytes,
                    "max_entry_bytes",
                    "must not exceed max_bytes",
                );
            }
            Self::Redis {
                url_env,
                namespace,
                ttl_ms,
                stale_while_revalidate_ms,
                route_ttl_ms,
                max_entry_bytes,
                operation_timeout_ms,
            } => {
                problems.present("url_env", url_env);
                problems.identifier("namespace", namespace);
                lifetimes(problems, *ttl_ms, *stale_while_revalidate_ms, route_ttl_ms);
                problems.range("max_entry_bytes", *max_entry_bytes, ENTRY_BYTES);
                problems.range("operation_timeout_ms", *operation_timeout_ms, 1..=2000);
            }
        }
    }
}
