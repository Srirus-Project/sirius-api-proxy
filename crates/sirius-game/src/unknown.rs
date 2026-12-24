//! What the game answers although the active protocol bundle does not define it. The bundle is older
//! than the game then, and callers do not get everything that the game sends.
//!
//! An answer that was decoded with reflection tells it by itself. The generated codec does not, so
//! looking costs a second decoding: the first answer of every route gets one, and later ones once an
//! hour. What only some answers contain can therefore stay unseen.
use crate::client::GameClient;
use sirius_protocol::{ProtocolBundle, Unknown, Unknowns};
use std::{collections::HashMap, time::Duration};
use tokio::time::Instant;

/// How long the answers of a route are left alone after one has been decoded twice.
const LOOK_AGAIN: Duration = Duration::from_secs(3_600);

/// What has been found since the bundle became active.
#[derive(Default)]
pub(crate) struct Findings {
    unknown: Unknowns,
    /// When an answer of the route was last decoded twice.
    looked: HashMap<String, Instant>,
}
impl Findings {
    pub(crate) fn unknown(&self) -> &Unknowns {
        &self.unknown
    }
    /// Whether an answer of `route` that arrives at `now` is to be decoded twice. The next one is not.
    pub(crate) fn look_due(&mut self, route: &str, now: Instant) -> bool {
        let looked = self.looked.get(route);
        let due = looked.is_none_or(|at| now >= *at + LOOK_AGAIN);
        if due {
            self.looked.insert(route.to_owned(), now);
        }
        due
    }
    /// Returns what has not been found before.
    pub(crate) fn add(&mut self, found: Unknowns) -> Vec<Unknown> {
        self.unknown.add(found)
    }
}
impl GameClient {
    /// What the answers have contained since the active bundle was loaded and it does not define.
    /// Nothing means that nothing was seen, not that the bundle is as new as the game.
    pub async fn unknown_definitions(&self) -> Unknowns {
        self.state.lock().await.findings().unknown().clone()
    }
    /// Notes what the bundle does not define in the answer `message`, which is decoded already; the
    /// codec has `told` that, or nothing. The caller gets its answer whatever happens here.
    pub(crate) async fn note_unknown(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        message: &[u8],
        told: Option<Unknowns>,
    ) {
        let found = match told {
            Some(found) => found,
            None if self.state.lock().await.look_due(route, Instant::now()) => {
                // The codec has accepted the message. If reflection does not, nothing can be said.
                protocol.unknown(route, message).unwrap_or_default()
            }
            None => return,
        };
        if found.is_empty() {
            return;
        }
        let new = self.state.lock().await.unknown_found(found);
        let region = self.settings.region.name();
        for unknown in new {
            match unknown {
                Unknown::Field {
                    definition,
                    number,
                    wire_type,
                } => tracing::warn!(
                    event = "protocol_unknown_field",
                    region,
                    definition,
                    number,
                    wire_type,
                    "the game sent a field that the protocol bundle does not define"
                ),
                Unknown::EnumValue { definition, number } => tracing::warn!(
                    event = "protocol_unknown_enum_value",
                    region,
                    definition,
                    number,
                    "the game sent an enum number that the protocol bundle does not name"
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answers_of_a_route_are_looked_through_once_an_hour() {
        let start = Instant::now();
        let at = |second| start + Duration::from_secs(second);
        let mut findings = Findings::default();
        for (second, route, due) in [
            (0, "/a", true),
            (0, "/a", false),
            (1, "/b", true),
            (3_599, "/a", false),
            (3_600, "/a", true),
            (3_600, "/b", false),
            (3_601, "/b", true),
            (7_199, "/a", false),
        ] {
            assert_eq!(
                findings.look_due(route, at(second)),
                due,
                "{second} {route}"
            );
        }
    }
}
