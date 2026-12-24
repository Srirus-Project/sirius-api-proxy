//! What the cache was used for, for the metrics of the process. `docs/METRICS.md` explains them.
use crate::{config::Route, entry::Cached, redis::Unavailable};
use metrics::{counter, describe_counter};
use sirius_core::region::Region;

const LOOKUPS: &str = "sirius_cache_lookups_total";
const WRITES: &str = "sirius_cache_writes_total";

/// Every label is from a fixed set: the region, the name of a [`Route`] and a result.
pub(crate) struct Metrics {
    region: &'static str,
}
impl Metrics {
    pub(crate) fn new(region: Region) -> Self {
        describe_counter!(LOOKUPS, "Lookups in the response cache by what they found.");
        describe_counter!(
            WRITES,
            "Answers for the response cache by what became of them."
        );
        Self {
            region: region.name(),
        }
    }
    /// A call of `rpc` asked whether it has to go to the game.
    pub(crate) fn looked_up(&self, rpc: &str, found: &Result<Option<Cached>, Unavailable>) {
        let result = match found {
            Ok(Some(cached)) if cached.stale => "stale",
            Ok(Some(_)) => "hit",
            Ok(None) => "miss",
            Err(Unavailable) => "error",
        };
        self.lookup(rpc, result);
    }
    /// A call that had missed asked again when it was its turn to fill the entry. Another miss is not
    /// news.
    pub(crate) fn looked_again(&self, rpc: &str, found: &Result<Option<Cached>, Unavailable>) {
        match found {
            Ok(Some(cached)) if !cached.stale => self.lookup(rpc, "filled"),
            Ok(_) => {}
            Err(Unavailable) => self.lookup(rpc, "error"),
        }
    }
    fn lookup(&self, rpc: &str, result: &'static str) {
        counter!(
            LOOKUPS,
            "region" => self.region,
            "route" => route(rpc),
            "result" => result
        )
        .increment(1);
    }
    pub(crate) fn stored(&self, rpc: &str, stored: Stored) {
        let result = match stored {
            Stored::Kept => "stored",
            Stored::TooLarge => "too_large",
            Stored::Unavailable => "error",
        };
        counter!(
            WRITES,
            "region" => self.region,
            "route" => route(rpc),
            "result" => result
        )
        .increment(1);
    }
}
/// What became of an answer that was to be kept.
pub(crate) enum Stored {
    Kept,
    /// Above `max_entry_bytes`.
    TooLarge,
    Unavailable,
}
/// The name that the configuration has for the route of `rpc`.
fn route(rpc: &str) -> &'static str {
    match Route::from_rpc(rpc) {
        Some(Route::Announcements) => "announcements",
        Some(Route::Announcement) => "announcement",
        Some(Route::EventRankings) => "event_rankings",
        Some(Route::SongRankings) => "song_rankings",
        Some(Route::ChallengeRankings) => "challenge_rankings",
        None => "other",
    }
}
