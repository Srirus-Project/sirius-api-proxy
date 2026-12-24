//! The `response_cache` section: a backend, its limits and the lifetimes of entries.
use serde::Deserialize;
use sirius_core::{error::AppError, rpc};
use std::collections::BTreeMap;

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
        let valid = match self {
            Self::Disabled => true,
            Self::Memory {
                ttl_ms,
                stale_while_revalidate_ms,
                route_ttl_ms,
                max_entries,
                max_bytes,
                max_entry_bytes,
            } => {
                (1..=300_000).contains(ttl_ms)
                    && *stale_while_revalidate_ms <= 300_000
                    && route_ttl_ms.values().all(|ttl| *ttl <= 300_000)
                    && (1..=100_000).contains(max_entries)
                    && (1024..=1024 * 1024 * 1024).contains(max_bytes)
                    && (256..=8 * 1024 * 1024).contains(max_entry_bytes)
                    && max_entry_bytes <= max_bytes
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
                !url_env.is_empty()
                    && !namespace.is_empty()
                    && namespace.len() <= 64
                    && namespace
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                    && *stale_while_revalidate_ms <= 300_000
                    && route_ttl_ms.values().all(|ttl| *ttl <= 300_000)
                    && (1..=300_000).contains(ttl_ms)
                    && (256..=8 * 1024 * 1024).contains(max_entry_bytes)
                    && (1..=2000).contains(operation_timeout_ms)
            }
        };
        if valid {
            Ok(())
        } else {
            Err(AppError::Config("invalid response cache configuration"))
        }
    }
}
