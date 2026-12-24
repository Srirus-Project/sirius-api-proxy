//! How long the updater leaves a version alone that keeps failing.
//!
//! What the CDN has for a version rarely gets better by asking again, so after the second failure in a
//! row its next attempt waits for twice the interval, then for four times and so on. The game is still
//! asked in every interval, and anything new that it announces is tried at once.

use crate::target::MasterTarget;
use std::time::{Duration, Instant};

/// The longest wait, unless the interval itself is longer.
const CEILING: Duration = Duration::from_secs(30 * 60);

/// Belongs to the loop of the worker and starts empty, so a one-shot update never waits. The time comes
/// from the caller.
pub(crate) struct Backoff {
    interval: Duration,
    failing: Option<Failing>,
}
/// The target holds a CDN password: this is neither Debug nor Serialize either.
struct Failing {
    target: MasterTarget,
    failures: u32,
    until: Instant,
}
impl Backoff {
    pub(crate) fn new(interval: Duration) -> Self {
        Self {
            interval,
            failing: None,
        }
    }
    /// Whether `target` has to wait. Another version, CDN or password starts afresh.
    pub(super) fn holds(&mut self, target: &MasterTarget, now: Instant) -> bool {
        self.failing.take_if(|failing| failing.target != *target);
        self.wait(now).is_some()
    }
    /// Counts a failure of `target` in the pass that began `now`.
    pub(super) fn failed(&mut self, target: MasterTarget, now: Instant) {
        let before = self.failing.take().filter(|f| f.target == target);
        let doublings = before.map_or(0, |failing| failing.failures);
        let until = match doublings {
            // The next pass comes after the interval anyway.
            0 => now,
            _ => now + self.interval_doubled(doublings),
        };
        self.failing = Some(Failing {
            target,
            failures: doublings.saturating_add(1),
            until,
        });
    }
    fn interval_doubled(&self, times: u32) -> Duration {
        let factor = 1u32.checked_shl(times).unwrap_or(u32::MAX);
        let ceiling = CEILING.max(self.interval);
        self.interval.saturating_mul(factor).min(ceiling)
    }
    /// The failing version was installed or is no longer needed.
    pub(super) fn forget(&mut self) {
        self.failing = None;
    }
    /// What is left of the wait.
    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        let until = self.failing.as_ref()?.until;
        until.checked_duration_since(now).filter(|d| !d.is_zero())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    fn target(version: &str) -> MasterTarget {
        MasterTarget {
            version: version.into(),
            resource_version: None,
            root: "https://cdn.example".into(),
            password: None,
        }
    }
    /// The minutes at which a worker with this interval tries a version that always fails.
    fn attempts(interval: u32, until: u32) -> Vec<u32> {
        let start = Instant::now();
        let mut backoff = Backoff::new(MINUTE * interval);
        let mut attempts = Vec::new();
        for minute in (0..=until).step_by(interval as usize) {
            let now = start + MINUTE * minute;
            if !backoff.holds(&target("bad"), now) {
                attempts.push(minute);
                backoff.failed(target("bad"), now);
            }
        }
        attempts
    }

    #[test]
    fn the_wait_doubles_from_the_interval_to_half_an_hour() {
        assert_eq!(attempts(5, 120), [0, 5, 15, 35, 65, 95]);
        assert_eq!(attempts(1, 130), [0, 1, 3, 7, 15, 31, 61, 91, 121]);
        // An interval of half an hour or more is never prolonged.
        assert_eq!(attempts(30, 120), [0, 30, 60, 90, 120]);
        assert_eq!(attempts(60, 300), [0, 60, 120, 180, 240, 300]);
        // However often it fails.
        assert_eq!(attempts(30, 30 * 100).len(), 101);
    }

    #[test]
    fn a_wait_belongs_to_one_target_and_ends() {
        let start = Instant::now();
        let mut backoff = Backoff::new(MINUTE);
        assert_eq!(backoff.wait(start), None);
        backoff.failed(target("bad"), start);
        assert_eq!(backoff.wait(start), None);
        backoff.failed(target("bad"), start);
        assert_eq!(backoff.wait(start), Some(MINUTE * 2));
        assert_eq!(backoff.wait(start + MINUTE), Some(MINUTE));
        assert!(!backoff.holds(&target("bad"), start + MINUTE * 2));
        assert!(backoff.holds(&target("bad"), start + MINUTE));
        // Anything new is tried at once, and what it replaced is forgotten.
        assert!(!backoff.holds(&target("new"), start + MINUTE));
        assert!(!backoff.holds(&target("bad"), start + MINUTE));
        for _ in 0..2 {
            backoff.failed(target("bad"), start);
        }
        backoff.failed(target("new"), start);
        assert_eq!(backoff.wait(start), None);
        backoff.forget();
        assert!(!backoff.holds(&target("new"), start));
    }
}
