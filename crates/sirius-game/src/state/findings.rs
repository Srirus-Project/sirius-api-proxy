//! What the answers contained and the active protocol bundle does not define, and when to look for it
//! again.
use sirius_protocol::{Unknown, Unknowns};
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
