//! Whether the server is out, so that the log says it once and not for every command.
use std::{
    sync::{Mutex, MutexGuard},
    time::Duration,
};
use tokio::time::Instant;

/// How long no command may have failed before one that succeeds ends the outage. A server that refuses
/// only some commands, or answers only now and then, is one outage and not many.
const QUIET: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct Outage {
    /// Only during an outage.
    last_failure: Mutex<Option<Instant>>,
}
impl Outage {
    /// Returns whether an outage begins with this failure.
    pub(crate) fn failed(&self, now: Instant) -> bool {
        self.last_failure().replace(now).is_none()
    }
    /// Returns whether an outage ends with this success.
    pub(crate) fn succeeded(&self, now: Instant) -> bool {
        self.last_failure()
            .take_if(|last| now.saturating_duration_since(*last) >= QUIET)
            .is_some()
    }
    fn last_failure(&self) -> MutexGuard<'_, Option<Instant>> {
        self.last_failure.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outage_lasts_until_a_success_after_a_time_without_failures() {
        let start = Instant::now();
        let at = |second| start + Duration::from_secs(second);
        let outage = Outage::default();
        assert!(!outage.succeeded(at(0)));
        assert!(outage.failed(at(1)));
        // Reads work and writes do not: still the same outage.
        for second in 2..100 {
            assert!(!outage.succeeded(at(second)));
            assert!(!outage.failed(at(second)));
        }
        assert!(!outage.succeeded(at(128)));
        assert!(outage.succeeded(at(129)));
        assert!(!outage.succeeded(at(130)));
        // Silence alone ends nothing, because nobody has asked the server.
        assert!(outage.failed(at(200)));
        assert!(!outage.failed(at(300)));
        assert!(outage.succeeded(at(330)));
        assert!(outage.failed(at(331)));
    }
}
